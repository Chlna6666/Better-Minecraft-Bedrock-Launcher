use crate::core::minecraft::package_architecture::{ArchitectureRequirement, Compatibility, inspect_instance};
use crate::utils::developer_mode;
use crate::utils::mc_dependency::{
    GameInputInstallPlan, MissingUwpDependency, compute_missing_uwp_dependencies,
    plan_game_input_install,
};
use crate::utils::mc_dependency::windows_app_sdk::{self, InstallPlan};
use tracing::info;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchPlatform {
    Uwp,
    Gdk,
}

#[derive(Clone, Debug)]
pub struct LaunchPrerequisiteCheck {
    pub platform: LaunchPlatform,
    pub architecture: ArchitectureRequirement,
    pub developer_mode_required: bool,
    pub missing_uwp_dependencies: Vec<MissingUwpDependency>,
    pub game_input_plan: Option<GameInputInstallPlan>,
    pub windows_app_sdk_plan: Option<InstallPlan>,
}

impl LaunchPrerequisiteCheck {
    pub fn has_issues(&self) -> bool {
        self.architecture.compatibility == Compatibility::Unsupported
            || self.developer_mode_required
            || !self.missing_uwp_dependencies.is_empty()
            || self.game_input_plan.is_some()
            || self.windows_app_sdk_plan.is_some()
    }
}

pub fn detect_platform(kind: &str) -> LaunchPlatform {
    if kind.eq_ignore_ascii_case("gdk") {
        LaunchPlatform::Gdk
    } else {
        LaunchPlatform::Uwp
    }
}

pub fn check_prerequisites(kind: &str, package_folder: &str) -> LaunchPrerequisiteCheck {
    let architecture = inspect_instance(std::path::Path::new(package_folder));
    let dependencies = compute_missing_uwp_dependencies(architecture.package);
    check(kind, package_folder, dependencies, architecture)
}

#[cfg(target_os = "windows")]
pub(crate) fn inspect_prerequisites(kind: &str, package_folder: &str) -> anyhow::Result<LaunchPrerequisiteCheck> {
    anyhow::ensure!(std::path::Path::new(package_folder).is_dir(), "Instance directory no longer exists");
    let architecture = inspect_instance(std::path::Path::new(package_folder));
    let dependencies = crate::utils::mc_dependency::inspect_uwp_dependencies(architecture.package)?;
    Ok(check(kind, package_folder, dependencies, architecture))
}

fn check(kind: &str, package_folder: &str, missing_uwp_dependencies: Vec<MissingUwpDependency>, architecture: ArchitectureRequirement) -> LaunchPrerequisiteCheck {
    let platform = detect_platform(kind);
    let check = match platform {
        LaunchPlatform::Uwp => LaunchPrerequisiteCheck {
            platform,
            architecture: architecture.clone(),
            developer_mode_required: !developer_mode::is_enabled(),
            missing_uwp_dependencies,
            game_input_plan: None,
            windows_app_sdk_plan: None,
        },
        LaunchPlatform::Gdk => LaunchPrerequisiteCheck {
            platform,
            architecture: architecture.clone(),
            developer_mode_required: false,
            // GDK packages still load shared Microsoft Store/UWP runtimes such as
            // VCLibs and Gaming Services. Check the same registered packages before
            // launch instead of waiting for Minecraft to fail with a missing DLL.
            missing_uwp_dependencies,
            game_input_plan: plan_game_input_install(package_folder, architecture.package),
            windows_app_sdk_plan: windows_app_sdk::plan_install(package_folder, architecture.package),
        },
    };

    info!(
        kind,
        package_folder,
        platform = ?check.platform,
        developer_mode_required = check.developer_mode_required,
        missing_uwp_dependencies = check.missing_uwp_dependencies.len(),
        game_input_required = check.game_input_plan.is_some(),
        windows_app_sdk_required = check.windows_app_sdk_plan.is_some(),
        "启动前检查已完成"
    );
    check
}

#[cfg(test)]
mod tests {
    use super::{LaunchPlatform, detect_platform};

    #[test]
    fn only_unsupported_architecture_blocks_otherwise_ready_launch() {
        use crate::core::minecraft::package_architecture::{ArchitectureRequirement, Compatibility};
        for compatibility in [Compatibility::Native, Compatibility::Emulated, Compatibility::Unknown, Compatibility::Unsupported] {
            let check = super::LaunchPrerequisiteCheck {
                platform: LaunchPlatform::Uwp,
                architecture: ArchitectureRequirement { compatibility, ..Default::default() },
                developer_mode_required: false,
                missing_uwp_dependencies: Vec::new(),
                game_input_plan: None,
                windows_app_sdk_plan: None,
            };
            assert_eq!(check.has_issues(), compatibility == Compatibility::Unsupported);
        }
    }

    #[test]
    fn detects_platform_without_changing_the_mapping() {
        assert_eq!(detect_platform("GDK"), LaunchPlatform::Gdk);
        assert_eq!(detect_platform("gdk"), LaunchPlatform::Gdk);
        assert_eq!(detect_platform("UWP"), LaunchPlatform::Uwp);
        assert_eq!(detect_platform("release"), LaunchPlatform::Uwp);
    }
}
