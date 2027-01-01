// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
//! Cache-only BLoader checks shared by startup, instance management and install.
use super::bloader::{self, Architecture};
use crate::core::version::{
    launch_versions::LaunchVersionEntry,
    settings::{LoaderMode, read_loader_mode_at},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

static STARTUP_SCHEDULED: AtomicBool = AtomicBool::new(false);

pub(crate) fn game_executable(instance: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        crate::core::minecraft::package_architecture::find_game_executable(instance)
    }
    #[cfg(target_os = "linux")]
    {
        super::task::resolve_game_executable(instance).ok()
    }
}

fn enabled_game(instance: &Path) -> Option<(Architecture, PathBuf)> {
    if read_loader_mode_at(instance).ok()? != LoaderMode::BLoader {
        return None;
    }
    let game = game_executable(instance)?;
    let arch = Architecture::of_game(&game).ok()?;
    #[cfg(target_os = "linux")]
    if arch != Architecture::X64 {
        return None;
    }
    Some((arch, game))
}

fn startup_games(versions: &[LaunchVersionEntry]) -> Vec<PathBuf> {
    let mut seen = Vec::with_capacity(2);
    let mut games = Vec::with_capacity(2);
    for entry in versions.iter().filter(|entry| entry.kind.as_ref() == "GDK") {
        if let Some((arch, game)) = enabled_game(Path::new(entry.path.as_ref()))
            && !seen.contains(&arch)
        {
            seen.push(arch);
            games.push(game);
        }
    }
    games
}

/// Consume the initial local-version snapshot only once. The directory reads
/// and actual PE probes run on the background I/O pool, never the UI thread.
pub(crate) fn schedule_startup(versions: Arc<[LaunchVersionEntry]>) {
    if versions.is_empty() {
        return;
    }
    if STARTUP_SCHEDULED.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Err(error) = crate::tasks::runtime::spawn_io(async move {
        match crate::tasks::runtime::blocking::run_io(move || startup_games(&versions)).await {
            Ok(games) => {
                for game in games {
                    bloader::schedule_check(game, false);
                }
            }
            Err(error) => {
                STARTUP_SCHEDULED.store(false, Ordering::Release);
                tracing::warn!(%error, "BLoader startup check could not inspect installed games");
            }
        }
    }) {
        STARTUP_SCHEDULED.store(false, Ordering::Release);
        tracing::warn!(%error, "BLoader startup check could not be scheduled");
    }
}

/// The launcher settings button explicitly checks every enabled architecture
/// using the same catalog/probe as startup; it bypasses the automatic-check
/// interval but not the user's consent to replace a valid current runtime.
pub(crate) fn schedule_manual(versions: Arc<[LaunchVersionEntry]>) {
    if let Err(error) = crate::tasks::runtime::spawn_io(async move {
        match crate::tasks::runtime::blocking::run_io(move || startup_games(&versions)).await {
            Ok(games) if games.is_empty() => bloader::schedule_no_eligible_check(),
            Ok(games) => {
                for game in games {
                    bloader::schedule_check(game, true);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "BLoader manual check could not inspect installed games");
                bloader::schedule_failed_check(t!("BLoaderRuntime.notReady").to_string());
            }
        }
    }) {
        tracing::warn!(%error, "BLoader manual check could not be scheduled");
        bloader::schedule_failed_check(t!("BLoaderRuntime.notReady").to_string());
    }
}

fn instance_game(instance: &Path) -> Result<Option<PathBuf>, String> {
    let mode =
        read_loader_mode_at(instance).map_err(|_| t!("BLoaderRuntime.notReady").to_string())?;
    if mode != LoaderMode::BLoader {
        return Ok(None);
    }
    // Do not prefilter the executable's ISA here: the shared task must
    // report unsupported or corrupted PE headers instead of silently skipping.
    game_executable(instance)
        .map(Some)
        .ok_or_else(|| t!("BLoaderRuntime.gameMissing").to_string())
}

/// Explicit instance action or newly saved enabled setting; saved settings
/// are rechecked on the worker to avoid scheduling a disabled draft.
pub(crate) fn schedule_instance(instance: PathBuf, force: bool) {
    if let Err(error) = crate::tasks::runtime::spawn_io(async move {
        match crate::tasks::runtime::blocking::run_io(move || instance_game(&instance)).await {
            Ok(Ok(Some(game))) => bloader::schedule_check(game, force),
            Ok(Ok(None)) => tracing::debug!("BLoader is not enabled for this instance"),
            Ok(Err(error)) => bloader::schedule_failed_check(error),
            Err(error) => {
                tracing::warn!(%error, "BLoader instance check failed");
                bloader::schedule_failed_check(t!("BLoaderRuntime.notReady").to_string());
            }
        }
    }) {
        tracing::warn!(%error, "BLoader instance check could not be scheduled");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::minecraft::package_architecture::PackageArchitecture;
    use crate::utils::windows_pe;
    use std::fs;

    fn fixture(
        root: &Path,
        name: &str,
        kind: &'static str,
        machine: u16,
        mode: LoaderMode,
    ) -> LaunchVersionEntry {
        let path = root.join(name);
        let mut bytes = vec![0u8; 1024];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 96;
        bytes[96..100].copy_from_slice(b"PE\0\0");
        bytes[100..102].copy_from_slice(&machine.to_le_bytes());
        bytes[102] = 1;
        bytes[116] = 240;
        bytes[118..120].copy_from_slice(&2u16.to_le_bytes());
        bytes[120..122].copy_from_slice(&0x20bu16.to_le_bytes());
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("Minecraft.Windows.exe"), bytes).unwrap();
        fs::write(
            path.join("config.json"),
            serde_json::to_vec(&serde_json::json!({"loader_mode": mode})).unwrap(),
        )
        .unwrap();
        LaunchVersionEntry {
            architecture: PackageArchitecture::Unknown, // catalog guesses must not select the DLL
            folder: Arc::from(name),
            name: Arc::from(name),
            version: Arc::from("26.70"),
            manifest_version: Arc::from("1.26.70.3"),
            path: Arc::from(path.to_string_lossy().into_owned()),
            kind: Arc::from(kind),
            custom_icon_path: None,
            mod_loaders: Arc::from([]),
            game_info: Arc::default(),
        }
    }

    #[test]
    fn startup_filters_loader_mode_and_uses_actual_game_architecture_once() {
        let root = tempfile::tempdir().unwrap();
        let x64 = fixture(
            root.path(),
            "x64",
            "GDK",
            windows_pe::X64,
            LoaderMode::BLoader,
        );
        let arm64 = fixture(
            root.path(),
            "arm64",
            "GDK",
            windows_pe::ARM64,
            LoaderMode::BLoader,
        );
        let duplicate = fixture(
            root.path(),
            "duplicate",
            "GDK",
            windows_pe::X64,
            LoaderMode::BLoader,
        );
        let vanilla = fixture(
            root.path(),
            "vanilla",
            "GDK",
            windows_pe::X64,
            LoaderMode::Vanilla,
        );
        let direct = fixture(
            root.path(),
            "direct",
            "GDK",
            windows_pe::X64,
            LoaderMode::PreLoader,
        );
        let uwp = fixture(
            root.path(),
            "uwp",
            "UWP",
            windows_pe::X64,
            LoaderMode::BLoader,
        );
        let wrong = fixture(root.path(), "wrong", "GDK", 0xa641, LoaderMode::BLoader);
        let malformed = fixture(
            root.path(),
            "malformed",
            "GDK",
            windows_pe::X64,
            LoaderMode::BLoader,
        );
        fs::write(Path::new(malformed.path.as_ref()).join("config.json"), "{").unwrap();

        let game = game_executable(Path::new(x64.path.as_ref())).unwrap();
        #[cfg(windows)]
        let expected = vec![
            game,
            game_executable(Path::new(arm64.path.as_ref())).unwrap(),
        ];
        #[cfg(target_os = "linux")]
        let expected = vec![game];
        assert_eq!(
            startup_games(&[
                vanilla,
                direct,
                uwp,
                wrong,
                malformed,
                x64.clone(),
                duplicate,
                arm64
            ]),
            expected
        );
        // Startup may never migrate/create config files merely to inspect the loader selection.
        assert!(
            !Path::new(x64.path.as_ref())
                .join("config/BMCBL/config.json")
                .exists()
        );
    }

    #[test]
    fn saved_nested_loader_setting_overrides_legacy_root_without_writes() {
        let root = tempfile::tempdir().unwrap();
        let version = fixture(
            root.path(),
            "instance",
            "GDK",
            windows_pe::X64,
            LoaderMode::BLoader,
        );
        let path = Path::new(version.path.as_ref());
        fs::create_dir_all(path.join("config/BMCBL")).unwrap();
        let current = path.join("config/BMCBL/config.json");
        let content = serde_json::to_vec(
            &serde_json::json!({"config": {"loader_mode": LoaderMode::Vanilla}}),
        )
        .unwrap();
        fs::write(&current, &content).unwrap();
        assert!(enabled_game(path).is_none());
        assert_eq!(fs::read(&current).unwrap(), content);
        let root_before = fs::read(path.join("config.json")).unwrap();
        fs::write(
            &current,
            serde_json::to_vec(&serde_json::json!({"loader_mode": LoaderMode::BLoader})).unwrap(),
        )
        .unwrap();
        assert!(enabled_game(path).is_some());
        assert_eq!(fs::read(path.join("config.json")).unwrap(), root_before);
    }
}
