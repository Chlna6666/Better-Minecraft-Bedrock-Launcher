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

/// Registry icons share the ordinary GPUI image cache. A transient HTTP failure
/// is allowed one delayed recovery for a visible source, rather than leaving
/// a permanently ready Err or creating a new URI every animation frame.
pub(crate) fn icon<F>(
    plugin: &registry::Plugin,
    cache: Option<Entity<BoundedImageCache>>,
    edge: Pixels,
    radius: Pixels,
    placeholder: F,
) -> AnyElement
where
    F: FnOnce() -> AnyElement + 'static,
{
    let Some(uri) = plugin
        .icon_url()
        .and_then(|url| crate::http::gpui_client::registry_icon_uri(&url))
    else {
        return placeholder();
    };
    RegistryThumbnail {
        source: AssetLocation::Uri(uri.into()),
        cache,
        edge,
        radius,
        placeholder,
    }
    .into_any_element()
}

#[derive(IntoElement)]
struct RegistryThumbnail<F: FnOnce() -> AnyElement + 'static> {
    source: AssetLocation,
    cache: Option<Entity<BoundedImageCache>>,
    edge: Pixels,
    radius: Pixels,
    placeholder: F,
}

impl<F: FnOnce() -> AnyElement + 'static> RenderOnce for RegistryThumbnail<F> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let result = match &self.cache {
            Some(cache) => cache.update(cx, |cache, cx| cache.load(&self.source, window, cx)),
            None => window.use_asset::<ResourceImageLoader>(&self.source, cx),
        };
        let content = match result {
            Some(Ok(ready)) => {
                if cx
                    .try_global::<IconRetries>()
                    .is_some_and(|state| state.entries.contains_key(&self.source))
                {
                    cx.global_mut::<IconRetries>().entries.remove(&self.source);
                }
                img(ready)
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            }
            Some(Err(error)) => {
                if let Some(delay) = crate::http::gpui_client::registry_icon_retry_delay(&error) {
                    schedule_icon_retry(cx, self.source, window.current_view(), delay);
                }
                (self.placeholder)()
            }
            None => {
                // If the shared/decoded cache has already been evicted and
                // another visible consumer started loading the same source,
                // cancel only the older timer; never interrupt a fresh load.
                if cx
                    .try_global::<IconRetries>()
                    .and_then(|state| state.entries.get(&self.source))
                    .is_some_and(|entry| matches!(entry, Retry::Waiting { .. }))
                {
                    cx.global_mut::<IconRetries>().entries.remove(&self.source);
                }
                (self.placeholder)()
            }
        };
        div()
            .size(self.edge)
            .flex_none()
            .rounded(self.radius)
            .overflow_hidden()
            .child(content)
    }
}

#[derive(Default)]
struct IconRetries {
    entries: std::collections::HashMap<AssetLocation, Retry>,
    next: u64,
}

impl Global for IconRetries {}

enum Retry {
    Waiting {
        token: u64,
        views: std::collections::HashSet<EntityId>,
    },
    Spent,
}

impl IconRetries {
    fn arm(&mut self, source: AssetLocation, view: EntityId) -> Option<u64> {
        if let Some(retry) = self.entries.get_mut(&source) {
            if let Retry::Waiting { views, .. } = retry {
                views.insert(view);
            }
            return None;
        }
        // Bound timer and state count over years of registry-version changes.
        if self.entries.len() >= 256 {
            let old = self.entries.iter().find_map(|(source, state)| {
                matches!(state, Retry::Spent).then(|| source.clone())
            })?;
            self.entries.remove(&old);
        }
        self.next = self.next.wrapping_add(1);
        self.entries.insert(
            source,
            Retry::Waiting {
                token: self.next,
                views: [view].into_iter().collect(),
            },
        );
        Some(self.next)
    }

    fn complete(
        &mut self,
        source: &AssetLocation,
        expected: u64,
    ) -> Option<std::collections::HashSet<EntityId>> {
        let entry = self.entries.get_mut(source)?;
        if !matches!(entry, Retry::Waiting { token, .. } if *token == expected) {
            return None;
        }
        match std::mem::replace(entry, Retry::Spent) {
            Retry::Waiting { views, .. } => Some(views),
            Retry::Spent => None,
        }
    }
}

fn schedule_icon_retry(
    cx: &mut App,
    source: AssetLocation,
    view: EntityId,
    delay: std::time::Duration,
) {
    if cx
        .try_global::<IconRetries>()
        .and_then(|state| state.entries.get(&source))
        .is_some_and(|entry| match entry {
            Retry::Waiting { views, .. } => views.contains(&view),
            Retry::Spent => true,
        })
    {
        return;
    }
    let token = cx.default_global::<IconRetries>().arm(source.clone(), view);
    let Some(token) = token else {
        return;
    };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        let _ = cx.update(|cx| {
            let Some(views) = cx.global_mut::<IconRetries>().complete(&source, token) else {
                return;
            };
            // This only evicts the failed decoded result. Network work is
            // started by a consuming element if it is still on-screen.
            cx.remove_asset::<ResourceImageLoader>(&source);
            for view in views {
                cx.notify(view);
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod icon_retry_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn icon_retry_coalesces_views_and_is_one_shot() {
        let mut retry = IconRetries::default();
        let source = AssetLocation::Uri(
            "bmcbl-registry-icon://raw.githubusercontent.com/a/b/v1/icon.png".into(),
        );
        let a = EntityId::from(1);
        let b = EntityId::from(2);
        let token = retry.arm(source.clone(), a).unwrap();
        assert!(retry.arm(source.clone(), a).is_none());
        assert!(retry.arm(source.clone(), b).is_none());
        assert!(retry.complete(&source, token + 1).is_none());
        let views = retry.complete(&source, token).unwrap();
        assert_eq!(views.len(), 2);
        assert!(views.contains(&a) && views.contains(&b));
        assert!(retry.arm(source.clone(), b).is_none());
        retry.entries.remove(&source);
        assert_ne!(retry.arm(source, b), Some(token));
    }
}
