//! Read-only runner compatibility inspection. A detected version is not proof of
//! game compatibility; the actual GDK components must also be present.
use super::{
    ROUNDMCDEV_RELEASE_TAG, Runner, RunnerKind, SyncBackend, find_in_path, is_executable_file,
    read_proton_gdk_metadata, roundmcdev_bundle_root, runner_runtime_root, sync_backend,
};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RuntimeComponentStatus {
    Present,
    Missing,
    Incompatible,
    Unknown,
    Optional,
    /// 不阻断启动，但会明显影响体验的状态（例如缺少 Wine 快速同步后端）。
    Warning,
}

#[derive(Clone, Debug)]
pub(crate) struct RuntimeComponent {
    pub(crate) name: &'static str,
    pub(crate) detail: String,
    pub(crate) status: RuntimeComponentStatus,
    pub(crate) required: bool,
}

pub(super) struct Inspection {
    pub(super) runner: Option<Runner>,
    pub(super) components: Vec<RuntimeComponent>,
    pub(super) reason: Option<String>,
    pub(super) missing_i386_loader: bool,
}
impl Inspection {
    fn add(
        &mut self,
        name: &'static str,
        detail: String,
        status: RuntimeComponentStatus,
        required: bool,
    ) {
        if required
            && matches!(
                status,
                RuntimeComponentStatus::Missing | RuntimeComponentStatus::Incompatible
            )
            && self.reason.is_none()
        {
            self.reason = Some(format!("{name}: {detail}"));
        }
        self.components.push(RuntimeComponent {
            name,
            detail,
            status,
            required,
        });
    }
    fn executable(
        &mut self,
        name: &'static str,
        candidates: &[PathBuf],
        required: bool,
    ) -> Option<PathBuf> {
        let selected = candidates
            .iter()
            .find(|path| is_executable_file(path))
            .cloned();
        match selected.as_ref() {
            Some(path) => self.add(
                name,
                path.display().to_string(),
                RuntimeComponentStatus::Present,
                required,
            ),
            None => self.add(
                name,
                candidates
                    .first()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                RuntimeComponentStatus::Missing,
                required,
            ),
        }
        selected
    }
    fn file(&mut self, name: &'static str, candidates: &[PathBuf], required: bool) {
        let selected = candidates.iter().find(|path| path.is_file());
        self.add(
            name,
            selected
                .or_else(|| candidates.first())
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            if selected.is_some() {
                RuntimeComponentStatus::Present
            } else {
                RuntimeComponentStatus::Missing
            },
            required,
        );
    }
}

fn short_text(path: &Path) -> Option<String> {
    let mut value = String::new();
    fs::File::open(path)
        .ok()?
        .take(4096)
        .read_to_string(&mut value)
        .ok()?;
    value
        .lines()
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// Version probes do not create a Wine prefix or execute a game. Restrict the
// output, bound the wait, and avoid a pipe that can deadlock when a child exits.
fn version_command(program: &Path, libraries: &[PathBuf]) -> Option<String> {
    let output = tempfile::tempfile().ok()?;
    let mut command = Command::new(program);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(output.try_clone().ok()?)
        .stderr(Stdio::null())
        .env("WINEDEBUG", "-all");
    if !libraries.is_empty() {
        let inherited = std::env::var_os("LD_LIBRARY_PATH");
        let paths = libraries.iter().cloned().chain(
            inherited
                .as_ref()
                .into_iter()
                .flat_map(std::env::split_paths),
        );
        command.env("LD_LIBRARY_PATH", std::env::join_paths(paths).ok()?);
    }
    let mut child = command.spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            _ if started.elapsed() < Duration::from_millis(350) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    use std::io::{Seek, SeekFrom};
    let mut output = output;
    output.seek(SeekFrom::Start(0)).ok()?;
    let mut version = String::new();
    output.take(512).read_to_string(&mut version).ok()?;
    version
        .lines()
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn umu_metadata(path: &Path) -> Option<(String, Option<(u32, u32)>)> {
    let mut zip = zip::ZipArchive::new(fs::File::open(path).ok()?).ok()?;
    let name = zip
        .file_names()
        .filter_map(Result::ok)
        .find(|n| n.starts_with("umu_launcher-") && n.ends_with(".dist-info/METADATA"))?
        .into_owned();
    let mut metadata = String::new();
    zip.by_name(&name)
        .ok()?
        .take(32 * 1024)
        .read_to_string(&mut metadata)
        .ok()?;
    let version = metadata
        .lines()
        .find_map(|l| l.strip_prefix("Version: "))?
        .to_owned();
    // Apply only a simple declared minimum; don't guess for compound constraints.
    let requirement = metadata
        .lines()
        .find_map(|l| l.strip_prefix("Requires-Python: >="))
        .and_then(parse_pair);
    Some((version, requirement))
}

fn parse_pair(value: &str) -> Option<(u32, u32)> {
    let mut segments = value.trim().split('.');
    let major = segments.next()?.parse().ok()?;
    let minor = segments.next()?.parse().ok()?;
    if segments.next().is_some() {
        return None;
    }
    Some((major, minor))
}

fn parse_python_version(value: &str) -> Option<(u32, u32)> {
    let mut segments = value.strip_prefix("Python ")?.split('.');
    Some((
        segments.next()?.parse().ok()?,
        segments.next()?.parse().ok()?,
    ))
}

// Only a documented fixed bundle or a native ELF32 executable whose
// PT_INTERP explicitly names this loader warrants a hard dependency.
// A files/bin/wine entry point alone proves neither legacy 32-bit nor WoW64.
fn requires_i386_loader(path: &Path) -> bool {
    use std::io::{Seek, SeekFrom};
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 52];
    if file.read_exact(&mut header).is_err()
        || &header[..4] != b"\x7fELF"
        || header[4] != 1 // ELFCLASS32
        || header[5] != 1 // ELFDATA2LSB
        || u16::from_le_bytes([header[18], header[19]]) != 3
    // EM_386
    {
        return false;
    }
    let phoff = u32::from_le_bytes(header[28..32].try_into().unwrap()) as u64;
    let phentsize = u16::from_le_bytes(header[42..44].try_into().unwrap()) as u64;
    let phnum = u16::from_le_bytes(header[44..46].try_into().unwrap()) as u64;
    if phentsize < 32 || phnum > 256 {
        return false;
    }
    for index in 0..phnum {
        let mut program = [0u8; 32];
        if file
            .seek(SeekFrom::Start(phoff + index * phentsize))
            .is_err()
            || file.read_exact(&mut program).is_err()
        {
            return false;
        }
        if u32::from_le_bytes(program[..4].try_into().unwrap()) != 3 {
            // PT_INTERP
            continue;
        }
        let offset = u32::from_le_bytes(program[4..8].try_into().unwrap()) as u64;
        let size = u32::from_le_bytes(program[16..20].try_into().unwrap()) as usize;
        let expected = b"/lib/ld-linux.so.2\0";
        if size != expected.len() || file.seek(SeekFrom::Start(offset)).is_err() {
            return false;
        }
        let mut value = [0u8; 19];
        return file.read_exact(&mut value).is_ok() && value == *expected;
    }
    false
}

fn inspect_i386_loader(report: &mut Inspection, root: &Path, fixed_kit: bool, loader: &Path) {
    use RuntimeComponentStatus::*;
    let required = fixed_kit
        || [
            "files/bin/wine",
            "files/bin/wineserver",
            "files/bin/wineboot",
            "files/bin-wow64/wine",
        ]
        .into_iter()
        .any(|name| requires_i386_loader(&root.join(name)));
    let present = loader.is_file();
    report.missing_i386_loader = required && !present && report.reason.is_none();
    report.add(
        "glibc (32-bit)",
        loader.display().to_string(),
        if present {
            Present
        } else if required {
            Missing
        } else {
            Unknown
        },
        required,
    );
}

fn inspect_runner(report: &mut Inspection, runner: &Runner, versions: bool) {
    use RuntimeComponentStatus::*;
    if runner.kind == RunnerKind::Wine {
        let version = versions
            .then(|| version_command(&runner.executable, &[]))
            .flatten()
            .unwrap_or_default();
        report.add(
            "Wine",
            format!("{version} · {}", t!("LinuxRuntime.wine_not_gdk")),
            Incompatible,
            true,
        );
        return;
    }
    let Some(root) = runner_runtime_root(runner) else {
        report.add(
            "Proton-GDK",
            runner.executable.display().to_string(),
            Missing,
            true,
        );
        return;
    };
    let bundle = roundmcdev_bundle_root(runner);
    let metadata_root = bundle.as_ref().unwrap_or(&root);
    let metadata = read_proton_gdk_metadata(metadata_root);
    let proton_version = short_text(&root.join("version"));
    let detail = metadata
        .as_ref()
        .map(|metadata| format!("{} · {}", metadata.repository, metadata.release_tag))
        .or_else(|| proton_version.clone())
        .unwrap_or_else(|| root.display().to_string());
    let status = if metadata.as_ref().is_some_and(|m| {
        m.repository == "RoundMCDev/ProtonGDK-Release" && m.release_tag != ROUNDMCDEV_RELEASE_TAG
    }) {
        // The selected managed build differs from BMCBL's current tested pin,
        // which does not necessarily mean it is older or unusable.
        Unknown
    } else if metadata.is_some() || proton_version.is_some() {
        Present
    } else {
        Unknown
    };
    report.add("Proton-GDK", detail, status, false);

    let wine_paths = ["files/bin/wine", "files/bin-wow64/wine"].map(|p| root.join(p));
    let wine = report.executable("Wine", &wine_paths, true);
    if let Some(path) = wine.as_ref().filter(|_| versions) {
        let libraries = [root.join("files/lib64"), root.join("files/lib")];
        if let Some(version) = version_command(path, &libraries) {
            if let Some(component) = report.components.last_mut() {
                component.detail = version;
            }
        } else if let Some(component) = report.components.last_mut() {
            component.status = Unknown;
        }
    }
    report.executable(
        "wineserver",
        &["files/bin/wineserver", "files/bin-wow64/wineserver"].map(|p| root.join(p)),
        true,
    );
    // 没有 ntsync/fsync 时每次 Win32 等待都往返 wineserver；只作为非致命警告报告，不阻断启动。
    if let Some(backend) = sync_backend::detect(&root) {
        report.add(
            SyncBackend::COMPONENT_NAME,
            backend.description(),
            if backend.is_warning() {
                RuntimeComponentStatus::Warning
            } else {
                RuntimeComponentStatus::Present
            },
            false,
        );
    }
    report.executable(
        "wineboot",
        &["files/bin/wineboot", "files/bin-wow64/wineboot"].map(|p| root.join(p)),
        true,
    );
    let fixed_kit = bundle.is_some()
        && metadata.as_ref().is_some_and(|m| {
            m.repository == "RoundMCDev/ProtonGDK-Release"
                && m.release_tag == ROUNDMCDEV_RELEASE_TAG
        });
    inspect_i386_loader(report, &root, fixed_kit, Path::new("/lib/ld-linux.so.2"));
    let gdk = [
        "files/lib/wine/x86_64-windows",
        "files/lib64/wine/x86_64-windows",
    ]
    .map(|p| root.join(p));
    report.file(
        "xgameruntime.dll",
        &gdk.clone().map(|p| p.join("xgameruntime.dll")),
        runner.kind != RunnerKind::Umu,
    );
    // The native GameInput redistributable is installed per game (not from
    // this Wine stub); absent stub is diagnostic rather than a hard failure.
    report.file(
        "gameinput.dll",
        &gdk.map(|p| p.join("gameinput.dll")),
        false,
    );
    for (name, file) in [
        ("DXVK", "files/lib/wine/dxvk/version"),
        ("VKD3D-Proton", "files/lib/wine/vkd3d-proton/version"),
    ] {
        let version = short_text(&root.join(file));
        report.add(
            name,
            version.clone().unwrap_or_default(),
            if version.is_some() { Present } else { Unknown },
            false,
        );
    }

    if runner.kind == RunnerKind::Umu {
        let umu = umu_metadata(&runner.executable);
        report.add(
            "UMU",
            umu.as_ref()
                .map(|m| m.0.clone())
                .unwrap_or_else(|| runner.executable.display().to_string()),
            if umu.is_some() { Present } else { Unknown },
            false,
        );
        let Some(bundle) = bundle else {
            report.add(
                "RoundMCDev",
                runner.executable.display().to_string(),
                Missing,
                true,
            );
            return;
        };
        let requirement = umu.as_ref().and_then(|m| m.1);
        let python = find_in_path("python3");
        let python_version = python
            .as_ref()
            .filter(|_| versions)
            .and_then(|path| version_command(path, &[]));
        let python_status = match (
            python.as_ref(),
            python_version.as_deref().and_then(parse_python_version),
            requirement,
        ) {
            (None, _, _) => Missing,
            (Some(_), Some(installed), Some(min)) if installed < min => Incompatible,
            (Some(_), Some(_), Some(_)) => Present,
            _ => Unknown,
        };
        let mut detail = python_version
            .or_else(|| python.map(|p| p.display().to_string()))
            .unwrap_or_default();
        if let Some((major, minor)) = requirement {
            detail.push_str(&format!(" (>= {major}.{minor})"));
        }
        report.add("Python", detail, python_status, true);
        // Steam Linux Runtime is bundled; UMU_RUNTIME_UPDATE=0 in the launcher.
        let steamrt = bundle.join("umu/steamrt3/VERSIONS.txt");
        let version = fs::File::open(&steamrt).ok().and_then(|f| {
            let mut s = String::new();
            f.take(8192).read_to_string(&mut s).ok()?;
            s.lines()
                .find_map(|l| l.strip_prefix("depot\t"))
                .map(|l| l.split('\t').next().unwrap_or(l).to_owned())
        });
        report.add(
            "Steam Linux Runtime",
            version
                .clone()
                .unwrap_or_else(|| steamrt.display().to_string()),
            if version.is_some() { Present } else { Unknown },
            false,
        );
        report.add(
            "GameRunningFixKit",
            bundle.join("gameFix").display().to_string(),
            if bundle.join("gameFix").is_dir() {
                Present
            } else {
                Missing
            },
            true,
        );
        report.file(
            "GamePatch",
            &[bundle.join("GamePatch/gdk/mcpatcher_core.dll")],
            true,
        );
    }
    // Checking loader files or a vulkaninfo executable is not proof the
    // physical device exposes the extensions required by DXVK/VKD3D.
    let vulkan = find_in_path("vulkaninfo");
    report.add(
        "Vulkan",
        vulkan
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
        Unknown,
        false,
    );
}

pub(super) fn inspect(resolved: Result<Runner, String>) -> Inspection {
    let (runner, reason) = match resolved {
        Ok(runner) => (Some(runner), None),
        Err(reason) => (None, Some(reason)),
    };
    let mut report = Inspection {
        runner: runner.clone(),
        components: Vec::new(),
        reason,
        missing_i386_loader: false,
    };
    if let Some(runner) = runner.as_ref() {
        inspect_runner(&mut report, runner, true);
    } else {
        report.add(
            "Proton-GDK",
            String::new(),
            RuntimeComponentStatus::Missing,
            false,
        );
        if let Some(path) = find_in_path("wine") {
            report.add(
                "Wine",
                version_command(&path, &[]).unwrap_or_else(|| path.display().to_string()),
                RuntimeComponentStatus::Incompatible,
                false,
            );
        } else {
            report.add(
                "Wine",
                String::new(),
                RuntimeComponentStatus::Optional,
                false,
            );
        }
    }
    if !report.components.iter().any(|c| c.name == "Wine") {
        report.add(
            "Wine",
            String::new(),
            RuntimeComponentStatus::Optional,
            false,
        );
    }
    // tar is needed by the installer, not to start a complete runtime.
    if let Some(path) = find_in_path("tar") {
        report.add(
            "tar",
            path.display().to_string(),
            RuntimeComponentStatus::Present,
            false,
        );
    } else {
        report.add("tar", String::new(), RuntimeComponentStatus::Missing, false);
    }
    if report.reason.is_some() {
        report.runner = None;
    }
    report
}

pub(super) fn validate(runner: &Runner) -> Result<(), String> {
    if runner.kind == RunnerKind::Wine {
        return Ok(());
    }
    let mut report = Inspection {
        runner: None,
        components: Vec::new(),
        reason: None,
        missing_i386_loader: false,
    };
    inspect_runner(&mut report, runner, true);
    match report.reason {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn loader_report(root: &Path, fixed_kit: bool, loader: &Path) -> Inspection {
        let mut report = Inspection {
            runner: None,
            components: Vec::new(),
            reason: None,
            missing_i386_loader: false,
        };
        inspect_i386_loader(&mut report, root, fixed_kit, loader);
        report
    }

    #[test]
    fn unknown_elf64_is_not_blocked_but_known_bundle_requires_loader() {
        let runtime = tempfile::tempdir().unwrap();
        let root = runtime.path();
        fs::create_dir_all(root.join("files/bin")).unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        fs::write(root.join("files/bin/wine"), elf).unwrap();
        let loader = root.join("absent-loader");
        let report = loader_report(root, false, &loader);
        assert!(!report.missing_i386_loader);
        assert!(report.reason.is_none());
        assert_eq!(report.components[0].status, RuntimeComponentStatus::Unknown);
        let report = loader_report(root, true, &loader);
        assert!(report.missing_i386_loader);
        assert!(report.reason.is_some());
        assert_eq!(report.components[0].status, RuntimeComponentStatus::Missing);
    }

    #[test]
    fn elf32_with_explicit_i386_interpreter_requires_loader() {
        let runtime = tempfile::tempdir().unwrap();
        let root = runtime.path();
        fs::create_dir_all(root.join("files/bin")).unwrap();
        let mut elf = [0u8; 103];
        elf[..6].copy_from_slice(b"\x7fELF\x01\x01");
        elf[18..20].copy_from_slice(&3u16.to_le_bytes()); // EM_386
        elf[28..32].copy_from_slice(&52u32.to_le_bytes()); // phoff
        elf[42..44].copy_from_slice(&32u16.to_le_bytes()); // phentsize
        elf[44..46].copy_from_slice(&1u16.to_le_bytes()); // phnum
        elf[52..56].copy_from_slice(&3u32.to_le_bytes()); // PT_INTERP
        elf[56..60].copy_from_slice(&84u32.to_le_bytes()); // p_offset
        elf[68..72].copy_from_slice(&19u32.to_le_bytes()); // p_filesz
        elf[84..].copy_from_slice(b"/lib/ld-linux.so.2\0");
        fs::write(root.join("files/bin/wine"), elf).unwrap();
        let loader = root.join("absent-loader");
        assert!(loader_report(root, false, &loader).missing_i386_loader);
        fs::write(&loader, b"fixture").unwrap();
        assert!(!loader_report(root, false, &loader).missing_i386_loader);
    }
    #[test]
    fn versions_compare_numerically() {
        assert_eq!(parse_pair("3.10"), Some((3, 10)));
        assert_eq!(parse_pair("3.10, <4"), None);
        assert_eq!(parse_python_version("Python 3.9.13"), Some((3, 9)));
        assert!(parse_python_version("Python 3.9.13") < parse_pair("3.10"));
        assert!(parse_python_version("Python 3.15.3") > parse_pair("3.10"));
    }
    #[test]
    fn missing_runner_is_not_ready() {
        let report = inspect(Err("missing".to_owned()));
        assert!(report.runner.is_none());
        assert_eq!(report.reason.as_deref(), Some("missing"));
    }
    #[test]
    fn incomplete_explicit_proton_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Runner {
            executable: dir.path().join("proton"),
            kind: RunnerKind::Proton,
            steam_root: None,
        };
        let mut report = Inspection {
            runner: None,
            components: Vec::new(),
            reason: None,
            missing_i386_loader: false,
        };
        inspect_runner(&mut report, &runner, false);
        assert!(report.reason.is_some());
        assert!(
            report
                .components
                .iter()
                .any(|c| c.name == "Wine" && c.status == RuntimeComponentStatus::Missing)
        );
    }
}
