//! Build an explicit, read-only repair plan for the selected Linux runner.
//! System packages and the managed runner are different actions: the launcher
//! never runs a package manager before the user has accepted this exact plan.
use super::{
    LinuxInstallPlan, OsRelease, ProtonGdkSource, Runner, RunnerKind, RuntimeComponent,
    RuntimeComponentStatus, contains_family, file_ops, find_in_path, installed_proton_gdk_runner,
    is_executable_file,
};
use std::os::unix::fs::MetadataExt as _;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Host {
    Loader32,
    Python,
    Tar,
}
impl Host {
    fn name(self) -> &'static str {
        match self {
            Self::Loader32 => "glibc (32-bit)",
            Self::Python => "Python",
            Self::Tar => "tar",
        }
    }
}
#[derive(Clone, Debug, Default)]
pub(crate) struct SetupPlan {
    pub(crate) bundle: Option<ProtonGdkSource>,
    pub(crate) host: Option<LinuxInstallPlan>,
    pub(crate) manual: Vec<&'static str>,
    pub(crate) selected: Option<ProtonGdkSource>,
}
impl SetupPlan {
    pub(crate) fn can_install(&self) -> bool {
        self.manual.is_empty() && (self.bundle.is_some() || self.host.is_some())
    }
}

// pkexec elevates the package manager itself. Do not resolve either program
// through a user-writable PATH or permit a wrapper in an arbitrary directory.
fn trusted_program(names: &[&str]) -> Option<PathBuf> {
    ["/usr/bin", "/usr/sbin", "/bin", "/sbin"]
        .iter()
        .flat_map(|dir| names.iter().map(move |name| Path::new(dir).join(name)))
        .find_map(|path| {
            let canonical = path.canonicalize().ok()?;
            if !is_executable_file(&canonical) {
                return None;
            }
            for entry in canonical.ancestors() {
                let metadata = entry.metadata().ok()?;
                if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
                    return None;
                }
            }
            Some(canonical)
        })
}

#[derive(Clone, Copy)]
enum Family {
    Rpm,
    Debian,
    Arch,
    Suse,
}
fn family(os: &OsRelease) -> Option<Family> {
    let names = format!("{} {}", os.id, os.id_like).to_ascii_lowercase();
    if contains_family(&names, &["fedora", "rhel", "centos", "rocky", "almalinux"]) {
        Some(Family::Rpm)
    } else if contains_family(&names, &["debian", "ubuntu", "mint", "pop"]) {
        Some(Family::Debian)
    } else if contains_family(&names, &["arch", "manjaro", "endeavouros"]) {
        Some(Family::Arch)
    } else if contains_family(
        &names,
        &["suse", "opensuse", "opensuse-tumbleweed", "opensuse-leap"],
    ) {
        Some(Family::Suse)
    } else {
        None
    }
}
impl Family {
    fn package(self, need: Host) -> &'static str {
        match (self, need) {
            (Self::Rpm, Host::Loader32) => "glibc.i686",
            (Self::Debian, Host::Loader32) => "libc6-i386",
            (Self::Arch, Host::Loader32) => "lib32-glibc",
            (Self::Suse, Host::Loader32) => "glibc-32bit",
            (Self::Arch, Host::Python) => "python",
            (_, Host::Python) => "python3",
            (_, Host::Tar) => "tar",
        }
    }
    fn command(self) -> (&'static [&'static str], &'static [&'static str]) {
        match self {
            Self::Rpm => (&["dnf5", "dnf"], &["-y", "install"]),
            Self::Debian => (&["apt-get"], &["-y", "install"]),
            Self::Arch => (&["pacman"], &["-S", "--needed", "--noconfirm"]),
            Self::Suse => (&["zypper"], &["--non-interactive", "install"]),
        }
    }
}

fn package_plan(
    os: &OsRelease,
    distribution: Arc<str>,
    needs: &[Host],
) -> Option<LinuxInstallPlan> {
    if needs.is_empty()
        || !cfg!(target_arch = "x86_64")
        || Path::new("/run/ostree-booted").is_file()
    {
        return None;
    }
    let family = family(os)?;
    let (names, flags) = family.command();
    let packages: Vec<Arc<str>> = needs
        .iter()
        .map(|need| Arc::from(family.package(*need)))
        .collect();
    let arguments = flags
        .iter()
        .map(|arg| Arc::from(*arg))
        .chain(packages.iter().cloned())
        .collect::<Vec<_>>();
    Some(LinuxInstallPlan {
        distribution_name: distribution,
        authorization_program: trusted_program(&["pkexec"])?,
        package_manager: trusted_program(names)?,
        arguments: arguments.into(),
        packages: packages.into(),
    })
}

pub(super) fn loader_plan(os: &OsRelease, distribution: Arc<str>) -> Option<LinuxInstallPlan> {
    package_plan(os, distribution, &[Host::Loader32])
}
fn missing(component: &RuntimeComponent) -> bool {
    component.required
        && matches!(
            component.status,
            RuntimeComponentStatus::Missing | RuntimeComponentStatus::Incompatible
        )
}
fn host_component(name: &str) -> Option<Host> {
    match name {
        "glibc (32-bit)" => Some(Host::Loader32),
        "Python" => Some(Host::Python),
        "tar" => Some(Host::Tar),
        _ => None,
    }
}

pub(super) fn plan(
    os: &OsRelease,
    distribution: Arc<str>,
    runner: Option<&Runner>,
    components: &mut Vec<RuntimeComponent>,
    blocked: bool,
) -> SetupPlan {
    if !blocked {
        return SetupPlan::default();
    }
    let cfg = crate::config::settings::read().unwrap_or_default();
    let configured = PathBuf::from(&cfg.launcher.proton_gdk_runner);
    let managed_root = file_ops::runners_dir();
    let explicit_custom =
        !configured.as_os_str().is_empty() && !configured.starts_with(&managed_root);
    let source = runner
        .filter(|r| r.kind != RunnerKind::Wine)
        .and_then(|r| installed_proton_gdk_runner(r.executable.clone()).source)
        .unwrap_or_else(|| ProtonGdkSource::from_config(&cfg.launcher.proton_gdk_source));
    let mut result = SetupPlan {
        selected: Some(source),
        ..Default::default()
    };
    let mut needs = Vec::new();
    let mut needs_bundle = runner.is_none_or(|r| r.kind == RunnerKind::Wine);
    for component in components.iter().filter(|c| missing(c)) {
        if component.name == "Python" && component.status == RuntimeComponentStatus::Incompatible {
            // Do not infer that a distribution's configured repositories have a
            // new enough Python (or upgrade unrelated system software).
            result.manual.push("Python");
        } else if let Some(need) = host_component(component.name) {
            if !needs.contains(&need) {
                needs.push(need);
            }
        } else {
            needs_bundle = true;
        }
    }
    if needs_bundle {
        if explicit_custom || !cfg!(target_arch = "x86_64") {
            result.manual.push("Proton-GDK");
        } else {
            result.bundle = Some(source);
            // The fixed kit includes Wine and UMU. Install neither a second
            // system Wine nor a separate global UMU when using this bundle.
            for (name, needed, present) in [
                ("tar", true, find_in_path("tar").is_some()),
                (
                    "Python",
                    source == ProtonGdkSource::RoundMcDev,
                    find_in_path("python3").is_some(),
                ),
                (
                    "glibc (32-bit)",
                    source == ProtonGdkSource::RoundMcDev,
                    Path::new("/lib/ld-linux.so.2").is_file(),
                ),
            ] {
                if !needed {
                    continue;
                }
                let need = host_component(name).expect("known host component");
                if !present && !needs.contains(&need) {
                    needs.push(need);
                }
                if let Some(row) = components.iter_mut().find(|c| c.name == name) {
                    row.required = true;
                } else {
                    components.push(RuntimeComponent {
                        name,
                        detail: String::new(),
                        required: true,
                        status: if present {
                            RuntimeComponentStatus::Present
                        } else {
                            RuntimeComponentStatus::Missing
                        },
                    });
                }
            }
            // Distinguish a detected stock Wine from the Wine embedded in the
            // chosen kit. Stock Wine is not part of this installation.
            if runner.is_none_or(|r| r.kind == RunnerKind::Wine) {
                if let Some(stock) = components.iter_mut().find(|c| c.name == "Wine") {
                    stock.name = "System Wine";
                    stock.required = false;
                    stock.status = RuntimeComponentStatus::Optional;
                }
            }
            if let Some(proton) = components.iter_mut().find(|c| c.name == "Proton-GDK") {
                proton.required = true;
            }
            // Show only the contents of the selected runtime; never all
            // competing downloads.
            let provided: &[&'static str] = if source == ProtonGdkSource::RoundMcDev {
                &[
                    "Proton-GDK",
                    "Wine",
                    "UMU",
                    "GameRunningFixKit",
                    "GamePatch",
                    "Steam Linux Runtime",
                ]
            } else {
                &["Proton-GDK", "Wine", "xgameruntime.dll"]
            };
            {
                for &name in provided {
                    if !components.iter().any(|c| c.name == name) {
                        components.push(RuntimeComponent {
                            name,
                            detail: String::new(),
                            required: true,
                            status: RuntimeComponentStatus::Missing,
                        });
                    }
                }
            }
        }
    }
    if !needs.is_empty() {
        result.host = package_plan(os, distribution, &needs);
        if result.host.is_none() {
            result.manual.extend(needs.iter().copied().map(Host::name));
        }
    }
    result.manual.sort_unstable();
    result.manual.dedup();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn package_names_match_detected_distribution_without_installing_stock_wine() {
        for (id, loader, python) in [
            ("fedora", "glibc.i686", "python3"),
            ("ubuntu", "libc6-i386", "python3"),
            ("arch", "lib32-glibc", "python"),
            ("opensuse-tumbleweed", "glibc-32bit", "python3"),
        ] {
            let os = OsRelease {
                id: id.into(),
                ..Default::default()
            };
            let f = family(&os).unwrap();
            assert_eq!(f.package(Host::Loader32), loader);
            assert_eq!(f.package(Host::Python), python);
            assert_eq!(f.package(Host::Tar), "tar");
        }
        assert!(family(&OsRelease::default()).is_none());
    }
    #[test]
    fn unknown_manual_items_prevent_automatic_install() {
        let mut p = SetupPlan {
            bundle: Some(ProtonGdkSource::RoundMcDev),
            ..Default::default()
        };
        assert!(p.can_install());
        p.manual.push("Python");
        assert!(!p.can_install());
    }
}
