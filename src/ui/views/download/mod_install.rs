use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{App, AppContext as _, BorrowAppContext as _, SharedString};
use tracing::warn;

use crate::core::levilamina::support;
use crate::core::levilamina::{
    LeviLaminaModEntry, inspect_installation, mod_release_supports_loader,
};
use crate::ui::state::local_versions::LocalVersionsState;

use super::state::{DownloadPageState, LeviLaminaModInstallTarget, ModDetailState, ModReadmeState};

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
        if ready && prepare {
            cx.update(|cx| {
                if cx.global::<DownloadPageState>().levilauncher_install_targets_request_id == request_id {
                    prepare_targets(cx);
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
        state.levilauncher_targets_started = true;
        state.levilauncher_install_targets_loading = true;
        state.levilauncher_install_targets.clear();
        state.levilauncher_install_target_path = None;
        state.levilauncher_install_target_version = SharedString::from("");
        state.levilauncher_selected_version = SharedString::from("");
        state.levilauncher_install_error = None;
        Some((state.levilauncher_install_targets_request_id, detail))
    });
    let Some((request_id, detail)) = request else {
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
            if !state.levilauncher_modal_open || state.levilauncher_install_targets_request_id != request_id {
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

pub(super) fn dismiss_modal(cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, cx| {
        state.levilauncher_modal_open = false;
        state.levilauncher_detail_state = ModDetailState::Idle;
        reset_readme(state, cx);
        state.levilauncher_targets_started = false;
        state.levilauncher_selected_mod = None;
        state.levilauncher_selected_version = SharedString::from("");
        state.levilauncher_install_targets_request_id = 0;
        state.levilauncher_install_targets.clear();
        state.levilauncher_install_targets_loading = false;
        state.levilauncher_install_target_path = None;
        state.levilauncher_install_target_version = SharedString::from("");
        state.levilauncher_install_busy = false;
        state.levilauncher_install_error = None;
    });
}

fn reset_readme(state: &mut DownloadPageState, cx: &mut App) {
    if let ModReadmeState::Ready { document, .. } = &state.levilauncher_readme {
        document.release_remote_images(cx);
    }
    state.levilauncher_readme_file = None;
    state.levilauncher_readme_request = 0;
    state.levilauncher_readme = ModReadmeState::Idle;
}

pub(super) fn close_readme(cx: &mut App, modal_request: u64) {
    cx.update_global(|state: &mut DownloadPageState, cx| {
        if state.levilauncher_install_targets_request_id == modal_request {
            reset_readme(state, cx);
        }
    });
}

/// Load only the explicitly selected descriptor, retaining one parsed document
/// for the lifetime of the dialog, never adding README bodies to the catalog.
pub(super) fn load_readme(cx: &mut App, modal_request: u64, file: SharedString) {
    let request = cx.update_global(|state: &mut DownloadPageState, cx| {
        if !state.levilauncher_modal_open
            || state.levilauncher_install_targets_request_id != modal_request
            || state.levilauncher_detail_state != ModDetailState::Ready
        {
            return None;
        }
        let entry = state.levilauncher_selected_mod.as_ref()?;
        if !entry.readmes.iter().any(|descriptor| descriptor.file.as_str() == file.as_ref()) {
            return None;
        }
        if matches!(&state.levilauncher_readme, ModReadmeState::Loading)
            || (state.levilauncher_readme_file.as_ref() == Some(&file)
                && matches!(&state.levilauncher_readme, ModReadmeState::Ready { .. }))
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
    cx.spawn(async move |cx| {
        let task = gpui_tokio::Tokio::spawn_result(cx, async move {
            let text = crate::core::levilamina::mod_readme(&package, file.as_ref())
                .await.map_err(anyhow::Error::msg)?;
            // This view is not a browser. Reject oversized documents instead of
            // allowing arbitrary remote content to inflate UI construction.
            if text.len() > 512 * 1024 {
                anyhow::bail!("README exceeds the 512 KiB display limit");
            }
            let mut document = crate::ui::components::markdown::parse_document(&text);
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
                    list_state: gpui::ListState::new(items.len(), gpui::ListAlignment::Top, gpui::px(120.)),
                    document,
                    items,
                },
                Err(error) => ModReadmeState::Error(SharedString::from(error.to_string())),
            };
        })?;
        Ok::<(), anyhow::Error>(())
    }).detach_logged(cx);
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
