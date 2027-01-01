use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{App, AppContext as _, BorrowAppContext as _, SharedString};
use tracing::warn;

use crate::core::levilamina::support;
use crate::core::levilamina::{
    LeviLaminaModEntry, client_variant_for_loader, inspect_installation, mod_release_supports_loader,
};
use crate::core::minecraft::game_package::{CachePolicy, GamePackageSource, Package};
use crate::core::minecraft::import::compatibility::Version;
use crate::core::minecraft::install::{self, GameInstallRequest, LeviLaminaModInstall};
use crate::core::minecraft::remote_versions::{self, RemoteMinecraftVersion};
use crate::tasks::task_manager;
use crate::ui::state::local_versions::LocalVersionsState;

use super::state::{DownloadOperation, DownloadPageState, LeviLaminaModInstallTarget, ModDetailState, ModReadmeState};

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

struct InstallCandidate {
    folder: String,
    path: PathBuf,
    game_version: String,
}

pub(super) fn open_modal(mod_entry: LeviLaminaModEntry, prepare: bool, cx: &mut App) {
    let request_id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    cx.update_global(|state: &mut DownloadPageState, cx| {
        state.levilauncher_install_targets_request_id = request_id;
        state.levilauncher_install_busy = false;
        state.levilauncher_selected_mod = Some(mod_entry.clone());
        state.levilauncher_selected_version = SharedString::from("");
        state.levilauncher_modal_open = true;
        state.levilauncher_detail_state = ModDetailState::Loading;
        reset_readme(state, cx);
        state.levilauncher_detail_scroll = gpui::ScrollHandle::new();
        state.levilauncher_install_scroll = gpui::ScrollHandle::new();
        state.levilauncher_install_from_project = false;
        state.levilauncher_target_discovery_generation = 0;
        state.levilauncher_targets_started = prepare;
        state.levilauncher_install_target_path = None;
        state.levilauncher_install_target_version = SharedString::from("");
        state.levilauncher_install_targets.clear();
        state.levilauncher_install_targets_loading = false;
        state.levilauncher_install_error = None;
    });

    cx.spawn(async move |cx| {
        let task = gpui_tokio::Tokio::spawn_result(cx, async move {
            crate::core::levilamina::mod_detail(mod_entry).await.map_err(anyhow::Error::msg)
        });
        let result = task.await;
        let ready = cx.update_global(|state: &mut DownloadPageState, _| {
            if !state.levilauncher_modal_open || state.levilauncher_install_targets_request_id != request_id {
                return false;
            }
            match result {
                Ok(detail) => {
                    state.levilauncher_selected_mod = Some(detail);
                    state.levilauncher_detail_state = ModDetailState::Ready;
                    true
                }
                Err(error) => {
                    state.levilauncher_detail_state = ModDetailState::Error;
                    state.levilauncher_install_error = Some(SharedString::from(error.to_string()));
                    false
                }
            }
        })?;
        if ready {
            cx.update(|cx| {
                let state = cx.global::<DownloadPageState>();
                if state.levilauncher_install_targets_request_id != request_id {
                    return;
                }
                if prepare {
                    prepare_targets(cx);
                } else if let Some(entry) = &state.levilauncher_selected_mod {
                    let locale = cx.global::<crate::ui::state::i18n::I18n>().locale();
                    if let Some(readme) = entry.readmes.iter()
                        .find(|readme| crate::i18n::Locale::from_code(&readme.lang) == Some(locale))
                        .or_else(|| entry.readmes.first())
                    {
                        load_readme(cx, request_id, SharedString::from(readme.file.clone()));
                    }
                }
            })?;
        }
        Ok::<(), anyhow::Error>(())
    }).detach_logged(cx);
}

/// Discover local targets only for an explicit installation action. The
/// project detail is already available; changing releases does not reread disk.
pub(super) fn prepare_targets(cx: &mut App) {
    let request = cx.update_global(|state: &mut DownloadPageState, _| {
        if !state.levilauncher_modal_open
            || state.levilauncher_detail_state != ModDetailState::Ready
            || state.levilauncher_install_targets_loading
            || state.levilauncher_install_busy
        {
            return None;
        }
        let detail = state.levilauncher_selected_mod.clone()?;
        let generation = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        state.levilauncher_target_discovery_generation = generation;
        state.levilauncher_install_from_project = !state.levilauncher_targets_started;
        state.levilauncher_install_scroll = gpui::ScrollHandle::new();
        state.levilauncher_targets_started = true;
        state.levilauncher_install_targets_loading = true;
        state.levilauncher_install_targets.clear();
        state.levilauncher_install_target_path = None;
        state.levilauncher_install_target_version = SharedString::from("");
        state.levilauncher_selected_version = SharedString::from("");
        state.levilauncher_install_error = None;
        Some((state.levilauncher_install_targets_request_id, generation, detail))
    });
    let Some((request_id, generation, detail)) = request else {
        return;
    };
    let candidates = cx.read_global(|versions: &LocalVersionsState, _| {
        versions.versions.iter().map(|version| InstallCandidate {
            folder: version.folder.to_string(),
            path: PathBuf::from(version.path.as_ref()),
            game_version: version.version.to_string(),
        }).collect::<Vec<_>>()
    });
    cx.spawn(async move |cx| {
        let task = gpui_tokio::Tokio::spawn_result(cx, async move {
            discover_targets(candidates, &detail).await.map_err(anyhow::Error::msg)
        });
        let result = task.await;
        cx.update_global(|state: &mut DownloadPageState, _| {
            if !state.levilauncher_modal_open
                || !state.levilauncher_targets_started
                || state.levilauncher_install_targets_request_id != request_id
                || state.levilauncher_target_discovery_generation != generation
            {
                return;
            }
            state.levilauncher_install_targets_loading = false;
            match result {
                Ok(targets) => {
                    state.levilauncher_install_targets = targets;
                    if let [target] = state.levilauncher_install_targets.as_slice() {
                        state.levilauncher_install_target_path = Some(target.path.clone());
                        state.levilauncher_install_target_version = target.game_version.clone();
                        state.levilauncher_selected_version = state.levilauncher_selected_mod.as_ref()
                            .and_then(|entry| compatible_releases(entry, target.loader_version.as_ref()).into_iter().next())
                            .map_or_else(|| SharedString::from(""), SharedString::from);
                    }
                }
                Err(error) => state.levilauncher_install_error = Some(SharedString::from(error.to_string())),
            }
        })?;
        Ok::<(), anyhow::Error>(())
    }).detach_logged(cx);
}

pub(super) fn download_and_install(cx: &mut App, request_id: u64) {
    let entry = cx.update_global(|state: &mut DownloadPageState, _| {
        if state.levilauncher_install_targets_request_id != request_id
            || state.levilauncher_detail_state != ModDetailState::Ready
            || !state.levilauncher_targets_started
            || state.levilauncher_install_targets_loading
            || state.levilauncher_install_busy
            || !state.levilauncher_install_targets.is_empty()
        {
            return None;
        }
        let entry = state.levilauncher_selected_mod.clone()?;
        state.levilauncher_install_busy = true;
        state.levilauncher_install_error = None;
        Some(entry)
    });
    let Some(entry) = entry else { return };
    cx.spawn(async move |cx| {
        let plan = gpui_tokio::Tokio::spawn_result(cx, async move {
            let (database, catalog) = tokio::try_join!(
                async { support::database().await.map_err(anyhow::Error::msg) },
                remote_versions::load(true),
            )?;
            if let Some(plan) = select_download(&entry, &database, &catalog) {
                return Ok(plan);
            }
            support::clear_cache();
            let database = support::database().await.map_err(anyhow::Error::msg)?;
            select_download(&entry, &database, &catalog)
                .ok_or_else(|| anyhow::Error::msg(t!("LeviLaminaMods.no_compatible_download").to_string()))
        }).await;
        cx.update(|cx| {
            let state = cx.global::<DownloadPageState>();
            if state.levilauncher_install_targets_request_id != request_id {
                return;
            }
            let result = plan.map_err(|error| error.to_string())
                .and_then(|plan| start_download(cx, plan));
            match result {
                Ok(()) => dismiss_modal(cx),
                Err(error) => cx.update_global(|state: &mut DownloadPageState, _| {
                    state.levilauncher_install_busy = false;
                    state.levilauncher_install_error = Some(SharedString::from(error));
                }),
            }
        })?;
        Ok::<(), anyhow::Error>(())
    }).detach_logged(cx);
}

fn select_download(
    entry: &LeviLaminaModEntry,
    database: &support::Database,
    catalog: &[RemoteMinecraftVersion],
) -> Option<GameInstallRequest> {
    // The catalog is newest first. Automatic setup only selects stable packages.
    catalog.iter().filter(|game| {
        game.is_gdk && game.version_type == 0 && game.meta_present
            && !matches!(game.archival_status, Some(0 | 1))
    }).find_map(|game| {
        let source = GamePackageSource::catalog(&game.package_id, true).ok()?;
        let game_version = source.gdk_version()
            .and_then(|version| Version::installed(&version, ""))
            .map_or_else(|| game.version.clone(), |version| version.to_string());
        if !entry.game_versions.is_empty()
            && !entry.game_versions.iter().any(|version| game_version_matches(&game_version, version))
        {
            return None;
        }
        for loader_version in database.loader_versions(&game_version) {
            if let Some((release, variant)) = compatible_releases(entry, &loader_version).into_iter()
                .find_map(|release| {
                    let variant = client_variant_for_loader(entry, &release, &loader_version)?;
                    Some((release, variant))
                })
            {
                let file_name = super::game::sanitize_game_file_name(&game.version, &game_version, true);
                let install_folder = format!("{} LeviLamina", file_name.strip_suffix(".msixvc").unwrap_or(&file_name));
                return Some(GameInstallRequest {
                    loader_mode: Default::default(),
                    package_key: game.package_id.clone(),
                    version_label: game_version,
                    install_folder,
                    install_parent: None,
                    data_location: Default::default(),
                    package: Package { source, file_name: file_name.to_string(), md5: game.md5.clone() },
                    cache_policy: CachePolicy::Reuse,
                    icon_png: None,
                    keep_downloaded_package: true,
                    levilamina_version: Some(loader_version),
                    levilamina_mod: Some(LeviLaminaModInstall {
                        package_id: format!("{}#{}", entry.package_id, variant.label),
                        version: release,
                    }),
                    content_import: None,
                });
            }
        }
        None
    })
}

fn game_version_matches(game: &str, advertised: &str) -> bool {
    let game = game.strip_prefix("1.").unwrap_or(game);
    let advertised = advertised.strip_prefix("1.").unwrap_or(advertised);
    game == advertised || game.strip_prefix(advertised).is_some_and(|suffix| suffix.starts_with('.'))
}

fn start_download(cx: &mut App, request: GameInstallRequest) -> Result<(), String> {
    let package_id = SharedString::from(request.package_key.clone());
    let file_name = SharedString::from(request.package.file_name.clone());
    if cx.global::<DownloadPageState>().operations_by_package.get(&package_id)
        .and_then(|operation| task_manager::snapshot_arc(&operation.task_id))
        .is_some_and(|snapshot| !snapshot.is_terminal())
    {
        return Err(t!("LeviLaminaMods.download_in_progress").to_string());
    }
    let task_id = install::start(request, None)?;
    let snapshot = task_manager::snapshot_arc(&task_id);
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.operations_by_package.insert(package_id.clone(), DownloadOperation {
            package_id,
            file_name,
            task_id: SharedString::from(task_id.to_string()),
        });
        if let Some(snapshot) = snapshot {
            state.task_snapshots.insert(snapshot.id.clone(), snapshot);
        }
    });
    Ok(())
}

pub(super) fn cancel_install_or_close(cx: &mut App) {
    let state = cx.global::<DownloadPageState>();
    if state.levilauncher_install_busy {
        return;
    }
    if state.levilauncher_targets_started && state.levilauncher_install_from_project {
        cx.update_global(|state: &mut DownloadPageState, _| reset_install_configuration(state));
    } else {
        dismiss_modal(cx);
    }
}

fn reset_install_configuration(state: &mut DownloadPageState) {
    state.levilauncher_targets_started = false;
    state.levilauncher_install_from_project = false;
    state.levilauncher_target_discovery_generation = 0;
    state.levilauncher_install_scroll = gpui::ScrollHandle::new();
    state.levilauncher_selected_version = SharedString::from("");
    state.levilauncher_install_targets.clear();
    state.levilauncher_install_targets_loading = false;
    state.levilauncher_install_target_path = None;
    state.levilauncher_install_target_version = SharedString::from("");
    state.levilauncher_install_busy = false;
    state.levilauncher_install_error = None;
}

pub(super) fn dismiss_modal(cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, cx| {
        state.levilauncher_modal_open = false;
        state.levilauncher_detail_state = ModDetailState::Idle;
        reset_readme(state, cx);
        reset_install_configuration(state);
        state.levilauncher_selected_mod = None;
        state.levilauncher_install_targets_request_id = 0;
    });
}

fn reset_readme(state: &mut DownloadPageState, cx: &mut App) {
    state.levilauncher_readme_task = None;
    if let ModReadmeState::Ready { document, .. } = &state.levilauncher_readme {
        document.release_remote_images(cx);
    }
    state.levilauncher_readme_file = None;
    state.levilauncher_readme_request = 0;
    state.levilauncher_readme = ModReadmeState::Idle;
}

/// Load the selected descriptor, retaining one parsed document
/// for the lifetime of the dialog, never adding README bodies to the catalog.
pub(super) fn load_readme(cx: &mut App, modal_request: u64, file: SharedString) {
    let request = cx.update_global(|state: &mut DownloadPageState, cx| {
        if !state.levilauncher_modal_open
            || state.levilauncher_install_targets_request_id != modal_request
            || state.levilauncher_detail_state != ModDetailState::Ready
            || state.levilauncher_targets_started
        {
            return None;
        }
        let entry = state.levilauncher_selected_mod.as_ref()?;
        if !entry.readmes.iter().any(|descriptor| descriptor.file.as_str() == file.as_ref()) {
            return None;
        }
        if state.levilauncher_readme_file.as_ref() == Some(&file)
            && matches!(&state.levilauncher_readme, ModReadmeState::Loading | ModReadmeState::Ready { .. })
        {
            return None;
        }
        let package = entry.package_id.clone();
        let request = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        reset_readme(state, cx);
        state.levilauncher_readme_file = Some(file.clone());
        state.levilauncher_readme_request = request;
        state.levilauncher_readme = ModReadmeState::Loading;
        Some((package, request))
    });
    let Some((package, request)) = request else { return };
    let task = cx.spawn(async move |cx| {
        let task = gpui_tokio::Tokio::spawn_result(cx, async move {
            let text = crate::core::levilamina::mod_readme(&package, file.as_ref())
                .await.map_err(anyhow::Error::msg)?;
            // This view is not a browser. Reject oversized documents instead of
            // allowing arbitrary remote content to inflate UI construction.
            if text.len() > 512 * 1024 {
                anyhow::bail!("README exceeds the 512 KiB display limit");
            }
            let mut document = crate::ui::components::markdown::parse_repository_readme(&text);
            document.prepare_remote_images(request, &package, file.as_ref());
            let items = document.linearize();
            if items.len() > 2048 {
                anyhow::bail!("README exceeds the 2048 item display limit");
            }
            Ok::<_, anyhow::Error>((std::sync::Arc::new(document), std::sync::Arc::new(items)))
        });
        let result = task.await;
        cx.update_global(|state: &mut DownloadPageState, _| {
            if !state.levilauncher_modal_open
                || state.levilauncher_install_targets_request_id != modal_request
                || state.levilauncher_readme_request != request
            {
                return;
            }
            state.levilauncher_readme = match result {
                Ok((document, items)) => ModReadmeState::Ready {
                    list_state: gpui::ListState::new(items.len() + 1, gpui::ListAlignment::Top, gpui::px(120.)),
                    document,
                    items,
                },
                Err(error) => ModReadmeState::Error(SharedString::from(error.to_string())),
            };
        })?;
        Ok::<(), anyhow::Error>(())
    });
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.levilauncher_readme_task = Some(task);
    });
}

pub(super) fn compatible_releases(
    mod_entry: &LeviLaminaModEntry,
    loader_version: &str,
) -> Vec<String> {
    mod_entry
        .client_versions
        .iter()
        .filter(|release| {
            mod_entry.release_formats.get(*release).is_some_and(|format| matches!(*format, 3 | 4))
                && mod_release_supports_loader(mod_entry, release, loader_version)
        })
        .cloned()
        .collect()
}

async fn discover_targets(
    candidates: Vec<InstallCandidate>,
    mod_entry: &LeviLaminaModEntry,
) -> Result<Vec<LeviLaminaModInstallTarget>, String> {
    let support = support::database().await?;
    let mut targets = Vec::new();
    let mut failures = Vec::new();
    for candidate in candidates {
        let installation = match inspect_installation(candidate.path.clone()).await {
            Ok(installation) => installation,
            Err(error) => {
                warn!(folder = %candidate.folder, %error, "检查 LeviLamina 安装状态失败");
                failures.push(format!("{}: {error}", candidate.folder));
                continue;
            }
        };
        let Some(loader_version) = installation.loader_version else {
            continue;
        };
        if !support.supports_loader(&candidate.game_version, &loader_version)
            || compatible_releases(mod_entry, &loader_version).is_empty()
        {
            continue;
        }
        let registrations = match crate::core::levilamina::registrations(candidate.path.clone()).await {
            Ok(records) => Some(records.into_iter().filter(|record| {
                record.package_id.eq_ignore_ascii_case(&mod_entry.package_id)
            }).collect()),
            Err(error) => {
                warn!(folder = %candidate.folder, %error, "读取 Mod 登记状态失败");
                None
            }
        };
        targets.push(LeviLaminaModInstallTarget {
            registrations,
            path: SharedString::from(candidate.path.to_string_lossy().into_owned()),
            game_version: SharedString::from(candidate.game_version.clone()),
            loader_version: SharedString::from(loader_version.clone()),
            label: SharedString::from(format!(
                "{} ({}) · LeviLamina {}",
                candidate.folder, candidate.game_version, loader_version
            )),
        });
    }
    if targets.is_empty() && !failures.is_empty() {
        return Err(t!(
            "Download.instance_check_failed",
            failures = failures.join(", ")
        )
        .to_string());
    }
    Ok(targets)
}


#[cfg(test)]
mod project_cancel_tests {
    use super::*;

    #[test]
    fn undo_install_options_preserves_open_project_and_readme() {
        let mut state = DownloadPageState::default();
        state.levilauncher_modal_open = true;
        state.levilauncher_detail_state = ModDetailState::Ready;
        state.levilauncher_install_targets_request_id = 12;
        state.levilauncher_selected_mod = Some(LeviLaminaModEntry {
            package_id: "example/foo".into(), ..Default::default()
        });
        state.levilauncher_readme_file = Some("README.zh.md".into());
        state.levilauncher_readme = ModReadmeState::Loading;
        state.levilauncher_readme_request = 13;
        state.levilauncher_targets_started = true;
        state.levilauncher_install_from_project = true;
        state.levilauncher_install_targets_loading = true;
        state.levilauncher_target_discovery_generation = 33;

        reset_install_configuration(&mut state);

        assert!(state.levilauncher_modal_open);
        assert_eq!(state.levilauncher_install_targets_request_id, 12);
        assert_eq!(state.levilauncher_readme_request, 13);
        assert_eq!(state.levilauncher_readme_file.as_deref(), Some("README.zh.md"));
        assert_eq!(state.levilauncher_selected_mod.as_ref().map(|entry| entry.package_id.as_str()), Some("example/foo"));
        assert!(!state.levilauncher_targets_started);
        assert!(!state.levilauncher_install_targets_loading);
        assert_eq!(state.levilauncher_target_discovery_generation, 0);
    }
}
