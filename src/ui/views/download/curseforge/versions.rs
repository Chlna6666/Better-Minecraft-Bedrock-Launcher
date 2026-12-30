use super::DownloadPageState;
use crate::core::curseforge::CurseForgeClient;
use gpui::*;

/// Metadata is independent from project pagination and category availability.
/// Do not clear working results or turn a catalog miss into an empty list.
pub(crate) fn ensure_versions_loaded(cx: &mut App, retry: bool) {
    let state = cx.global::<DownloadPageState>();
    if state.curseforge_versions_loading
        || (!retry
            && (!state.curseforge_versions.is_empty() || state.curseforge_versions_error.is_some()))
    {
        return;
    }
    let client = match CurseForgeClient::new() {
        Ok(client) => client,
        Err(error) => {
            cx.update_global(|state: &mut DownloadPageState, _| {
                state.curseforge_versions_error = Some(error.into());
                state.curseforge_versions_revision =
                    state.curseforge_versions_revision.wrapping_add(1);
            });
            return;
        }
    };
    let cached = client.cached_game_versions();
    let (epoch, request) = cx.update_global(|state: &mut DownloadPageState, _| {
        if let Some(versions) = cached {
            state.curseforge_versions = versions.into_iter().map(SharedString::from).collect();
            state.curseforge_versions_revision = state.curseforge_versions_revision.wrapping_add(1);
        }
        state.curseforge_versions_loading = true;
        state.curseforge_versions_error = None;
        state.curseforge_versions_request_id = state.curseforge_versions_request_id.wrapping_add(1);
        (
            state.curseforge_view_epoch,
            state.curseforge_versions_request_id,
        )
    });
    let task = gpui_tokio::Tokio::spawn_result(cx, async move {
        client
            .fetch_game_versions()
            .await
            .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        let response = task.await;
        let _ = cx.update_global(|state: &mut DownloadPageState, _| {
            if state.curseforge_view_epoch != epoch
                || state.curseforge_versions_request_id != request
            {
                return;
            }
            state.curseforge_versions_loading = false;
            match response {
                Ok(versions) => {
                    state.curseforge_versions =
                        versions.into_iter().map(SharedString::from).collect();
                    state.curseforge_versions_error = None;
                }
                Err(error) => {
                    tracing::debug!("CurseForge version catalog unavailable: {error}");
                    state.curseforge_versions_error = Some(error.to_string().into());
                }
            }
            state.curseforge_versions_revision = state.curseforge_versions_revision.wrapping_add(1);
        });
    })
    .detach();
}
