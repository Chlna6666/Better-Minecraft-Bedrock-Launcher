//! The discovery API is static: normal browsing fetches numbered pages;
//! search/filtering intersects small ID postings before fetching visible summaries.
use super::{ORIGIN, Plugin, decode, valid_id};
use crate::downloads::verified::valid_sha256;
use futures::{StreamExt as _, TryStreamExt as _};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};

const MAX_PLUGINS: usize = 500;
const PAGE_BYTES: usize = 128 * 1024;
const INDEX_BYTES: usize = 128 * 1024;
const CHUNK_BYTES: usize = 32 * 1024;
const FRESH: Duration = Duration::from_secs(15);
const STALE: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Sort {
    #[default]
    Downloads,
    Name,
    Version,
}
impl Sort {
    fn path(&self) -> &'static str {
        match self {
            Self::Downloads => "downloads",
            Self::Name => "name",
            Self::Version => "version",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Query {
    pub(crate) page: usize,
    pub(crate) size: usize,
    pub(crate) locale: String,
    pub(crate) text: String,
    pub(crate) category: Option<&'static str>,
    pub(crate) status: Option<&'static str>,
    pub(crate) sort: Sort,
}
impl Query {
    pub(crate) fn neighbors(&self, total: usize) -> Vec<Self> {
        let pages = total.div_ceil(self.size.max(1));
        let indices = if self.page == 0 {
            vec![1, 2]
        } else {
            vec![self.page - 1, self.page.saturating_add(1)]
        };
        indices
            .into_iter()
            .filter(|page| *page < pages)
            .map(|page| Self {
                page,
                ..self.clone()
            })
            .collect()
    }
}

#[derive(Clone, Default)]
pub(crate) struct Catalog {
    pub(crate) page: usize,
    pub(crate) total: usize,
    pub(crate) plugins: Arc<[Arc<Plugin>]>,
}

/// UI-thread SWR cache. Only a result matching the active generation can
/// update visible state; background work never publishes to the foreground.
#[derive(Default)]
pub(crate) struct Browser {
    active: Option<Query>,
    pub(crate) generation: u64,
    pages: VecDeque<(Query, Instant, Catalog)>,
    jobs: Vec<tokio::task::AbortHandle>,
    attempted: Option<Instant>,
}
impl Browser {
    pub(crate) fn due(&self, q: &Query, force: bool) -> bool {
        force || !self.active(q) || self.attempted.is_none_or(|at| at.elapsed() >= FRESH)
    }
    pub(crate) fn begin(&mut self, q: &Query, force: bool) -> Option<(u64, Option<Catalog>)> {
        if !self.due(q, force) {
            return None;
        }
        let now = Instant::now();
        self.cancel();
        self.active = Some(q.clone());
        self.attempted = Some(now);
        self.pages
            .retain(|(_, t, _)| now.duration_since(*t) < STALE);
        Some((
            self.generation,
            self.pages
                .iter()
                .find(|(k, _, _)| k == q)
                .map(|(_, _, v)| v.clone()),
        ))
    }
    pub(crate) fn active(&self, query: &Query) -> bool {
        self.active.as_ref() == Some(query)
    }
    pub(crate) fn track(&mut self, job: tokio::task::AbortHandle) {
        self.jobs.retain(|job| !job.is_finished());
        self.jobs.push(job);
    }
    pub(crate) fn cancel(&mut self) {
        for job in self.jobs.drain(..) {
            job.abort();
        }
        self.generation = self.generation.wrapping_add(1);
        self.active = None;
        self.attempted = None;
    }
    pub(crate) fn remember(&mut self, q: Query, page: Catalog) {
        self.pages.retain(|(k, _, _)| *k != q);
        if self.pages.len() == 12 {
            self.pages.pop_front();
        }
        self.pages.push_back((q, Instant::now(), page));
    }
}
impl Drop for Browser {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Deserialize)]
struct Index {
    schema_version: u32,
    revision: String,
    total: usize,
    page_size: usize,
    locales: Vec<String>,
}
#[derive(Deserialize)]
struct Page {
    page: usize,
    total: usize,
    items: Vec<Plugin>,
}
#[derive(Deserialize)]
struct Matches {
    matches: Vec<(String, Vec<String>)>,
    next: Option<usize>,
}

enum Failure {
    Missing,
    Conflict,
    SearchAbsent,
    Invalid(String),
}

impl Failure {
    fn stale(&self) -> bool {
        matches!(self, Self::Missing | Self::Conflict | Self::SearchAbsent)
    }

    fn message(self) -> String {
        match self {
            Self::Missing => "插件目录文件不存在，请刷新后重试".into(),
            Self::Conflict => "插件目录正在更新，请刷新后重试".into(),
            Self::SearchAbsent => "插件目录搜索索引不存在".into(),
            Self::Invalid(message) => message,
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}
impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::Invalid(message.into())
    }
}

type Bytes = Arc<[u8]>;
type Object = Arc<OnceCell<Bytes>>;
struct Origin {
    url: String,
    #[cfg(test)]
    fixture_client: Option<reqwest::Client>,
    index: AsyncMutex<Option<(Instant, Arc<Index>)>>,
    objects: Mutex<VecDeque<(String, Object)>>,
}
impl Origin {
    fn new(url: &str) -> Self {
        Self {
            url: url.into(),
            #[cfg(test)]
            fixture_client: None,
            index: AsyncMutex::new(None),
            objects: Mutex::new(VecDeque::new()),
        }
    }

    async fn read(&self, path: &str, bytes: usize) -> Result<Bytes, Failure> {
        #[cfg(test)]
        let provided = self.fixture_client.clone();
        #[cfg(not(test))]
        let provided: Option<reqwest::Client> = None;
        let client = match provided {
            Some(client) => client,
            None => {
                crate::http::proxy::clients::document_image_client().map_err(|e| e.to_string())?
            }
        };
        let mut request = client
            .get(format!("{}{path}", self.url))
            .timeout(Duration::from_secs(15));
        if path == "/v1/index.json" {
            request = request.header(reqwest::header::CACHE_CONTROL, "no-cache");
        }
        let mut res = request.send().await.map_err(|e| e.to_string())?;
        match res.status() {
            reqwest::StatusCode::NOT_FOUND => return Err(Failure::Missing),
            reqwest::StatusCode::CONFLICT => return Err(Failure::Conflict),
            status if !status.is_success() => {
                return Err(format!("插件目录请求失败：HTTP {status}").into());
            }
            _ => {}
        }
        if res.content_length().is_some_and(|n| n > bytes as u64) {
            return Err("插件目录响应过大".into());
        }
        let mut out = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
            if chunk.len() > bytes - out.len() {
                return Err("插件目录响应过大".into());
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out.into())
    }
    async fn index(&self, force: bool) -> Result<Arc<Index>, String> {
        self.index_after(force, None).await
    }

    // Coalesce revalidation across foreground queries and adjacent prefetch:
    // if another waiter already replaced the snapshot, it has done the check.
    async fn index_after(
        &self,
        force: bool,
        previous: Option<&Arc<Index>>,
    ) -> Result<Arc<Index>, String> {
        let mut slot = self.index.lock().await;
        if let Some((at, index)) = &*slot
            && at.elapsed() < FRESH
            && (!force || previous.is_some_and(|old| !Arc::ptr_eq(old, index)))
        {
            return Ok(index.clone());
        }
        let body = self
            .read("/v1/index.json", INDEX_BYTES)
            .await
            .map_err(Failure::message)?;
        let index: Index = decode(&body)?;
        if index.schema_version != 1
            || !valid_sha256(&index.revision)
            || index.total > MAX_PLUGINS
            || !(1..=100).contains(&index.page_size)
            || index.locales.len() > 128
            || !index.locales.iter().all(|s| safe_tag(s))
        {
            return Err("插件目录索引格式无效".into());
        }
        let index = Arc::new(index);
        *slot = Some((Instant::now(), index.clone()));
        Ok(index)
    }
    async fn object(&self, path: String, limit: usize) -> Result<Bytes, Failure> {
        // Same immutable resource coalesces even when foreground navigation
        // races neighboring prefetch. A cancelled initializer does not poison it.
        let cell = {
            let mut cache = self.objects.lock().unwrap_or_else(|e| e.into_inner());
            let entry = cache
                .iter()
                .position(|(k, _)| k == &path)
                .and_then(|i| cache.remove(i))
                .map(|(_, v)| v)
                .unwrap_or_default();
            if cache.len() >= 96 {
                cache.pop_front();
            }
            cache.push_back((path.clone(), entry.clone()));
            entry
        };
        // Never memoize a negative response from a possibly retired revision.
        cell.get_or_try_init(|| self.read(&path, limit))
            .await
            .cloned()
    }

    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        path: String,
        limit: usize,
    ) -> Result<T, Failure> {
        Ok(decode(&self.object(path, limit).await?)?)
    }

    async fn ids(&self, path: String, total: usize) -> Result<Vec<String>, Failure> {
        let ids: Vec<String> = self.json(path, INDEX_BYTES).await?;
        if ids.len() > total || !unique_ids(ids.iter().map(String::as_str)) {
            return Err("插件目录筛选索引无效".into());
        }
        Ok(ids)
    }
    async fn search(
        &self,
        root: &str,
        text: &str,
        total: usize,
        allow_empty_search: bool,
    ) -> Result<BTreeSet<String>, Failure> {
        let stem = hex::encode(Sha256::digest(
            text.chars().take(2).collect::<String>().as_bytes(),
        ));
        let mut out = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut n = 1;
        loop {
            let suffix = if n == 1 {
                String::new()
            } else {
                format!(".{n}")
            };
            let bytes = match self
                .object(format!("{root}/search/{stem}{suffix}.json"), CHUNK_BYTES)
                .await
            {
                Ok(bytes) => bytes,
                Err(Failure::Missing) if n == 1 && allow_empty_search => return Ok(out),
                Err(Failure::Missing) if n == 1 => return Err(Failure::SearchAbsent),
                Err(error) => return Err(error),
            };
            let part: Matches = decode(&bytes)?;
            for (id, terms) in part.matches {
                if !valid_id(&id) || !seen.insert(id.clone()) || seen.len() > total {
                    return Err("插件目录搜索索引无效".into());
                }
                if terms.iter().any(|term| term.contains(text)) {
                    out.insert(id);
                }
            }
            match part.next {
                None => return Ok(out),
                Some(next) if next == n + 1 && n < total => n = next,
                _ => return Err("插件目录搜索分页无效".into()),
            }
        }
    }
    async fn list(&self, q: &Query, previous: &Catalog, force: bool) -> Result<Catalog, String> {
        if !(1..=60).contains(&q.size) || q.text.len() > 1024 {
            return Err("插件目录查询超出限制".into());
        }
        let index = self.index(force).await?;
        match self.list_revision(q, previous, &index, false).await {
            Err(error) if error.stale() => {
                let latest = self.index_after(true, Some(&index)).await?;
                self.list_revision(q, previous, &latest, true)
                    .await
                    .map_err(Failure::message)
            }
            result => result.map_err(Failure::message),
        }
    }

    async fn list_revision(
        &self,
        q: &Query,
        previous: &Catalog,
        index: &Index,
        allow_empty_search: bool,
    ) -> Result<Catalog, Failure> {
        let root = format!("/v1/r/{}", index.revision);
        let localized = resolve_locale(&q.locale, &index.locales)
            .map(|tag| format!("{root}/locales/{tag}"))
            .unwrap_or_else(|| root.clone());
        let total;
        let page;
        let mut items = Vec::new();
        let sort = q.sort.path();
        if q.category.is_none() && q.status.is_none() && q.text.is_empty() {
            total = index.total;
            let (p, start, end) = window(q, total);
            page = p;
            if start < end {
                for n in start / index.page_size..=(end - 1) / index.page_size {
                    let data: Page = self
                        .json(
                            format!("{localized}/pages/{sort}/{}.json", n + 1),
                            PAGE_BYTES,
                        )
                        .await?;
                    let base = n * index.page_size;
                    if data.page != n + 1
                        || data.total != total
                        || data.items.len() != index.page_size.min(total - base)
                    {
                        return Err("插件目录分页与索引不符".into());
                    }
                    items.extend(
                        data.items
                            .into_iter()
                            .skip(start.saturating_sub(base))
                            .take(end.min(base + index.page_size) - start.max(base)),
                    );
                }
            }
        } else {
            let mut order = self
                .ids(format!("{root}/orders/{sort}.json"), index.total)
                .await?;
            if order.len() != index.total {
                return Err("插件目录排序索引不完整".into());
            }
            for (kind, filter) in [("category", q.category), ("status", q.status)] {
                if let Some(filter) = filter {
                    if !valid_id(filter) {
                        return Err("插件目录筛选值无效".into());
                    }
                    let set: BTreeSet<_> = self
                        .ids(format!("{root}/filters/{kind}/{filter}.json"), index.total)
                        .await?
                        .into_iter()
                        .collect();
                    order.retain(|id| set.contains(id));
                }
            }
            if !q.text.is_empty() && !order.is_empty() {
                let set = self
                    .search(&root, &q.text, index.total, allow_empty_search)
                    .await?;
                order.retain(|id| set.contains(id));
            }
            total = order.len();
            let (p, start, end) = window(q, total);
            page = p;
            items = futures::stream::iter(order.into_iter().skip(start).take(end - start))
                .map(|id| {
                    let path = format!("{localized}/items/{id}.json");
                    async move {
                        let plugin: Plugin = self.json(path, CHUNK_BYTES).await?;
                        if plugin.id != id {
                            return Err("插件目录条目不匹配".into());
                        }
                        Ok::<_, Failure>(plugin)
                    }
                })
                .buffered(4)
                .try_collect()
                .await?;
        }
        if !unique_ids(items.iter().map(|p| p.id.as_str())) {
            return Err("插件目录存在无效或重复的条目".into());
        }
        let prev: BTreeMap<_, _> = previous
            .plugins
            .iter()
            .map(|p| (p.id.as_str(), p))
            .collect();
        let plugins = items
            .into_iter()
            .map(|mut p| {
                p.revision = index.revision.clone();
                prev.get(p.id.as_str())
                    .filter(|old| old.as_ref() == &p)
                    .map(|v| (*v).clone())
                    .unwrap_or_else(|| Arc::new(p))
            })
            .collect::<Vec<_>>()
            .into();
        Ok(Catalog {
            page,
            total,
            plugins,
        })
    }

    async fn detail(&self, id: &str, revision: &str) -> Result<(Bytes, String), Failure> {
        let path = |revision: &str| format!("/v1/r/{revision}/plugins/{id}.json");
        match self.read(&path(revision), super::MAX_DETAIL_BYTES).await {
            Err(error) if error.stale() => {
                let latest = self.index(true).await?;
                let bytes = self
                    .read(&path(&latest.revision), super::MAX_DETAIL_BYTES)
                    .await?;
                Ok((bytes, latest.revision.clone()))
            }
            result => Ok((result?, revision.to_owned())),
        }
    }
}
fn safe_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 63
        && tag.split('-').all(|part| {
            !part.is_empty() && part.len() <= 8 && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

// Look up an emitted tag, never interpolate an arbitrary user language into a URL.
fn resolve_locale<'a>(requested: &str, supported: &'a [String]) -> Option<&'a str> {
    let key = requested.replace('_', "-").to_ascii_lowercase();
    let find = |candidate: &str| {
        supported
            .iter()
            .find(|s| s.eq_ignore_ascii_case(candidate))
            .map(String::as_str)
    };
    if !safe_tag(&key) {
        return None;
    }
    if let Some(exact) = find(&key) {
        return Some(exact);
    }
    let lang = key.split('-').next()?;
    if lang == "zh" {
        let parts = key.split('-').skip(1).collect::<Vec<_>>();
        let traditional = if parts.contains(&"hant") {
            true
        } else if parts.contains(&"hans") {
            false
        } else {
            parts.iter().any(|s| matches!(*s, "tw" | "hk" | "mo"))
        };
        let tags = if traditional {
            ["zh-Hant", "zh-TW", "zh"]
        } else {
            ["zh-Hans", "zh-CN", "zh"]
        };
        return tags.into_iter().find_map(find);
    }
    let mut prefix = key.as_str();
    while let Some((short, _)) = prefix.rsplit_once('-') {
        if let Some(v) = find(short) {
            return Some(v);
        }
        prefix = short;
    }
    if lang == "en"
        && let Some(v) = find("en-US")
    {
        return Some(v);
    }
    let script = key
        .split('-')
        .skip(1)
        .find(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_alphabetic()));
    supported
        .iter()
        .filter(|candidate| {
            script.is_none_or(|tag| {
                candidate
                    .split('-')
                    .any(|part| part.eq_ignore_ascii_case(tag))
            })
        })
        .find(|s| {
            s.split('-')
                .next()
                .is_some_and(|v| v.eq_ignore_ascii_case(lang))
        })
        .map(String::as_str)
}
fn window(q: &Query, total: usize) -> (usize, usize, usize) {
    let page = q.page.min(total.div_ceil(q.size).saturating_sub(1));
    let start = page * q.size;
    (page, start, (start + q.size).min(total))
}
fn unique_ids<'a>(items: impl Iterator<Item = &'a str>) -> bool {
    let mut ids = BTreeSet::new();
    items.into_iter().all(|id| valid_id(id) && ids.insert(id))
}
static ORIGIN_CACHE: LazyLock<Origin> = LazyLock::new(|| Origin::new(ORIGIN));
pub(crate) async fn catalog(q: Query, previous: Catalog, force: bool) -> Result<Catalog, String> {
    ORIGIN_CACHE.list(&q, &previous, force).await
}

pub(super) async fn detail(id: &str, revision: &str) -> Result<(Bytes, String), String> {
    ORIGIN_CACHE
        .detail(id, revision)
        .await
        .map_err(Failure::message)
}

#[cfg(test)]
mod tests;
