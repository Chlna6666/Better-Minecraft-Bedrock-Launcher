use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::settings::GameConfig;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct NamedGameDirectory {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DirectoryKind {
    Install,
    Data,
}

impl DirectoryKind {
    pub(crate) fn entries(self, config: &GameConfig) -> &[NamedGameDirectory] {
        match self {
            Self::Install => &config.install_directories,
            Self::Data => &config.data_directories,
        }
    }

    pub(crate) fn entries_mut(self, config: &mut GameConfig) -> &mut Vec<NamedGameDirectory> {
        match self {
            Self::Install => &mut config.install_directories,
            Self::Data => &mut config.data_directories,
        }
    }
}

pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || (cfg!(windows)
            && left
                .to_string_lossy()
                .eq_ignore_ascii_case(&right.to_string_lossy()))
}

pub(crate) fn suggested_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub(super) fn register_previous_default(config: &mut GameConfig) -> bool {
    let Some(path) = config
        .install_directory
        .as_ref()
        .filter(|path| path.is_absolute())
    else {
        return false;
    };
    if config
        .install_directories
        .iter()
        .any(|entry| same_path(&entry.path, path))
    {
        return false;
    }
    config.install_directories.push(NamedGameDirectory {
        name: suggested_name(path),
        path: path.clone(),
    });
    true
}

#[cfg(windows)]
pub(super) fn register_legacy_library(
    config: &mut GameConfig,
    library: PathBuf,
    name: &str,
) -> bool {
    if config.legacy_library_registered {
        return false;
    }
    if !config
        .install_directories
        .iter()
        .any(|entry| same_path(&entry.path, &library))
    {
        config.install_directories.push(NamedGameDirectory {
            name: name.to_owned(),
            path: library,
        });
    }
    config.legacy_library_registered = true;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_install_directory_is_registered_once_and_remains_default() {
        let folder = std::env::temp_dir().join("Bedrock Versions");
        let mut config = GameConfig {
            install_directory: Some(folder.clone()),
            ..GameConfig::default()
        };
        assert!(register_previous_default(&mut config));
        assert!(!register_previous_default(&mut config));
        assert_eq!(config.install_directory.as_deref(), Some(folder.as_path()));
        assert_eq!(config.install_directories[0].name, "Bedrock Versions");
        assert_eq!(config.install_directories[0].path, folder);
    }

    #[cfg(windows)]
    #[test]
    fn old_library_is_not_the_default_and_is_not_recreated_after_removal() {
        let mut config = GameConfig::default();
        let folder = std::env::temp_dir().join("Old versions");
        assert!(register_legacy_library(
            &mut config,
            folder.clone(),
            "Legacy library"
        ));
        assert!(config.install_directory.is_none());
        assert_eq!(config.install_directories.len(), 1);
        config.install_directories.clear();
        assert!(!register_legacy_library(
            &mut config,
            folder,
            "Legacy library"
        ));
        assert!(config.install_directories.is_empty());
    }
}
