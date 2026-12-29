use crate::core::curseforge::{CurseForgeMod, queries::CurseForgeModSummaryData};
use crate::ui::views::download::state::CurseForgeModEntry;
use crate::ui::views::download::state::DownloadPageState;
use gpui::*;
use std::time::{Duration, Instant};
use super::page_cache::Page;

pub(crate) fn invalidate_results(state: &mut DownloadPageState, _cx: &mut App) {
    state.curseforge_page_commit_task.take();
    state.curseforge_pending_page_index = None;
    state.curseforge_failed_page_index = None;
    state.page_turns[super::DownloadTab::ResourcePack.index()] = None;
    supersede_request(state);
    state.curseforge_results_loading = true;
    state.curseforge_results_error = None;
    state.curseforge_last_query_key = SharedString::from("");
    state.curseforge_mod_page_open = false;
    state.curseforge_mod_page_loading = false;
    state.curseforge_mod_page_error = None;
    state.curseforge_mod_page_mod_id = None;
    state.curseforge_mod_page_mod = None;
    state.set_mod_page_description(SharedString::from(""));
    // 不要在旧列表还可见时先跳顶；等新页真正提交时再一起置顶
    state.curseforge_pending_scroll_reset_to_top = true;
}

pub(crate) fn invalidate_results_now(state: &mut DownloadPageState, cx: &mut App) {
    state.curseforge_invalidate_task.take();
    state.curseforge_invalidate_seq = state.curseforge_invalidate_seq.wrapping_add(1);
    invalidate_results(state, cx);
}

/// Move the visible cursor now; retain the committed cursor, key and rows
/// for an immediate back action or rollback if the newest request fails.
pub(super) fn begin_page_transition(state: &mut DownloadPageState, target: usize) -> bool {
    let visible = super::current_page(state);
    if state.tab != super::DownloadTab::ResourcePack
        || state.curseforge_mod_page_open
        || visible.loading
        || target == visible.index
        || target >= visible.count()
    {
        return false;
    }
    state.curseforge_page_commit_task.take();
    supersede_request(state);
    super::catalog::commit_page_turn(state, super::DownloadTab::ResourcePack, visible.index, target);
    let fetch = target != state.curseforge_page_index;
    state.curseforge_pending_page_index = fetch.then_some(target);
    state.curseforge_failed_page_index = None;
    state.curseforge_results_loading = fetch;
    state.curseforge_results_error = None;
    state.curseforge_pending_scroll_reset_to_top = fetch;
    fetch
}

fn fail_request(state: &mut DownloadPageState, error: SharedString) {
    state.curseforge_results_abort_handle = None;
    state.curseforge_results_loading = false;
    state.curseforge_prefetch_backoff = Some(Instant::now() + Duration::from_secs(60));
    state.curseforge_results_error = Some(error);
    state.curseforge_failed_page_index = state.curseforge_pending_page_index.take();
    if state.curseforge_failed_page_index.is_some() {
        state.curseforge_pending_scroll_reset_to_top = false;
        state.page_turns[super::DownloadTab::ResourcePack.index()] = None;
    }
}

pub(crate) fn schedule_invalidation(state: &mut DownloadPageState, cx: &mut App) {
    // Reject the prior query as soon as the committed controls change,
    // not only after the coalescing delay.
    supersede_request(state);
    state.curseforge_invalidate_task.take();
    state.curseforge_invalidate_seq = state.curseforge_invalidate_seq.wrapping_add(1);
    let seq = state.curseforge_invalidate_seq;
    let task = cx.spawn(async move |cx| {
        Timer::after(Duration::from_millis(120)).await;
        let should_load = match cx.update_global(|state: &mut DownloadPageState, cx| {
            if state.curseforge_invalidate_seq != seq {
                return false;
            }
            state.curseforge_invalidate_task = None;
            invalidate_results(state, cx);
            true
        }) {
            Ok(should_load) => should_load,
            Err(error) => {
                tracing::trace!("curseforge invalidate task update skipped: {error}");
                false
            }
        };
        let _ = should_load;
    });

    state.curseforge_invalidate_task = Some(task);
}

pub(crate) fn apply_query_change(
    state: &mut DownloadPageState,
    cx: &mut App,
    update_state: impl FnOnce(&mut DownloadPageState) -> bool,
) {
    if !update_state(state) {
        return;
    }

    invalidate_results_now(state, cx);
}

pub(crate) fn ensure_results_loaded(cx: &mut App) {
    // Explicit page changes already have a request; an incidental ensure
    // must not reload the still-committed page over the user's destination.
    if cx.global::<DownloadPageState>().curseforge_pending_page_index.is_none() {
        load(None, None, cx);
    }
}

pub(crate) fn load_page_results(target_page_index: usize, cx: &mut App) {
    load(Some(target_page_index), None, cx);
}

pub(super) fn can_resize(state: &DownloadPageState) -> bool {
    state.tab == super::DownloadTab::ResourcePack
        && !state.curseforge_mod_page_open
        && !state.curseforge_results_loading
        && state.curseforge_results_error.is_none()
        && state.curseforge_pending_page_index.is_none()
        && state.curseforge_search_commit_task.is_none()
        && state.curseforge_invalidate_task.is_none()
        && !state.curseforge_mods.is_empty()
}

#[derive(Clone, Copy)]
struct Resize {
    size: u32,
    anchor: usize,
}

fn page_anchor(state: &DownloadPageState) -> usize {
    let start = state.curseforge_page_index.saturating_mul(state.curseforge_page_size as usize);
    let last = start.saturating_add(state.curseforge_page_size.saturating_sub(1) as usize);
    let last = state.curseforge_total_count.map_or(last, |total| {
        last.min(total.saturating_sub(1) as usize).max(start)
    });
    state.curseforge_page_anchor.unwrap_or(start).clamp(start, last)
}

fn accepts_response(state: &DownloadPageState, view_epoch: u64, request_epoch: u64) -> bool {
    state.curseforge_view_epoch == view_epoch && state.curseforge_results_epoch == request_epoch
}

// Aborting saves work; changing the epoch also rejects already queued replies.
fn supersede_request(state: &mut DownloadPageState) {
    state.cancel_curseforge_prefetch();
    if let Some(handle) = state.curseforge_results_abort_handle.take() {
        handle.abort();
    }
    state.curseforge_results_epoch = state.curseforge_results_epoch.wrapping_add(1);
}

pub(super) fn cancel_resize(epoch: u64, cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        if state.curseforge_results_epoch == epoch && !state.curseforge_results_loading {
            supersede_request(state);
            state.curseforge_results_error = None;
        }
    });
}

pub(super) fn resize_page(size: u32, cx: &mut App) -> Option<u64> {
    let state = cx.global::<DownloadPageState>();
    if !can_resize(state) || size == state.curseforge_page_size || size == 0 {
        return None;
    }
    let epoch = state.curseforge_results_epoch;
    // Retain the same absolute result through repeated 6 -> 9 -> 6 toggles.
    // A real page navigation or new filter replaces the anchor on commit.
    let anchor = page_anchor(state);
    let page = anchor / size as usize;
    load(Some(page), Some(Resize { size, anchor }), cx);
    let requested = cx.global::<DownloadPageState>().curseforge_results_epoch;
    (requested != epoch).then_some(requested)
}

fn project_id(query: &str) -> Option<i32> {
    let query = query.trim();
    let digits = query.strip_prefix('#').unwrap_or(query);
    (!digits.is_empty() && digits.bytes().all(|digit| digit.is_ascii_digit()))
        .then(|| digits.parse::<i32>().ok().filter(|id| *id > 0))
        .flatten()
}

fn project_not_found(error: &str) -> bool {
    // In fallback/cooldown mode only the final official response decides if
    // the project is missing; a mirror 404 followed by a network error is not.
    let final_error = error
        .rsplit_once("官方 API 也失败（")
        .map(|(_, error)| error.trim_end_matches('）'))
        .or_else(|| error.rsplit_once("官方 API 请求失败：").map(|(_, error)| error))
        .unwrap_or(error);
    final_error == "API Error: Status 404 Not Found"
}

fn result_entry(entry: CurseForgeMod) -> CurseForgeModEntry {
    let entry = CurseForgeModSummaryData::from(entry);
    CurseForgeModEntry {
        id: entry.id,
        name: entry.name.into(),
        summary: entry.summary.map(Into::into),
        author_names: entry.author_names.into_iter().map(Into::into).collect(),
        logo_url: entry.logo_url.map(Into::into),
        download_count: entry.download_count,
        date_modified: entry.date_modified.into(),
        class_id: entry.class_id,
        category_ids: entry.category_ids,
    }
}

fn publish_page(state: &mut DownloadPageState, page: Page<CurseForgeModEntry>, key: String,
    target_page_index: usize, page_index_override: Option<usize>, resize: Option<Resize>, page_size: u32,
    revalidation: bool) {
    // A page turn started at click time. Never replay it when
    // data arrives, nor stagger the rows a second time.
    if !revalidation && (page_index_override.is_none() || resize.is_some()) {
        state.page_turns[super::DownloadTab::ResourcePack.index()] = None;
    }
    let same_page = state.curseforge_visible_query.as_ref() == key;
    state.curseforge_last_query_key = SharedString::from(key);
    state.curseforge_visible_query = state.curseforge_last_query_key.clone();
    if !revalidation && page_index_override.is_some() {
        state.curseforge_pending_scroll_reset_to_top = true;
    }
    state.curseforge_page_index = target_page_index;
    state.curseforge_page_size = page_size;
    state.curseforge_page_anchor = resize.map(|request| request.anchor);
    // Request generation and committed presentation identity are independent.
    if super::page_cache::reconcile(&mut state.curseforge_mods, page.entries, |row| row.id)
        || state.curseforge_total_count != page.total || state.curseforge_has_more != page.more
    {
        state.curseforge_results_list_seq = state.curseforge_results_list_seq.wrapping_add(1);
    }
    state.curseforge_total_count = page.total;
    state.curseforge_has_more = page.more;
    state.curseforge_results_loading = false;
    state.curseforge_results_error = None;
    state.curseforge_pending_page_index = None;
    state.curseforge_failed_page_index = None;

    if std::mem::take(&mut state.curseforge_pending_scroll_reset_to_top) && !same_page {
        state.curseforge_results_scroll.set_offset(point(px(0.), px(0.)));
    }
}

#[derive(Clone)]
struct SearchSpec {
    class_id: Option<i32>,
    category_id: Option<i32>,
    game_version: String,
    search_filter: String,
    exact_id: Option<i32>,
    sort_field: i32,
    sort_order: String,
    page_size: u32,
}

impl SearchSpec {
    fn key(&self, page: usize) -> String {
        let search = self.exact_id.map_or_else(|| format!("text:{}", self.search_filter), |id| format!("id:{id}"));
        format!("root={:?};sub={:?};ver={:?};sort={};order={:?};q={:?};p={};ps={}",
            self.class_id, self.category_id, self.game_version, self.sort_field, self.sort_order, search, page, self.page_size)
    }
}

async fn fetch_page(spec: &SearchSpec, page_index: usize) -> Result<Page<CurseForgeModEntry>, String> {
    let client = crate::core::curseforge::CurseForgeClient::new()?;
    if let Some(id) = spec.exact_id {
        let project = match client.fetch_mod(id).await {
            Ok(project) => Some(project),
            Err(error) if project_not_found(&error) => None,
            Err(error) => return Err(error),
        };
        let entries = project.into_iter().filter(|project| project.id == id
            && project.matches_bedrock_catalog(spec.class_id, spec.category_id, &spec.game_version))
            .map(result_entry).collect::<Vec<_>>();
        let total = entries.len() as u32;
        return Ok(Page { entries, total: Some(total), more: false });
    }
    let index = (page_index as u32).saturating_mul(spec.page_size);
    let mut query = crate::core::curseforge::SearchModsQuery::default();
    query.class_id = spec.class_id;
    query.category_id = spec.category_id;
    query.game_version = (!spec.game_version.is_empty()).then(|| spec.game_version.clone());
    query.search_filter = (!spec.search_filter.is_empty()).then(|| spec.search_filter.clone());
    query.sort_field = Some(spec.sort_field);
    query.sort_order = Some(spec.sort_order.clone());
    query.page_size = Some(spec.page_size);
    query.index = Some(index);
    let response = client.search_mods(query).await?;
    let fetched = response.data.len() as u32;
    let mut unique = std::collections::HashSet::new();
    let entries = response.data.into_iter().map(result_entry).filter(|entry| unique.insert(entry.id)).collect();
    let total = response.pagination.and_then(|pagination| pagination.total_count);
    let more = total.map_or(fetched >= spec.page_size, |total| index.saturating_add(fetched) < total);
    Ok(Page { entries, total, more })
}

/// Two nearby metadata pages, nearest forward first. Unknown total allows at
/// most the explicitly advertised next page; exact-ID searches need none.
fn nearby_pages(page: usize, size: usize, total: Option<u32>, more: bool) -> Vec<usize> {
    let end = total.map(|total| (total as usize).div_ceil(size.max(1)));
    let candidates = [page.checked_add(1), if page == 0 { page.checked_add(2) } else { page.checked_sub(1) }];
    candidates.into_iter().flatten()
        .filter(|&target| end.map_or(target < page || (more && target == page + 1), |end| target < end))
        .collect()
}

/// Only list summaries cross this channel. A failed speculative request
/// ends the batch, and a closed receiver avoids starting the next request.
async fn prefetch_pages<T, F, Fut>(
    spec: SearchSpec,
    targets: Vec<usize>,
    tx: tokio::sync::mpsc::Sender<(String, Result<Page<T>, String>)>,
    delay: Duration,
    mut fetch: F,
) where
    F: FnMut(SearchSpec, usize) -> Fut,
    Fut: std::future::Future<Output = Result<Page<T>, String>>,
{
    tokio::time::sleep(delay).await;
    for target in targets {
        if tx.is_closed() { break; }
        let key = spec.key(target);
        let result = fetch(spec.clone(), target).await;
        let failed = result.is_err();
        if tx.send((key, result)).await.is_err() || failed { break; }
    }
}

fn schedule_prefetch(state: &mut DownloadPageState, cx: &mut App, spec: SearchSpec, current: usize) {
    if state.tab != super::DownloadTab::ResourcePack || spec.exact_id.is_some()
        || state.curseforge_prefetch_abort.is_some()
        || state.curseforge_prefetch_backoff.is_some_and(|until| until > Instant::now())
    { return; }
    let now = Instant::now();
    let targets = nearby_pages(current, spec.page_size as usize, state.curseforge_total_count, state.curseforge_has_more)
        .into_iter().filter(|&page| !state.curseforge_pages.recent(&spec.key(page), now))
        .collect::<Vec<_>>();
    if targets.is_empty() { return; }
    state.cancel_curseforge_prefetch();
    let generation = state.curseforge_prefetch_epoch;
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    // Current page already committed: idle briefly, then fetch sequentially.
    let task = match crate::tasks::runtime::spawn_io(prefetch_pages(
        spec, targets, tx, Duration::from_millis(180),
        |spec, target| async move { fetch_page(&spec, target).await },
    )) { Ok(task) => task, Err(_) => return };
    state.curseforge_prefetch_abort = Some(task.abort_handle());
    cx.spawn(async move |cx| {
        while let Some((key, result)) = rx.recv().await {
            let accepted = cx.update_global(|state: &mut DownloadPageState, _| {
                if state.curseforge_prefetch_epoch != generation || state.tab != super::DownloadTab::ResourcePack {
                    return false;
                }
                match result {
                    Ok(page) => state.curseforge_pages.insert(key, page, Instant::now()),
                    Err(_) => state.curseforge_prefetch_backoff = Some(Instant::now() + Duration::from_secs(60)),
                }
                true
            }).unwrap_or(false);
            if !accepted { break; }
        }
        let _ = cx.update_global(|state: &mut DownloadPageState, _| {
            if state.curseforge_prefetch_epoch == generation { state.curseforge_prefetch_abort = None; }
        });
    }).detach();
}

fn load(page_index_override: Option<usize>, resize: Option<Resize>, cx: &mut App) {
    let (
        invalidate_pending,
        last_key,
        key,
        page_index,
        class_id,
        category_id,
        game_version,
        search_filter,
        exact_id,
        sort_field,
        sort_order,
        page_size,
        curseforge_view_epoch,
    ) = cx.read_global(|state: &DownloadPageState, _cx| {
        let page_size = resize.map_or(state.curseforge_page_size, |request| request.size);
        let trimmed_search_query = state.search_query.trim();
        let trimmed_game_version = state.curseforge_selected_game_version.trim();
        let exact_id = project_id(trimmed_search_query);
        let page_index = if exact_id.is_some() {
            0
        } else {
            page_index_override.or(state.curseforge_pending_page_index)
                .unwrap_or(state.curseforge_page_index)
        };
        let key = SearchSpec {
            class_id: state.curseforge_selected_root_id,
            category_id: state.curseforge_selected_sub_id,
            game_version: trimmed_game_version.to_string(),
            search_filter: trimmed_search_query.to_string(),
            exact_id,
            sort_field: state.curseforge_sort_field,
            sort_order: state.curseforge_sort_order.to_string(),
            page_size,
        }.key(page_index);
        (
            state.curseforge_invalidate_task.is_some(),
            state.curseforge_last_query_key.to_string(),
            key,
            page_index,
            state.curseforge_selected_root_id,
            state.curseforge_selected_sub_id,
            trimmed_game_version.to_string(),
            trimmed_search_query.to_string(),
            exact_id,
            state.curseforge_sort_field,
            state.curseforge_sort_order.to_string(),
            page_size,
            state.curseforge_view_epoch,
        )
    });

    if invalidate_pending {
        return;
    }
    if last_key == key && page_index_override.is_none() {
        return;
    }

    if let Some(request) = resize {
        let cached = cx.update_global(|state: &mut DownloadPageState, _| {
            // Exact-ID lookups and short result sets already fit. No new I/O.
            if state.curseforge_page_index == 0
                && !state.curseforge_has_more
                && state.curseforge_mods.len() <= page_size as usize
            {
                state.curseforge_last_query_key = SharedString::from(key.clone());
                state.curseforge_visible_query = state.curseforge_last_query_key.clone();
                state.curseforge_page_size = page_size;
                state.curseforge_page_anchor = Some(request.anchor);
                return true;
            }
            supersede_request(state);
            false
        });
        if cached {
            return;
        }
    }

    let state_already_invalidated = page_index_override.is_some() || last_key.is_empty();

    if last_key != key && !state_already_invalidated {
        let _ = cx.update_global(|state: &mut DownloadPageState, cx| {
            invalidate_results(state, cx);
        });
    }

    // Capture the request generation after any invalidation.
    let curseforge_results_epoch = cx.update_global(|state: &mut DownloadPageState, _cx| {
        if page_index_override.is_none() {
            state.curseforge_results_loading = true;
            state.curseforge_results_error = None;
            state.curseforge_last_query_key = SharedString::from(key.clone());
        }
        state.curseforge_results_epoch
    });

    // A warm page is interactive immediately. A recent validation suppresses
    // rapid back/forward requests; a stale hit refreshes in the background.
    let warm = cx.update_global(|state: &mut DownloadPageState, _| {
        let Some((page, stale)) = state.curseforge_pages.get(&key, Instant::now()) else {
            // Do not paint another category/search under the new controls.
            // A refresh of the visible query, by contrast, keeps its rows.
            if page_index_override.is_none() && state.curseforge_visible_query.as_ref() != key
                && !state.curseforge_mods.is_empty()
            {
                state.curseforge_mods.clear();
                state.curseforge_results_list_seq = state.curseforge_results_list_seq.wrapping_add(1);
            }
            return None;
        };
        publish_page(state, page, key.clone(), page_index, page_index_override, resize, page_size, false);
        Some(stale)
    });
    let revalidation = warm.is_some() || cx.read_global(|state: &DownloadPageState, _| {
        state.curseforge_visible_query.as_ref() == key
    });
    if revalidation && warm.is_none() {
        cx.update_global(|state: &mut DownloadPageState, _| {
            state.curseforge_results_loading = false;
        });
    }

    let target_page_index = page_index;
    let query = SearchSpec {
        class_id, category_id, game_version, search_filter, exact_id, sort_field, sort_order, page_size,
    };
    if warm == Some(false) {
        cx.update_global(|state: &mut DownloadPageState, cx| schedule_prefetch(state, cx, query, target_page_index));
        return;
    }
    let prefetch_query = query.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task = match crate::tasks::runtime::spawn_io(async move {
        let _ = tx.send(fetch_page(&query, target_page_index).await);
    }) {
        Ok(task) => task,
        Err(error) => {
            cx.update_global(|state: &mut DownloadPageState, _| {
                fail_request(state, t!("CurseForge.schedule_search_failed", error = error.to_string()));
            });
            return;
        }
    };
    let abort_handle = task.abort_handle();
    let _ = cx.update_global(|state: &mut DownloadPageState, _cx| {
        if let Some(handle) = state.curseforge_results_abort_handle.replace(abort_handle) {
            handle.abort();
        }
    });

    cx.spawn(async move |cx| {
        let result = rx
            .await
            .map_err(|_| "curseforge search task dropped".to_string());

        match result {
            Ok(Ok(page)) => {
                match cx.update_global(|state: &mut DownloadPageState, app| {
                    if !accepts_response(state, curseforge_view_epoch, curseforge_results_epoch) {
                        return false;
                    }
                    state.curseforge_results_abort_handle = None;
                    state.curseforge_pages.insert(key.clone(), page.clone(), Instant::now());
                    publish_page(state, page, key, target_page_index, page_index_override, resize, page_size, revalidation);
                    schedule_prefetch(state, app, prefetch_query, target_page_index);
                    true
                }) {
                    Ok(_) => {}
                    Err(error) => tracing::warn!("curseforge results update failed: {error:?}"),
                }
            }
            Ok(Err(error_message)) | Err(error_message) => {
                match cx.update_global(|state: &mut DownloadPageState, _cx| {
                    if !accepts_response(state, curseforge_view_epoch, curseforge_results_epoch) {
                        return false;
                    }
                    fail_request(state, SharedString::from(error_message));
                    true
                }) {
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!("curseforge results error update failed: {error:?}")
                    }
                }
            }
        }

        Ok::<(), ()>(())
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{DownloadPageState, page_anchor, project_id, project_not_found};
    use gpui::{point, px};

    fn paged_state() -> DownloadPageState {
        let mut state = DownloadPageState::default();
        state.tab = super::super::DownloadTab::ResourcePack;
        state.curseforge_total_count = Some(19);
        state.curseforge_page_size = 9;
        state.curseforge_last_query_key = "committed:0".into();
        state
    }

    #[::core::prelude::v1::test]
    fn prefetch_has_bounded_neighbors_and_unknown_total_guard() {
        use super::nearby_pages;
        assert_eq!(nearby_pages(0, 6, Some(100), true), [1, 2]);
        assert_eq!(nearby_pages(4, 6, Some(100), true), [5, 3]);
        assert_eq!(nearby_pages(2, 6, Some(18), false), [1]);
        assert_eq!(nearby_pages(0, 6, None, true), [1]);
        assert!(nearby_pages(0, 6, Some(1), false).is_empty());
        assert!(nearby_pages(0, 6, None, false).is_empty());
    }

    #[::core::prelude::v1::test]
    fn page_prefetch_isolated_by_query_and_reused_on_next_turn() {
        let mut cache = super::super::page_cache::PageCache::default();
        let now = super::Instant::now();
        let mut q = super::SearchSpec { class_id: Some(1), category_id: None, game_version: "26.70".into(),
            search_filter: "one".into(), exact_id: None, sort_field: 1, sort_order: "desc".into(), page_size: 6 };
        let first = q.key(0);
        for i in super::nearby_pages(0, 6, Some(100), true) {
            cache.insert(q.key(i), super::Page { entries: vec![i], total: Some(100), more: true }, now);
        }
        assert!(cache.get(&first, now).is_none());
        assert_eq!(cache.get(&q.key(1), now).unwrap().0.entries, [1]);
        assert_eq!(cache.get(&q.key(2), now).unwrap().0.entries, [2]);
        q.search_filter = "two".into();
        assert!(cache.get(&q.key(1), now).is_none());
        q.search_filter = "one".into();
        q.page_size = 9;
        assert!(cache.get(&q.key(1), now).is_none());
    }

    #[tokio::test]
    async fn prefetch_worker_is_metadata_only_sequential_and_cancellable() {
        use std::sync::{Arc,atomic::{AtomicUsize,Ordering}};
        let spec = super::SearchSpec { class_id: None, category_id: None, game_version: String::new(),
            search_filter: String::new(), exact_id: None, sort_field: 1, sort_order: "desc".into(), page_size: 6 };
        let calls = Arc::new(AtomicUsize::new(0));
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let counter = Arc::clone(&calls);
        let work = tokio::spawn(super::prefetch_pages(spec.clone(), vec![1,2], tx, super::Duration::from_millis(10),
            move |_, page| {
                counter.fetch_add(1,Ordering::SeqCst);
                async move { if page == 1 { Err::<super::Page<u32>,_>("429".into()) }
                    else { Ok(super::Page {entries: vec![page as u32], total: Some(100), more: true}) } }
            }));
        assert_eq!(calls.load(Ordering::SeqCst),0); // current page has the head start
        let (key,error) = rx.recv().await.unwrap();
        assert_eq!(key,spec.key(1));
        assert!(error.is_err());
        work.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst),1); // never request next on 429
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        drop(rx);
        super::prefetch_pages(spec, vec![1,2], tx, super::Duration::ZERO, |_,_| {
            calls.fetch_add(1,Ordering::SeqCst);
            async { Ok(super::Page { entries: vec![0u32], total: Some(1), more: false }) }
        }).await;
        assert_eq!(calls.load(Ordering::SeqCst),1); // cancellation before I/O
    }

    #[::core::prelude::v1::test]
    fn rapid_page_changes_reject_late_success_and_failure() {
        let mut state = paged_state();
        let view = state.curseforge_view_epoch;
        let mut requests = Vec::new();
        for _ in 0..100 {
            super::supersede_request(&mut state);
            requests.push(state.curseforge_results_epoch);
        }
        assert_eq!(requests.iter().filter(|&&request| super::accepts_response(&state, view, request)).count(), 1);
        let recent = requests[99];
        assert!(super::accepts_response(&state, view, recent));
        state.curseforge_view_epoch = view.wrapping_add(1);
        assert!(!super::accepts_response(&state, view, recent));
    }

    #[::core::prelude::v1::test]
    fn background_failure_retains_warm_page_and_scroll() {
        let mut state = paged_state();
        state.curseforge_page_index = 1;
        state.curseforge_mods.push(super::CurseForgeModEntry {
            id: 42, name: "cached".into(), summary: None, author_names: Vec::new(),
            logo_url: None, download_count: 0., date_modified: "".into(), class_id: None,
            category_ids: Vec::new(),
        });
        state.curseforge_results_scroll.set_offset(point(px(0.), px(-48.)));
        let before = state.curseforge_results_list_seq;
        super::fail_request(&mut state, "offline".into());
        assert_eq!(state.curseforge_page_index, 1);
        assert_eq!(state.curseforge_mods[0].id, 42);
        assert_eq!(state.curseforge_results_list_seq, before);
        assert_eq!(state.curseforge_failed_page_index, None);
        assert!(state.curseforge_results_error.is_some());
        assert_eq!(state.curseforge_results_scroll.offset().y, px(-48.));
    }

    #[::core::prelude::v1::test]
    fn rapid_paging_presents_the_latest_target_then_cancels_back_to_cached_rows() {
        let mut state = paged_state();
        assert!(super::begin_page_transition(&mut state, 1));
        let first = state.curseforge_results_epoch;
        let page = super::super::current_page(&state);
        assert_eq!((page.index, page.showing, page.loading), (1, 9, false));
        assert!(!super::begin_page_transition(&mut state, 1));
        assert!(!super::begin_page_transition(&mut state, 3));
        assert_eq!(state.curseforge_results_epoch, first);
        assert!(super::begin_page_transition(&mut state, 2));
        let second = state.curseforge_results_epoch;
        assert_ne!(second, first);
        let page = super::super::current_page(&state);
        assert_eq!((page.index, page.showing, page.loading), (2, 1, false));
        assert_eq!(state.curseforge_page_index, 0);
        assert!(!super::begin_page_transition(&mut state, 0));
        assert_ne!(state.curseforge_results_epoch, second);
        assert_eq!(state.curseforge_pending_page_index, None);
        assert!(!state.curseforge_results_loading);
        assert!(!state.curseforge_pending_scroll_reset_to_top);
        assert_eq!(&*state.curseforge_last_query_key, "committed:0");
    }

    #[::core::prelude::v1::test]
    fn failed_turn_restores_the_committed_cursor_and_allows_retry() {
        let mut state = paged_state();
        state.curseforge_results_loading = true;
        assert!(!super::begin_page_transition(&mut state, 1));
        state.curseforge_results_loading = false;
        assert!(super::begin_page_transition(&mut state, 1));
        super::fail_request(&mut state, "HTTP 522".into());
        let page = super::super::current_page(&state);
        assert_eq!(page.index, 0);
        assert!(!page.loading);
        assert!(state.curseforge_results_error.is_some());
        assert_eq!(state.curseforge_failed_page_index, Some(1));
        assert_eq!(&*state.curseforge_last_query_key, "committed:0");
        assert!(super::begin_page_transition(&mut state, 1));
        assert!(state.curseforge_results_error.is_none());
    }

    #[::core::prelude::v1::test]
    fn resize_does_not_lock_the_pager_or_publish_unfetched_rows() {
        let mut state = DownloadPageState::default();
        state.curseforge_last_query_key = "list:6".into();
        let before = state.curseforge_results_epoch;
        super::supersede_request(&mut state);
        assert_ne!(state.curseforge_results_epoch, before);
        assert!(!state.curseforge_results_loading);
        assert_eq!(state.curseforge_pending_page_index, None);
        assert_eq!(state.curseforge_page_size, 6);
        assert_eq!(&*state.curseforge_last_query_key, "list:6");
    }

    #[::core::prelude::v1::test]
    fn repeated_resizes_keep_the_absolute_anchor_and_last_page() {
        let mut state = DownloadPageState::default();
        state.curseforge_page_index = 2;
        state.curseforge_page_size = 6;
        let anchor = page_anchor(&state);
        assert_eq!(anchor, 12);
        state.curseforge_page_anchor = Some(anchor);
        state.curseforge_page_size = 9;
        state.curseforge_page_index = anchor / 9;
        assert_eq!(state.curseforge_page_index, 1);
        assert_eq!(page_anchor(&state) / 6, 2);

        state.curseforge_page_index = 1111;
        state.curseforge_total_count = Some(10000);
        state.curseforge_page_anchor = Some(10001);
        assert_eq!(page_anchor(&state), 9999);
        assert_eq!(page_anchor(&state) / 6, 1666);
    }

    #[::core::prelude::v1::test]
    fn only_complete_positive_integer_queries_are_ids() {
        assert_eq!(project_id(" 00042 "), Some(42));
        assert_eq!(project_id("#78022"), Some(78022));
        for text in ["", "#", "0", "+15", "-15", "# abc", "1.21", "123 mod", "2147483648"] {
            assert_eq!(project_id(text), None, "{text}");
        }
    }

    #[::core::prelude::v1::test]
    fn mirror_missing_does_not_hide_final_network_error() {
        assert!(project_not_found("API Error: Status 404 Not Found"));
        assert!(project_not_found("CurseForge 镜像失败（API Error: Status 503 Service Unavailable），官方 API 也失败（API Error: Status 404 Not Found）"));
        assert!(!project_not_found("CurseForge 镜像失败（API Error: Status 404 Not Found），官方 API 也失败（connection timed out）"));
    }
}
