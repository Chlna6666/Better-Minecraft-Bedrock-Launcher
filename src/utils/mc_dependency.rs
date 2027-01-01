#![cfg(target_os = "windows")]
#![expect(
    unsafe_code,
    reason = "Microsoft Store dependency checks call native installer APIs"
)]
use crate::core::minecraft::package_architecture::PackageArchitecture;
use crate::tasks::TaskStage;
use gpui::SharedString;
use std::cmp::Ordering;
use std::future::Future;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use regex::Regex;
use reqwest::Client;
use reqwest::header::{CONTENT_LENGTH, HeaderMap};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::time::{Duration, sleep};
use tracing::{debug, info, warn};
#[cfg(windows)]
use url::Url;
#[cfg(windows)]
use windows::Foundation::Uri;
#[cfg(windows)]
use windows::Management::Deployment::{AddPackageOptions, PackageManager};
#[cfg(windows)]
use windows::Win32::System::ApplicationInstallationAndServicing::{
    INSTALLUILEVEL_NONE, MSIHANDLE, MsiCloseHandle, MsiGetSummaryInformationW,
    MsiInstallProductW, MsiSetInternalUI, MsiSummaryInfoGetPropertyW,
};
#[cfg(windows)]
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
#[cfg(windows)]
use windows::core::{HRESULT, HSTRING, PCWSTR};
#[cfg(windows)]
use winreg::RegKey;
#[cfg(windows)]
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};

use crate::http::proxy::clients::client;
use crate::http::request::GLOBAL_CLIENT;
use crate::i18n::LocalizedText;
use crate::tasks::task_manager::ProgressUpdate;
use crate::tasks::task_manager::TaskFinishStatus;
#[cfg(windows)]
use crate::utils::developer_mode;

pub(crate) mod windows_app_sdk;
#[cfg(all(target_os = "windows", target_arch = "aarch64"))]
pub(crate) mod emulation;

pub(crate) const GAMEINPUT_MANUAL_URL: &str = "https://learn.microsoft.com/en-us/gaming/gdk/docs/features/common/input/overviews/input-nuget";

pub const GAMEINPUT_RELEASES_URL: &str = "https://github.com/microsoftconnect/GameInput/releases";
pub const GAMEINPUT_LATEST_DOWNLOAD_URL: &str =
    "https://github.com/microsoftconnect/GameInput/releases/latest/download/GameInputRedist.msi";

#[derive(Debug, Clone)]
pub struct MissingUwpDependency {
    pub name: String,
    pub pfn: String,
    pub min_version: Option<String>,
    pub issue_kind: UwpDependencyIssueKind,
    pub architecture: PackageArchitecture,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum UwpDependencyIssueKind {
    Missing,
    VersionMismatch {
        installed_version: Option<String>,
        required_version: String,
    },
}

impl MissingUwpDependency {
    pub fn issue_summary(&self) -> String {
        match &self.issue_kind {
            UwpDependencyIssueKind::Missing => format!("{} [missing]", self.name),
            UwpDependencyIssueKind::VersionMismatch {
                installed_version,
                required_version,
            } => match installed_version {
                Some(installed_version) => format!(
                    "{} [version mismatch: current {}, required >= {}]",
                    self.name, installed_version, required_version
                ),
                None => format!(
                    "{} [version mismatch: current unknown, required >= {}]",
                    self.name, required_version
                ),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum GameInputInstallerSource {
    Local,
    Download,
}

#[derive(Debug, Clone)]
pub struct GameInputInstallPlan {
    pub installer_path: PathBuf,
    pub source: GameInputInstallerSource,
}

#[derive(Debug, Clone)]
pub enum DependencyEvent {
    Log(LocalizedText),
    Progress {
        percent: u32,
        stage: LocalizedText,
        target: Option<String>,
    },
    AdminRequired(LocalizedText),
}

fn dependency_task_text(message: &LocalizedText) -> String {
    match message {
        LocalizedText::Raw(text) => text.to_string(),
        LocalizedText::Key(key) => key.as_str().to_string(),
        LocalizedText::Args { key, args } => {
            let mut text = key.as_str().to_string();
            for (name, value) in args.iter() {
                text.push(' ');
                text.push_str(name);
                text.push('=');
                text.push_str(value);
            }
            text
        }
    }
}

fn start_dependency_install_task<F, Fut>(
    title: SharedString,
    detail: Option<String>,
    stage: TaskStage,
    work: F,
) -> Result<String, String>
where
    F: FnOnce(UnboundedSender<DependencyEvent>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let mut task_options =
        crate::tasks::task_manager::TaskOptions::new(title.clone(), TaskStage::QUEUED).total(100);
    if let Some(detail) = detail {
        task_options = task_options.detail(detail);
    }
    let task_id = crate::tasks::task_manager::create_task(task_options)?;
    crate::tasks::task_manager::append_task_log(&task_id, format!("{title}：任务已提交"));

    // DependencyEvent is an internal producer protocol only. UI never receives this channel;
    // the adapter folds all feedback into the single TaskManager source of truth.
    let (worker_sender, mut worker_receiver) = unbounded_channel::<DependencyEvent>();
    let progress_task_id = task_id.clone();
    let progress_stage = stage.clone();
    if let Err(error) = crate::tasks::runtime::spawn_io(async move {
        let mut last_percent = 0_u64;
        let mut last_target: Option<String> = None;
        while let Some(event) = worker_receiver.recv().await {
            match event {
                DependencyEvent::Progress {
                    percent,
                    stage: event_stage,
                    target,
                } => {
                    let percent = u64::from(percent.min(100));
                    if percent < last_percent {
                        crate::tasks::task_manager::reset_progress(
                            &progress_task_id,
                            Some(100),
                            Some(progress_stage.clone()),
                        );
                        last_percent = 0;
                    }
                    crate::tasks::task_manager::update_progress(
                        &progress_task_id,
                        ProgressUpdate::advance(percent.saturating_sub(last_percent))
                            .total(100)
                            .stage(progress_stage.clone()),
                    );
                    last_percent = percent;

                    let stage_text = dependency_task_text(&event_stage);
                    let message = target
                        .as_ref()
                        .map(|target| format!("{stage_text} · {target}"))
                        .unwrap_or(stage_text);
                    crate::tasks::task_manager::set_task_message(&progress_task_id, Some(message));

                    if target != last_target {
                        if let Some(target) = target.as_ref() {
                            crate::tasks::task_manager::append_task_log(
                                &progress_task_id,
                                format!("处理：{target}"),
                            );
                        }
                        last_target = target;
                    }
                }
                DependencyEvent::AdminRequired(message) => {
                    let message = dependency_task_text(&message);
                    crate::tasks::task_manager::set_task_message(
                        &progress_task_id,
                        Some(message.clone()),
                    );
                    crate::tasks::task_manager::append_task_log(&progress_task_id, message);
                }
                DependencyEvent::Log(message) => {
                    let message = dependency_task_text(&message);
                    crate::tasks::task_manager::append_task_log(&progress_task_id, message);
                }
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

    let worker_task_id = task_id.clone();
    if let Err(error) = crate::tasks::runtime::spawn_archive_task(task_id.clone(), async move {
        crate::tasks::task_manager::reset_progress(&worker_task_id, Some(100), Some(stage.clone()));
        let result = work(worker_sender).await;
        if crate::tasks::task_manager::is_cancelled(&worker_task_id) {
            return;
        }
        match result {
            Ok(()) => crate::tasks::task_manager::finish_task(
                &worker_task_id,
                TaskFinishStatus::Completed,
                Some("安装完成".to_string()),
            ),
            Err(error) => crate::tasks::task_manager::finish_task(
                &worker_task_id,
                TaskFinishStatus::Error,
                Some(error.to_string()),
            ),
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

pub fn start_missing_uwp_dependencies(
    dependencies: Vec<MissingUwpDependency>,
) -> Result<String, String> {
    let count = dependencies.len();
    start_dependency_install_task(
        t!("TaskTitle.install_uwp_dependencies"),
        Some(format!("{count} 个缺失依赖")),
        TaskStage::INSTALLING_UWP_DEPENDENCIES,
        move |sender| async move { install_missing_uwp_dependencies(dependencies, Some(sender)).await },
    )
}

pub fn start_game_input_runtime(plan: GameInputInstallPlan) -> Result<String, String> {
    let detail = plan
        .installer_path
        .file_name()
        .and_then(|value| value.to_str())
        .map(str::to_string);
    start_dependency_install_task(
        t!("TaskTitle.install_game_input"),
        detail,
        TaskStage::INSTALLING_GAME_INPUT,
        move |sender| async move { install_game_input_runtime(plan, Some(sender)).await },
    )
}

fn extract_version(input: &str) -> Option<String> {
    let regex = Regex::new(r"(\d+\.\d+\.\d+\.\d+)").ok()?;
    regex
        .captures(input)
        .and_then(|capture| capture.get(1).map(|value| value.as_str().to_string()))
}

fn compare_versions(left: &str, right: &str) -> Ordering {
    let parse_parts = |value: &str| {
        value
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };

    let left_parts = parse_parts(left);
    let right_parts = parse_parts(right);
    let max_len = left_parts.len().max(right_parts.len());

    for index in 0..max_len {
        let left_part = *left_parts.get(index).unwrap_or(&0);
        let right_part = *right_parts.get(index).unwrap_or(&0);
        match left_part.cmp(&right_part) {
            Ordering::Equal => {}
            non_equal => return non_equal,
        }
    }

    Ordering::Equal
}

pub fn is_installed(prefix: &str, min_version: Option<&str>, architecture: PackageArchitecture) -> bool {
    if !cfg!(windows) {
        return true;
    }

    let installed_packages = match read_installed_uwp_packages() {
        Ok(packages) => packages,
        Err(error) => {
            warn!(package = prefix, error = ?error, "无法读取当前用户的 AppX 包");
            return false;
        }
    };

    architecture != PackageArchitecture::Unknown
        && inspect_uwp_dependency(prefix, min_version, &installed_packages, architecture).is_none()
}

pub(crate) fn is_architecture_specific_installed(prefix: &str, arch: PackageArchitecture) -> bool {
    arch != PackageArchitecture::Unknown && read_installed_uwp_packages().is_ok_and(|packages|
        packages.iter().any(|(name, _, actual)| name.eq_ignore_ascii_case(prefix)
            && PackageArchitecture::parse(actual) == arch))
}

enum InstalledUwpDependencyState {
    NotInstalled,
    Installed { version: Option<String> },
}

#[cfg(windows)]
fn read_installed_uwp_packages() -> Result<Vec<(String, String, String)>> {
    const POWERSHELL_QUERY: &str = r#"$ErrorActionPreference = 'Stop'; Get-AppxPackage | ForEach-Object { "{0}`t{1}`t{2}" -f $_.Name, $_.Version, $_.Architecture }"#;

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            POWERSHELL_QUERY,
        ])
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .context("启动 PowerShell 查询当前用户的 AppX 包失败")?;
    if !output.status.success() {
        return Err(anyhow!(
            "Get-AppxPackage 返回退出代码 {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(parse_installed_uwp_packages(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

#[cfg(not(windows))]
fn read_installed_uwp_packages() -> Result<Vec<(String, String, String)>> {
    Ok(Vec::new())
}

fn parse_installed_uwp_packages(output: &str) -> Vec<(String, String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once('\t')?;
            let (version, architecture) = rest.split_once('\t')?;
            let name = name.trim();
            let version = version.trim();
            if name.is_empty() || version.is_empty() {
                return None;
            }
            Some((name.to_string(), version.to_string(), architecture.trim().to_owned()))
        })
        .collect()
}


// The package identities use ARM for ARM32, not ARM64.
pub(crate) fn architecture_matches(value: &str, arch: PackageArchitecture) -> bool {
    let value = value.trim().to_ascii_lowercase();
    match arch {
        PackageArchitecture::Unknown => false,
        _ if value == "neutral" => true,
        PackageArchitecture::X86 => value == "x86",
        PackageArchitecture::X64 => matches!(value.as_str(), "x64" | "amd64"),
        PackageArchitecture::Arm32 => matches!(value.as_str(), "arm" | "arm32" | "armnt"),
        PackageArchitecture::Arm64 => matches!(value.as_str(), "arm64" | "aarch64"),
    }
}

fn gaming_services(name: &str) -> bool {
    name.eq_ignore_ascii_case("Microsoft.GamingServices")
}

fn dependency_architecture(name: &str, game_architecture: PackageArchitecture) -> PackageArchitecture {
    if gaming_services(name) {
        // Gaming Services is a system service; use the real native host
        // architecture, not the emulated game's architecture.
        crate::core::minecraft::package_architecture::host_architecture()
    } else {
        game_architecture
    }
}

fn candidate_architecture(name: &str, asset: &str, architecture: PackageArchitecture) -> bool {
    if asset.bytes().any(|byte| matches!(byte, b'/' | 92 | b':')) {
        return false;
    }
    let mut fields = asset.split('_');
    let (Some(identity), Some(version), Some(arch)) = (fields.next(), fields.next(), fields.next()) else { return false; };
    identity.eq_ignore_ascii_case(name) && !version.is_empty()
        && architecture_matches(arch, dependency_architecture(name, architecture))
}

// Validate downloaded package metadata, not merely its public filename.
fn validate_dependency_archive(path: &Path, dependency: &MissingUwpDependency) -> Result<()> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path)?)?;
    let wanted = dependency_architecture(&dependency.name, dependency.architecture);
    let manifest = if path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "msixbundle" | "appxbundle")) {
        "AppxMetadata/AppxBundleManifest.xml"
    } else {
        "AppxManifest.xml"
    };
    let file = archive.by_name(manifest)?;
    anyhow::ensure!(file.size() <= 2 * 1024 * 1024, "dependency manifest is too large");
    let root = xmltree::Element::parse(file)?;
    let identity = root.get_child("Identity").context("dependency manifest has no Identity")?;
    anyhow::ensure!(identity.attributes.get("Name").is_some_and(|name| name.eq_ignore_ascii_case(&dependency.name)), "dependency package identity mismatch");
    let valid = if manifest == "AppxManifest.xml" {
        identity.attributes.get("ProcessorArchitecture").is_some_and(|arch| architecture_matches(arch, wanted))
    } else {
        // Bundle application payloads, not architecture-neutral resource packs,
        // establish whether there is a compatible executable framework.
        root.get_child("Packages").is_some_and(|packages| packages.children.iter().filter_map(xmltree::XMLNode::as_element).any(|package| {
            package.name == "Package"
                && package.attributes.get("Type").is_some_and(|ty| ty.eq_ignore_ascii_case("application"))
                && package.attributes.get("Architecture").is_some_and(|arch| architecture_matches(arch, wanted))
        }))
    };
    anyhow::ensure!(valid, "dependency package architecture does not match target");
    Ok(())
}

fn read_uwp_dependency_state(
    prefix: &str,
    installed_packages: &[(String, String, String)],
    architecture: PackageArchitecture,
) -> InstalledUwpDependencyState {
    let mut highest_version: Option<String> = None;
    for (name, version, installed_arch) in installed_packages {
        if !name.eq_ignore_ascii_case(prefix) || !architecture_matches(installed_arch, dependency_architecture(prefix, architecture)) {
            continue;
        }
        let should_replace = highest_version
            .as_ref()
            .is_none_or(|current| compare_versions(version, current).is_gt());
        if should_replace {
            highest_version = Some(version.clone());
        }
    }

    match highest_version {
        Some(version) => InstalledUwpDependencyState::Installed {
            version: Some(version),
        },
        None => InstalledUwpDependencyState::NotInstalled,
    }
}

fn inspect_uwp_dependency(
    name: &str,
    min_version: Option<&str>,
    installed_packages: &[(String, String, String)],
    architecture: PackageArchitecture,
) -> Option<MissingUwpDependency> {
    let installed_state = read_uwp_dependency_state(name, installed_packages, architecture);
    let issue_kind = match (installed_state, min_version) {
        (InstalledUwpDependencyState::Installed { .. }, None) => return None,
        (InstalledUwpDependencyState::NotInstalled, None) => UwpDependencyIssueKind::Missing,
        (InstalledUwpDependencyState::NotInstalled, Some(_)) => UwpDependencyIssueKind::Missing,
        (
            InstalledUwpDependencyState::Installed {
                version: Some(installed_version),
            },
            Some(required_version),
        ) if compare_versions(&installed_version, required_version) != Ordering::Less => {
            return None;
        }
        (InstalledUwpDependencyState::Installed { version }, Some(required_version)) => {
            UwpDependencyIssueKind::VersionMismatch {
                installed_version: version,
                required_version: required_version.to_string(),
            }
        }
    };

    Some(MissingUwpDependency {
        name: name.to_string(),
        pfn: format!("{name}_8wekyb3d8bbwe"),
        min_version: min_version.map(str::to_string),
        issue_kind,
        architecture,
    })
}

fn uwp_deps_list() -> &'static [(&'static str, Option<&'static str>)] {
    &[
        ("Microsoft.VCLibs.140.00", Some("14.0.33519.0")),
        ("Microsoft.NET.Native.Runtime.1.4", None),
        ("Microsoft.NET.Native.Runtime.2.2", Some("2.2.28604.0")),
        ("Microsoft.VCLibs.140.00.UWPDesktop", None),
        ("Microsoft.Services.Store.Engagement", None),
        ("Microsoft.NET.Native.Framework.1.3", None),
        ("Microsoft.NET.Native.Framework.2.2", Some("2.2.29512.0")),
        ("Microsoft.GamingServices", Some("33.108.12001.0")),
    ]
}

fn collect_missing_uwp_dependencies(
    installed_packages: Result<Vec<(String, String, String)>>,
    architecture: PackageArchitecture,
) -> Result<Vec<MissingUwpDependency>> {
    let installed_packages = installed_packages?;
    Ok(uwp_deps_list()
        .iter()
        .copied()
        .filter_map(|(name, min_version)| {
            inspect_uwp_dependency(name, min_version, &installed_packages, architecture)
        })
        .collect())
}

#[cfg(windows)]
pub(crate) fn inspect_uwp_dependencies(architecture: PackageArchitecture) -> Result<Vec<MissingUwpDependency>> {
    anyhow::ensure!(architecture != PackageArchitecture::Unknown, "game package architecture is unknown");
    collect_missing_uwp_dependencies(read_installed_uwp_packages(), architecture)
}

#[cfg(windows)]
pub fn compute_missing_uwp_dependencies(architecture: PackageArchitecture) -> Vec<MissingUwpDependency> {
    let missing = match inspect_uwp_dependencies(architecture) {
        Ok(missing) => missing,
        Err(error) => {
            warn!(error = ?error, "读取当前用户的 AppX 包失败，跳过 UWP 依赖检查");
            Vec::new()
        }
    };
    info!(
        missing_count = missing.len(),
        dependencies = ?missing
            .iter()
            .map(MissingUwpDependency::issue_summary)
            .collect::<Vec<_>>(),
        "已完成 UWP 依赖检查"
    );
    missing
}

#[cfg(not(windows))]
pub fn compute_missing_uwp_dependencies(architecture: PackageArchitecture) -> Vec<MissingUwpDependency> {
    info!("非 Windows 平台跳过 UWP 依赖检查");
    Vec::new()
}

fn select_best_candidate(
    html: &str,
    dependency: &MissingUwpDependency,
) -> Option<(String, String)> {
    let document = scraper::Html::parse_fragment(html);
    let selector = scraper::Selector::parse("a[href]").expect("valid link selector");
    let mut candidates = Vec::new();
    for link in document.select(&selector) {
        let Some(href) = link.attr("href") else { continue };
        let name = link.text().collect::<String>();
        let lower_name = name.to_ascii_lowercase();
        if candidate_architecture(&dependency.name, &name, dependency.architecture)
            && (lower_name.ends_with(".appx")
                || lower_name.ends_with(".appxbundle")
                || lower_name.ends_with(".msix")
                || lower_name.ends_with(".msixbundle"))
        {
            candidates.push((name, href.to_owned()));
        }
    }
    candidates.sort_by(|left, right| {
        let left_version = extract_version(&left.0);
        let right_version = extract_version(&right.0);
        match (left_version, right_version) {
            (Some(left_version), Some(right_version)) => {
                compare_versions(&right_version, &left_version)
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    });

    if let Some(required_min_version) = dependency.min_version.as_deref() {
        for (name, url) in &candidates {
            let Some(candidate_version) = extract_version(name) else {
                continue;
            };
            if compare_versions(&candidate_version, required_min_version) != Ordering::Less {
                return Some((name.clone(), url.clone()));
            }
        }
    }

    candidates.into_iter().next()
}

/// The redistributable MSI is a host installation, not merely a DLL for the
/// game process. Microsoft's ARM-capable SDK does not prove the existing
/// x64 MSI supports an ARM host, even when Windows can emulate the x64 game.
pub(crate) fn auto_game_input_supported(game: PackageArchitecture) -> bool {
    crate::core::minecraft::package_architecture::host_architecture() == PackageArchitecture::X64
        && game == PackageArchitecture::X64
}

#[cfg(windows)]
fn installed_game_input_x64_payload() -> bool {
    use crate::core::minecraft::package_architecture::{inspect_dll, inspect_executable};
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let Ok(service) = hklm.open_subkey_with_flags(
        r"SYSTEM\CurrentControlSet\Services\GameInputRedistService", KEY_READ,
    ) else { return false; };
    let Ok(image) = service.get_value::<String, _>("ImagePath") else { return false; };
    // The installer registers an absolute executable path. Do not resolve
    // arbitrary command lines or launch any part of the registered service.
    let image = image.trim();
    let image = image.strip_prefix('"').and_then(|p| p.strip_suffix('"')).unwrap_or(image);
    let executable = Path::new(image);
    if !executable.is_absolute()
        || !executable.file_name().and_then(|name| name.to_str()).is_some_and(|name|
            name.eq_ignore_ascii_case("GameInputRedistService.exe"))
        || inspect_executable(executable) != PackageArchitecture::X64
    { return false; }
    executable.parent().is_some_and(|directory|
        inspect_dll(&directory.join("GameInputRedist.dll")) == PackageArchitecture::X64)
}

#[cfg(windows)]
pub fn is_game_input_installed() -> bool {
    auto_game_input_supported(PackageArchitecture::X64) && installed_game_input_x64_payload()
}

#[cfg(not(windows))]
pub fn is_game_input_installed() -> bool { true }

fn msi_template_matches_host(template: &str, host: PackageArchitecture) -> bool {
    let platform = template.split_once(';').map_or(template, |(platform, _)| platform);
    match host {
        PackageArchitecture::X64 => platform.trim().eq_ignore_ascii_case("x64"),
        _ => false,
    }
}

#[cfg(windows)]
fn verify_game_input_msi(installer_path: &Path) -> Result<()> {
    anyhow::ensure!(auto_game_input_supported(PackageArchitecture::X64),
        "GameInput automatic MSI installation is not verified for this host");
    let path = HSTRING::from(installer_path.to_string_lossy().to_string());
    let mut summary = MSIHANDLE(0);
    // Read MSI Template Summary (PID_TEMPLATE), without executing custom actions.
    let status = unsafe { MsiGetSummaryInformationW(MSIHANDLE(0), PCWSTR(path.as_ptr()), 0, &mut summary) };
    anyhow::ensure!(status == 0, "Cannot read GameInput MSI template: {status}");
    let mut buffer = [0u16; 256];
    let mut length = buffer.len() as u32;
    let mut kind = 0u32;
    let mut value = 0i32;
    let status = unsafe { MsiSummaryInfoGetPropertyW(summary, 7, &mut kind, &mut value,
        None, Some(windows::core::PWSTR(buffer.as_mut_ptr())), Some(&mut length)) };
    unsafe { MsiCloseHandle(summary) };
    anyhow::ensure!(status == 0 && (length as usize) < buffer.len(),
        "Cannot read GameInput MSI architecture: {status}");
    let template = String::from_utf16_lossy(&buffer[..length as usize]);
    anyhow::ensure!(msi_template_matches_host(&template,
        crate::core::minecraft::package_architecture::host_architecture()),
        "GameInput MSI does not match the native Windows host");
    Ok(())
}

pub fn plan_game_input_install(package_folder: &str, game: PackageArchitecture) -> Option<GameInputInstallPlan> {
    if !auto_game_input_supported(game) {
        warn!(?game, "GameInput host support cannot be confirmed; use Microsoft's manual guidance");
        return None;
    }
    if is_game_input_installed() {
        info!("GameInput Runtime 已存在，无需安装");
        return None;
    }

    let installer_path = Path::new(package_folder)
        .join("Installers")
        .join("GameInputRedist.msi");
    let source = if installer_path.is_file() && verify_game_input_msi(&installer_path).is_ok() {
        GameInputInstallerSource::Local
    } else {
        GameInputInstallerSource::Download
    };

    let installer_path = if source == GameInputInstallerSource::Download {
        std::env::temp_dir().join(format!("bmcbl-{}-GameInputRedist.msi", uuid::Uuid::new_v4()))
    } else { installer_path };
    let plan = GameInputInstallPlan {
        installer_path,
        source,
    };
    info!(
        package_folder,
        installer_path = %plan.installer_path.display(),
        installer_source = ?plan.source,
        "已生成 GameInput 安装计划"
    );
    Some(plan)
}

pub async fn install_missing_uwp_dependencies(
    missing_dependencies: Vec<MissingUwpDependency>,
    sender: Option<UnboundedSender<DependencyEvent>>,
) -> Result<()> {
    if missing_dependencies.is_empty() {
        info!("没有缺失的 UWP 依赖，跳过安装");
        return Ok(());
    }

    info!(
        missing_count = missing_dependencies.len(),
        dependencies = ?missing_dependencies
            .iter()
            .map(MissingUwpDependency::issue_summary)
            .collect::<Vec<_>>(),
        "开始安装缺失的 UWP 依赖"
    );

    let client = client().unwrap_or_else(|_| GLOBAL_CLIENT.clone());

    emit_log(sender.as_ref(), crate::localized_text!("McDeps.logs.start"));

    for dependency in missing_dependencies {
        info!(
            dependency = %dependency.name,
            min_version = ?dependency.min_version,
            issue = %dependency.issue_summary(),
            "开始处理 UWP 依赖"
        );
        let package_family = dependency.pfn.clone();
        let request_body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("type", "PackageFamilyName")
            .append_pair("url", package_family.as_str())
            .append_pair("ring", "RP")
            .append_pair("lang", "en-US")
            .finish();

        let response = client
            .post("https://store.rg-adguard.net/api/GetFiles")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Origin", "https://store.rg-adguard.net")
            .header("Referer", "https://store.rg-adguard.net/")
            .body(request_body)
            .send()
            .await
            .with_context(|| format!("请求依赖下载页失败: {}", dependency.name))?;

        let status = response.status();
        let response_text = response
            .text()
            .await
            .with_context(|| format!("读取依赖下载页失败: {}", dependency.name))?;

        if !status.is_success() {
            emit_log(
                sender.as_ref(),
                crate::localized_text!(
                    "McDeps.logs.source_http_error",
                    pkg = dependency.name.clone(),
                ),
            );
            return Err(anyhow!("依赖源请求失败: {} ({status})", dependency.name));
        }

        let Some((asset_name, asset_url)) = select_best_candidate(&response_text, &dependency) else {
            emit_log(
                sender.as_ref(),
                crate::localized_text!("McDeps.logs.no_candidates", pkg = dependency.name.clone(),),
            );
            return Err(anyhow!("未找到可用依赖安装包: {}", dependency.name));
        };
        debug!(
            dependency = %dependency.name,
            asset_name = %asset_name,
            asset_url = %asset_url,
            "已选择 UWP 依赖安装包"
        );

        emit_log(
            sender.as_ref(),
            crate::localized_text!("McDeps.logs.download_start", name = asset_name.clone(),),
        );

        let temp = tempfile::tempdir()?;
        let download_path = temp.path().join(&asset_name);
        download_file(
            &client,
            &asset_url,
            &download_path,
            crate::localized_text!("McDeps.stages.download"),
            Some(asset_name.clone()),
            sender.as_ref(),
            None,
        )
        .await?;

        emit_progress(
            sender.as_ref(),
            80,
            crate::localized_text!("McDeps.stages.installing"),
            Some(asset_name.clone()),
        );

        validate_dependency_archive(&download_path, &dependency)?;
        install_appx_package_from_file(&download_path).await?;

        emit_progress(
            sender.as_ref(),
            90,
            crate::localized_text!("McDeps.stages.installing"),
            Some(dependency.name.clone()),
        );

        wait_for_condition(Duration::from_secs(90), Duration::from_secs(1), || {
            is_installed(&dependency.name, dependency.min_version.as_deref(), dependency.architecture)
        })
        .await
        .with_context(|| format!("安装后未检测到依赖: {}", dependency.name))?;

        emit_log(
            sender.as_ref(),
            crate::localized_text!(
                "McDeps.logs.detect_installed",
                pkg = dependency.name.clone(),
            ),
        );
        emit_progress(
            sender.as_ref(),
            100,
            crate::localized_text!("McDeps.stages.done-one"),
            Some(dependency.name.clone()),
        );
        info!(dependency = %dependency.name, "UWP 依赖安装并校验完成");
    }

    info!("所有缺失的 UWP 依赖安装完成");
    Ok(())
}

pub async fn install_game_input_runtime(
    plan: GameInputInstallPlan,
    sender: Option<UnboundedSender<DependencyEvent>>,
) -> Result<()> {
    let client = client().unwrap_or_else(|_| GLOBAL_CLIENT.clone());
    let installer_name = plan
        .installer_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("GameInputRedist.msi")
        .to_string();
    info!(
        installer_name = %installer_name,
        installer_path = %plan.installer_path.display(),
        installer_source = ?plan.source,
        "开始安装 GameInput Runtime"
    );

    if matches!(plan.source, GameInputInstallerSource::Download) {
        emit_log(
            sender.as_ref(),
            crate::localized_text!("McDeps.logs.download_start", name = installer_name.clone(),),
        );
        download_file(
            &client,
            GAMEINPUT_LATEST_DOWNLOAD_URL,
            &plan.installer_path,
            crate::localized_text!("McDeps.stages.download"),
            Some(installer_name.clone()),
            sender.as_ref(),
            None,
        )
        .await?;
    }

    emit_game_input_admin_notice(sender.as_ref(), &plan);

    emit_progress(
        sender.as_ref(),
        85,
        crate::localized_text!("McDeps.stages.installing"),
        Some(installer_name.clone()),
    );

    let installer_path = plan.installer_path.clone();
    crate::tasks::runtime::blocking::run_io(move || install_game_input_with_msi(&installer_path))
        .await
        .map_err(anyhow::Error::msg)
        .context("等待 GameInput MSI 安装线程失败")??;

    wait_for_condition(
        Duration::from_secs(90),
        Duration::from_secs(1),
        is_game_input_installed,
    )
    .await
    .context("安装后未检测到 GameInput Runtime")?;

    emit_progress(
        sender.as_ref(),
        100,
        crate::localized_text!("McDeps.stages.done-one"),
        Some(installer_name),
    );
    info!("GameInput Runtime 安装并校验完成");

    Ok(())
}

fn emit_log(sender: Option<&UnboundedSender<DependencyEvent>>, message: LocalizedText) {
    if let Some(sender) = sender {
        let _ = sender.send(DependencyEvent::Log(message));
    }
}

fn emit_progress(
    sender: Option<&UnboundedSender<DependencyEvent>>,
    percent: u32,
    stage: LocalizedText,
    target: Option<String>,
) {
    if let Some(sender) = sender {
        let _ = sender.send(DependencyEvent::Progress {
            percent: percent.min(100),
            stage,
            target,
        });
    }
}

fn emit_admin_required(sender: Option<&UnboundedSender<DependencyEvent>>, message: LocalizedText) {
    if let Some(sender) = sender {
        let _ = sender.send(DependencyEvent::AdminRequired(message));
    }
}

#[cfg(windows)]
fn emit_game_input_admin_notice(
    sender: Option<&UnboundedSender<DependencyEvent>>,
    plan: &GameInputInstallPlan,
) {
    if !developer_mode::is_process_elevated() {
        warn!(
            installer_path = %plan.installer_path.display(),
            "安装 GameInput Runtime 可能需要管理员权限"
        );
        emit_admin_required(
            sender,
            crate::localized_text!("LaunchPrereq.adminRunRequired"),
        );
    }
}

#[cfg(not(windows))]
fn emit_game_input_admin_notice(
    _sender: Option<&UnboundedSender<DependencyEvent>>,
    _plan: &GameInputInstallPlan,
) {
}

async fn download_file(
    client: &Client,
    url: &str,
    destination: &Path,
    stage_label: LocalizedText,
    target: Option<String>,
    sender: Option<&UnboundedSender<DependencyEvent>>,
    request_headers: Option<&HeaderMap>,
) -> Result<()> {
    const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(120);

    if let Some(parent) = destination.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("创建目录失败: {}", parent.display()))?;
    }

    let mut request = client.get(url);
    if let Some(headers) = request_headers {
        request = request.headers(headers.clone());
    }
    let mut response = request
        .send()
        .await
        .with_context(|| format!("下载失败: {url}"))?;

    let status = response.status();
    if !status.is_success() {
        return Err(anyhow!("下载失败，HTTP {status}: {url}"));
    }

    let total_len = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let mut file = tokio::fs::File::create(destination)
        .await
        .with_context(|| format!("创建下载文件失败: {}", destination.display()))?;

    emit_progress(sender, 0, stage_label.clone(), target.clone());

    let start = Instant::now();
    let mut downloaded = 0u64;
    let mut last_emitted_at = start;
    let mut last_emitted_percent = Some(0);
    while let Some(chunk) = response.chunk().await.context("读取下载数据失败")? {
        file.write_all(&chunk)
            .await
            .with_context(|| format!("写入下载文件失败: {}", destination.display()))?;
        downloaded = downloaded.saturating_add(chunk.len() as u64);

        let percent = total_len
            .map(|total| ((downloaded as f64 / total as f64) * 100.0).round() as u32)
            .unwrap_or_else(|| ((downloaded / 1024) % 100) as u32);
        let now = Instant::now();
        let should_emit = percent >= 100
            || last_emitted_percent != Some(percent)
                && now.saturating_duration_since(last_emitted_at) >= PROGRESS_EMIT_INTERVAL;
        if should_emit {
            emit_progress(sender, percent, stage_label.clone(), target.clone());
            last_emitted_at = now;
            last_emitted_percent = Some(percent);
        }
    }

    file.flush()
        .await
        .with_context(|| format!("刷新下载文件失败: {}", destination.display()))?;
    debug!(
        "依赖下载完成: url={}, path={}, elapsed={:.2?}",
        url,
        destination.display(),
        start.elapsed()
    );
    emit_progress(sender, 100, stage_label, target);

    Ok(())
}

#[cfg(windows)]
async fn install_appx_package_from_file(package_path: &Path) -> Result<()> {
    let package_path = package_path.to_path_buf();
    crate::tasks::runtime::blocking::run_io(move || install_appx_package(&package_path))
        .await
        .map_err(anyhow::Error::msg)
        .context("等待 APPX 安装线程失败")??;
    Ok(())
}

#[cfg(not(windows))]
async fn install_appx_package_from_file(_package_path: &Path) -> Result<()> {
    Err(anyhow!("UWP 依赖只能在 Windows 上安装"))
}

#[cfg(windows)]
fn install_appx_package(package_path: &Path) -> Result<()> {
    info!(package_path = %package_path.display(), "开始通过 PackageManager 安装 APPX 依赖");
    let package_manager = PackageManager::new().context("无法创建 PackageManager")?;
    let package_uri = Uri::CreateUri(&HSTRING::from(path_to_file_uri(package_path)?))
        .context("无法创建 APPX 文件 URI")?;
    let options = AddPackageOptions::new().context("无法创建 AddPackageOptions")?;
    options.SetForceAppShutdown(true).ok();
    options.SetForceTargetAppShutdown(true).ok();
    options.SetRetainFilesOnFailure(true).ok();

    let result = package_manager
        .AddPackageByUriAsync(&package_uri, &options)
        .context("启动 APPX 安装失败")?
        .join()
        .context("等待 APPX 安装完成失败")?;

    let extended_error = result.ExtendedErrorCode().unwrap_or(HRESULT(0));
    if extended_error != HRESULT(0) {
        let error_text = result
            .ErrorText()
            .map(|value| value.to_string_lossy())
            .unwrap_or_else(|_| String::new());
        return Err(anyhow!(
            "APPX 安装失败: code={:?}, message={}",
            extended_error,
            error_text
        ));
    }

    info!(package_path = %package_path.display(), "APPX 依赖安装完成");
    Ok(())
}

#[cfg(windows)]
fn install_game_input_with_msi(installer_path: &Path) -> Result<()> {
    verify_game_input_msi(installer_path)?;
    info!(installer_path = %installer_path.display(), "开始执行 GameInput MSI 安装");
    let installer = HSTRING::from(installer_path.to_string_lossy().to_string());

    unsafe {
        let previous_ui = MsiSetInternalUI(INSTALLUILEVEL_NONE, None);
        let result = MsiInstallProductW(PCWSTR(installer.as_ptr()), PCWSTR::null());
        let _ = MsiSetInternalUI(previous_ui, None);

        if result == 0 {
            info!(installer_path = %installer_path.display(), "GameInput MSI 安装调用返回成功");
            Ok(())
        } else {
            Err(anyhow!("GameInput MSI 安装失败，错误码 {result}"))
        }
    }
}

#[cfg(not(windows))]
fn install_game_input_with_msi(_installer_path: &Path) -> Result<()> {
    Err(anyhow!("GameInput Runtime 只能在 Windows 上安装"))
}

#[cfg(windows)]
fn path_to_file_uri(path: &Path) -> Result<String> {
    let canonical_path = std::fs::canonicalize(path)
        .with_context(|| format!("获取文件绝对路径失败: {}", path.display()))?;
    Url::from_file_path(&canonical_path)
        .map(|value| value.to_string())
        .map_err(|_| anyhow!("无法转换文件 URI: {}", canonical_path.display()))
}

async fn wait_for_condition<F>(
    timeout: Duration,
    interval: Duration,
    mut condition: F,
) -> Result<()>
where
    F: FnMut() -> bool,
{
    let started_at = Instant::now();
    while started_at.elapsed() <= timeout {
        if condition() {
            return Ok(());
        }
        sleep(interval).await;
    }

    Err(anyhow!("等待条件超时"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_store_link_entities_without_changing_signature_encoding() {
        let dependency = inspect_uwp_dependency(
            "Microsoft.NET.Native.Runtime.1.4", None, &[], PackageArchitecture::X64,
        ).unwrap();
        let html = r#"<a href="https://example.org/file?P1=1&amp;P2=404&amp;P3=2&amp;P4=a%2Bb%3D">Microsoft.NET.Native.Runtime.1.4_1.4.24201.0_x64__8wekyb3d8bbwe.Appx</a>"#;
        let (_, url) = select_best_candidate(html, &dependency).unwrap();
        assert_eq!(url, "https://example.org/file?P1=1&P2=404&P3=2&P4=a%2Bb%3D");
    }

    #[test]
    fn parses_installed_appx_package_rows() {
        let packages = parse_installed_uwp_packages(
            "Microsoft.GamingServices\t38.117.18001.0\tx64\r\nMicrosoft.VCLibs.140.00\t14.0.33519.0\tArm64\r\n",
        );

        assert_eq!(
            packages,
            [
                (
                    "Microsoft.GamingServices".to_string(),
                    "38.117.18001.0".to_string(),
                    "x64".to_string()
                ),
                (
                    "Microsoft.VCLibs.140.00".to_string(),
                    "14.0.33519.0".to_string(),
                    "Arm64".to_string()
                )
            ]
        );
    }

    #[test]
    fn installed_gaming_services_at_required_version_is_not_missing() {
        let missing = collect_missing_uwp_dependencies(Ok(vec![(
            "Microsoft.GamingServices".to_string(),
            "38.117.18001.0".to_string(),
            "Neutral".to_string(),
        )]), PackageArchitecture::X64)
        .expect("valid package snapshot");

        assert!(
            !missing
                .iter()
                .any(|dependency| dependency.name == "Microsoft.GamingServices")
        );
    }

    #[test]
    fn game_input_msi_requires_exact_native_x64_template() {
        assert!(msi_template_matches_host("x64;1033", PackageArchitecture::X64));
        assert!(!msi_template_matches_host("Intel;1033", PackageArchitecture::X64));
        assert!(!msi_template_matches_host("Arm64;1033", PackageArchitecture::X64));
        assert!(!msi_template_matches_host("x64,Arm64;1033", PackageArchitecture::X64));
        assert!(!msi_template_matches_host("x64;1033", PackageArchitecture::Arm64));
        assert!(!msi_template_matches_host("Arm64;1033", PackageArchitecture::Arm64));
    }

    #[test]
    fn framework_architecture_is_not_host_architecture() {
        assert!(architecture_matches("Arm64", PackageArchitecture::Arm64));
        assert!(!architecture_matches("Arm", PackageArchitecture::Arm64));
        assert!(!architecture_matches("x64", PackageArchitecture::Arm64));
        assert!(architecture_matches("Neutral", PackageArchitecture::X64));
        assert!(!architecture_matches("Neutral", PackageArchitecture::Unknown));
        let rows = vec![("Microsoft.VCLibs.140.00".into(), "14.0.33519.0".into(), "Arm64".into())];
        assert!(inspect_uwp_dependency("Microsoft.VCLibs.140.00", None, &rows, PackageArchitecture::X64).is_some());
        assert!(inspect_uwp_dependency("Microsoft.VCLibs.140.00", None, &rows, PackageArchitecture::Arm64).is_none());
    }

    #[test]
    fn package_query_failure_is_not_treated_as_missing_packages() {
        let result = collect_missing_uwp_dependencies(Err(anyhow!("package query failed")), PackageArchitecture::X64);

        assert!(result.is_err());
    }
}
