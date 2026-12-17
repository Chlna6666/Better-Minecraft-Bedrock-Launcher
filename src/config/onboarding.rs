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

pub fn complete() -> io::Result<()> {
    super::settings::update(|config| {
        config.app_state.onboarding_completed_version = CURRENT_VERSION;
        config.app_state.legacy_onboarding_windows_completed_version = 0;
        config.app_state.legacy_onboarding_linux_completed_version = 0;
    })?;
    super::settings::flush_now();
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
}
