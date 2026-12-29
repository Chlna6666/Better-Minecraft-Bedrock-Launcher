//! One request lifecycle for both presentations of the plugin marketplace.
use crate::plugins::registry::{self, Browser, Catalog, Query};
use gpui::*;

#[derive(Default)]
pub(crate) struct Listing {
    browser: Browser,
    pub(crate) catalog: Option<Catalog>,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
}
#[cfg(test)]
impl Listing {
    pub(crate) fn seed(&mut self, q: Query, page: Catalog) {
        self.browser.begin(&q, false);
        self.catalog = Some(page);
    }
}
pub(crate) trait Host: Global {
    fn query(&self, cx: &App) -> Query;
    fn listing(&self) -> &Listing;
    fn listing_mut(&mut self) -> &mut Listing;
    fn active(&self) -> bool;
    fn show_page(&mut self, page: usize);
}
pub(crate) fn sync<H: Host>(cx: &mut App) {
    let state = cx.global::<H>();
    if state.active() && !state.listing().browser.active(&state.query(cx)) {
        cx.defer(|cx| load::<H>(cx, false));
    }
}
pub(crate) fn cancel(list: &mut Listing) {
    list.browser.cancel();
    list.loading = false;
}
pub(crate) fn load<H: Host>(cx: &mut App, refresh: bool) {
    let state = cx.global::<H>();
    if !state.active() {
        return;
    }
    let query = state.query(cx);
    if !state.listing().browser.due(&query, refresh)
        || state.listing().loading && state.listing().browser.active(&query)
    {
        return;
    }
    let previous = cx.update_global(|s: &mut H, _| {
        let list = s.listing_mut();
        let (generation, cached) = list.browser.begin(&query, refresh)?;
        list.loading = true;
        list.error = None;
        list.catalog = cached.clone();
        Some((generation, cached.unwrap_or_default()))
    });
    let Some((generation, previous)) = previous else {
        return;
    };
    let q = query.clone();
    let job = crate::tasks::runtime::spawn_io(async move {
        if !q.text.is_empty() && !refresh {
            tokio::time::sleep(std::time::Duration::from_millis(140)).await;
        }
        registry::catalog(q, previous, refresh).await
    });
    if let Ok(job) = &job {
        cx.global_mut::<H>()
            .listing_mut()
            .browser
            .track(job.abort_handle())
    }
    cx.spawn(async move |cx| {
        let result = match job {
            Ok(job) => job.await.map_err(|e| e.to_string()).and_then(|r| r),
            Err(e) => Err(e),
        };
        let _ = cx.update(|cx| {
            let state = cx.global::<H>();
            if !state.active()
                || state.listing().browser.generation != generation
                || state.query(cx) != query
            {
                return;
            }
            let neighbors = cx.update_global(|s: &mut H, _| {
                let list = s.listing_mut();
                list.loading = false;
                match result {
                    Ok(page) => {
                        let exact = Query {
                            page: page.page,
                            ..query.clone()
                        };
                        let neighbors = exact.neighbors(page.total);
                        list.browser.remember(exact, page.clone());
                        let selected = page.page;
                        list.catalog = Some(page);
                        s.show_page(selected);
                        neighbors
                    }
                    Err(e) => {
                        list.error = Some(e);
                        Vec::new()
                    }
                }
            });
            for neighbor in neighbors {
                let q = neighbor.clone();
                // Raw, revision-keyed metadata flights are shared with navigation.
                let Ok(job) = crate::tasks::runtime::spawn_io(registry::catalog(
                    q,
                    Catalog::default(),
                    false,
                )) else {
                    continue;
                };
                cx.global_mut::<H>()
                    .listing_mut()
                    .browser
                    .track(job.abort_handle());
                cx.spawn(async move |cx| {
                    if let Ok(Ok(data)) = job.await {
                        let _ = cx.update(|cx| {
                            let list = cx.global_mut::<H>().listing_mut();
                            if list.browser.generation == generation {
                                list.browser.remember(neighbor, data);
                            }
                        });
                    }
                })
                .detach();
            }
        });
    })
    .detach();
}
