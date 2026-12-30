use crate::utils::file_ops;
use serde::Deserialize;
use std::{fs, io, path::PathBuf};

use super::settings::AppStateConfig;

/// 当前首次运行引导版本。
///
/// v2 将旧的静态说明弹窗升级为会切换真实页面的交互式功能导览。
/// v3 从新用户实际操作路径重新组织导览，并补齐任务、管理内容、设置与工具页面。
/// v4 将引导改为自适应聚焦式布局：说明卡根据真实高光区域自动避让，窄窗口
/// 也保留 spotlight；演示数据只在真实任务/版本为空时出现。
/// 新的欢迎流程仍满足 v4 完成契约。已完成的用户可手动重看，不会因界面更新被强制重走。
pub const CURRENT_VERSION: u32 = 4;

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
struct LegacyVersionConfig {
    completed_version: u32,
    windows_completed_version: u32,
    linux_completed_version: u32,
}

fn legacy_file_path() -> PathBuf {
    file_ops::config_dir().join("onboarding.toml")
}

fn read_legacy() -> io::Result<LegacyVersionConfig> {
    let content = match fs::read_to_string(legacy_file_path()) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(LegacyVersionConfig::default());
        }
        Err(error) => return Err(error),
    };

    toml::from_str(&content).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Failed to parse legacy onboarding config: {error}"),
        )
    })
}

fn remove_legacy() -> io::Result<()> {
    match fs::remove_file(legacy_file_path()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn load_state() -> io::Result<AppStateConfig> {
    let config = super::settings::read()?;
    let mut state = config.app_state.clone();
    let legacy_path = legacy_file_path();
    let legacy_file_present = legacy_path.is_file();
    let legacy = read_legacy()?;

    let unified_version = state
        .onboarding_completed_version
        .max(state.legacy_onboarding_windows_completed_version)
        .max(state.legacy_onboarding_linux_completed_version)
        .max(legacy.completed_version)
        .max(legacy.windows_completed_version)
        .max(legacy.linux_completed_version);

    let needs_migration = unified_version != state.onboarding_completed_version
        || state.legacy_onboarding_windows_completed_version != 0
        || state.legacy_onboarding_linux_completed_version != 0
        || legacy_file_present;

    state.onboarding_completed_version = unified_version;
    state.legacy_onboarding_windows_completed_version = 0;
    state.legacy_onboarding_linux_completed_version = 0;

    if needs_migration {
        let migrated = state.clone();
        super::settings::update(|config| {
            config.app_state = migrated;
        })?;
        // 先确保统一状态已写入 settings.toml，再删除旧 onboarding.toml。
        super::settings::flush_now();
        remove_legacy()?;
    }

    Ok(state)
}

pub fn completed_version() -> io::Result<u32> {
    Ok(load_state()?.onboarding_completed_version)
}

#[must_use]
pub fn is_complete() -> bool {
    match completed_version() {
        Ok(version) => version >= CURRENT_VERSION,
        Err(error) => {
            tracing::warn!(?error, "failed to read onboarding version from main config");
            false
        }
    }
}

fn record_completion(config: &mut super::settings::Config, confirmed_stats: Option<bool>) {
    if config.app_state.onboarding_stats.take().is_some()
        && let Some(enabled) = confirmed_stats
    {
        config.launcher.stats_upload = enabled;
    }
    config.app_state.onboarding_completed_version = CURRENT_VERSION;
    config.app_state.legacy_onboarding_windows_completed_version = 0;
    config.app_state.legacy_onboarding_linux_completed_version = 0;
}

/// None for the classic guide: completing a flow without a statistics control
/// must not implicitly confirm its suggested value.
pub fn complete(confirmed_stats: Option<bool>) -> io::Result<()> {
    super::storage::persist_preference(|config| record_completion(config, confirmed_stats))?;
    remove_legacy()
}

/// 允许调试/迁移场景显式清空首次运行完成状态。
pub fn reset() -> io::Result<()> {
    super::settings::update(|config| {
        config.app_state.onboarding_completed_version = 0;
        config.app_state.legacy_onboarding_windows_completed_version = 0;
        config.app_state.legacy_onboarding_linux_completed_version = 0;
    })?;
    super::settings::flush_now();
    remove_legacy()
}

#[cfg(test)]
mod tests {
    use super::{CURRENT_VERSION, LegacyVersionConfig};
    use crate::config::settings::AppStateConfig;

    #[test]
    fn legacy_empty_config_defaults_to_incomplete() {
        let config: LegacyVersionConfig =
            toml::from_str("").expect("empty legacy onboarding config should deserialize");
        assert_eq!(config.completed_version, 0);
        assert_eq!(config.windows_completed_version, 0);
        assert_eq!(config.linux_completed_version, 0);
    }

    #[test]
    fn legacy_platform_versions_collapse_to_one_version() {
        let decoded: LegacyVersionConfig = toml::from_str(
            "completed_version = 1\nwindows_completed_version = 4\nlinux_completed_version = 3\n",
        )
        .expect("legacy onboarding config should deserialize");
        let unified = decoded
            .completed_version
            .max(decoded.windows_completed_version)
            .max(decoded.linux_completed_version);
        assert_eq!(unified, CURRENT_VERSION);
    }

    #[test]
    fn app_state_serializes_only_cross_platform_versions() {
        let state = AppStateConfig {
            agreement_accepted_version: 2,
            onboarding_completed_version: CURRENT_VERSION,
            legacy_onboarding_windows_completed_version: 4,
            legacy_onboarding_linux_completed_version: 3,
            ..Default::default()
        };
        let encoded = toml::to_string(&state).expect("app state should serialize");

        assert!(encoded.contains("agreement_accepted_version = 2"));
        assert!(encoded.contains("onboarding_completed_version = 4"));
        assert!(!encoded.contains("onboarding_windows_completed_version"));
        assert!(!encoded.contains("onboarding_linux_completed_version"));
    }

    #[test]
    fn telemetry_existing_profiles_keep_their_choice_and_require_both_gates() {
        for enabled in [false, true] {
            let mut config = crate::config::settings::default_config();
            config.launcher.stats_upload = enabled;
            let serialized = toml::to_string(&config).unwrap();
            assert!(!serialized.contains("onboarding_stats"));
            let mut config: crate::config::settings::Config = toml::from_str(&serialized).unwrap();
            assert_eq!(config.stats_choice(), enabled);
            assert!(!config.allows_startup_stats());
            super::record_completion(&mut config, Some(!enabled));
            assert_eq!(config.launcher.stats_upload, enabled);
            assert!(!config.allows_startup_stats());
            config.app_state.agreement_accepted_version =
                crate::config::agreement::CURRENT_AGREEMENT_VERSION;
            assert_eq!(config.allows_startup_stats(), enabled);
            config.app_state.onboarding_completed_version = 0;
            assert!(!config.allows_startup_stats());
        }
    }

    #[test]
    fn telemetry_classic_guide_does_not_confirm_an_unshown_default() {
        let mut config = crate::config::storage::first_run_config();
        config.app_state.agreement_accepted_version =
            crate::config::agreement::CURRENT_AGREEMENT_VERSION;
        super::record_completion(&mut config, None);
        assert!(config.app_state.onboarding_stats.is_none());
        assert!(!config.allows_startup_stats());
    }

    /// Exercise the actual settings file and startup decision in fresh processes.
    /// Never instantiate the telemetry SDK, including in the allowed case.
    #[cfg(windows)]
    #[test]
    fn telemetry_first_run_profile() {
        use crate::config::settings;
        use crate::ui::views::settings::state::SettingsPageState;
        use std::{env, process::Command};

        const PHASE: &str = "BMCBL_TEST_ONBOARDING_STATS_PHASE";
        if let Ok(phase) = env::var(PHASE) {
            let fixture =
                std::path::PathBuf::from(env::var_os("BMCBL_TEST_ONBOARDING_STATS_DIR").unwrap());
            assert_eq!(
                crate::config::storage::file_path(),
                fixture.join("BMCBL/config/settings.toml")
            );
            let config = settings::initialize_cache().unwrap();
            let displayed = SettingsPageState::from_config(&config).stats_upload;
            match phase.as_str() {
                "new" => {
                    assert!(displayed);
                    assert!(!config.launcher.stats_upload && !config.allows_startup_stats());
                    crate::config::agreement::accept_current_agreement().unwrap();
                }
                "decline" => {
                    assert!(displayed && !config.allows_startup_stats());
                    settings::persist_stats_upload(false).unwrap();
                }
                "finish-off" | "finish-on" => {
                    assert_eq!(displayed, phase == "finish-on");
                    assert!(!config.allows_startup_stats());
                    super::complete(Some(displayed)).unwrap();
                }
                "restarted-off" | "restarted-on" => {
                    assert_eq!(displayed, phase == "restarted-on");
                    assert_eq!(config.allows_startup_stats(), displayed);
                    assert!(config.app_state.onboarding_stats.is_none());
                }
                _ => panic!("unknown phase"),
            }
            return;
        }

        for phases in [
            &["new", "decline", "finish-off", "restarted-off"][..],
            &["new", "finish-on", "restarted-on"][..],
        ] {
            let profile = tempfile::tempdir().unwrap();
            for phase in phases {
                let output = Command::new(env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "config::onboarding::tests::telemetry_first_run_profile",
                    ])
                    .env("APPDATA", profile.path())
                    .env("LOCALAPPDATA", profile.path())
                    .env("USERPROFILE", profile.path())
                    .env("BMCBL_TEST_ONBOARDING_STATS_DIR", profile.path())
                    .env(PHASE, phase)
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && stdout.contains("1 passed"),
                    "{phase}: {stdout}"
                );
            }
        }
    }
}
