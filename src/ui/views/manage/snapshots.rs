//! 管理页按需加载的有界显示快照。
//!
//! 只有页面真正请求列表时才扫描磁盘；缓存由明确的业务失效或刷新动作丢弃。
//! 这里没有文件监听、没有启动预热，也没有后台轮询：外部程序造成的变化在下次
//! 刷新时体现，而不是持续跟踪。
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use crate::core::minecraft::paths::{GamePathOptions, resolve_game_root};
use crate::tasks::runtime::blocking::run_io;

use super::data;
use super::state::{
    ManageAssetEntry, ManagePackSubtype, ManageScreenshotEntry, ManageServerEntry, ManageTab,
    ManageVersionConfig, ManagedVersionEntry,
};

mod memory;
mod request;

use request::Request;

const MAX_ENTRIES: usize = 48;
const MAX_BYTES: usize = 16 * 1024 * 1024;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));
// 只服务交互请求：最多两个扫描并行，缓存未命中也不会排在更多扫描之后。
static SCANS: LazyLock<tokio::sync::Semaphore> = LazyLock::new(|| tokio::sync::Semaphore::new(2));

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Key {
    root: PathBuf,
    kind: Kind,
    locale: String,
    user: Option<String>,
    source: String,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Kind {
    Mod,
    ResourcePack,
    BehaviorPack,
    SkinPack,
    Cape,
    World,
    Screenshot,
    Server,
    Statistics,
}

#[derive(Clone)]
enum Snapshot {
    Assets(Arc<[ManageAssetEntry]>),
    Screenshots(Arc<[ManageScreenshotEntry]>),
    Servers(Arc<[ManageServerEntry]>),
}

/// 一个列表的缓存槽：`gate` 保证同一列表同时只有一次扫描。
struct Entry {
    gate: tokio::sync::Mutex<()>,
    value: Mutex<Option<Snapshot>>,
}

impl Entry {
    fn snapshot(&self) -> Option<Snapshot> {
        self.value
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

struct CachedEntry {
    entry: Arc<Entry>,
    accessed: Instant,
    bytes: usize,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, CachedEntry>,
}

impl Cache {
    fn entry(&mut self, key: &Key) -> Arc<Entry> {
        if let Some(cached) = self.entries.get_mut(key) {
            cached.accessed = Instant::now();
            return cached.entry.clone();
        }
        let entry = Arc::new(Entry {
            gate: tokio::sync::Mutex::new(()),
            value: Mutex::new(None),
        });
        self.entries.insert(
            key.clone(),
            CachedEntry {
                entry: entry.clone(),
                accessed: Instant::now(),
                bytes: 0,
            },
        );
        self.trim();
        entry
    }

    fn trim(&mut self) {
        let mut bytes = self
            .entries
            .values()
            .map(|entry| entry.bytes)
            .sum::<usize>();
        while self.entries.len() > MAX_ENTRIES || bytes > MAX_BYTES {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.accessed)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                bytes = bytes.saturating_sub(entry.bytes);
            }
        }
    }
}

async fn load(
    key: Key,
    scan: impl Future<Output = Result<Snapshot, String>>,
) -> Result<Snapshot, String> {
    let entry = {
        let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        cache.entry(&key)
    };
    // 同一列表只跑一次扫描：第二个请求等待第一个结果，不会重复读取磁盘。
    let _gate = entry.gate.lock().await;
    if let Some(value) = entry.snapshot() {
        return Ok(value);
    }
    let _slot = SCANS.acquire().await.map_err(|error| error.to_string())?;
    let started = Instant::now();
    let value = scan.await?;
    let bytes = value.estimated_bytes();
    tracing::debug!(kind = ?key.kind, root = %key.root.display(), bytes,
        elapsed_ms = started.elapsed().as_millis(), "Manage snapshot scanned");
    publish(key, &entry, value.clone(), bytes);
    Ok(value)
}

fn publish(key: Key, entry: &Arc<Entry>, value: Snapshot, bytes: usize) {
    let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    if bytes <= MAX_BYTES
        && let Some(cached) = cache.entries.get_mut(&key)
        && Arc::ptr_eq(&cached.entry, entry)
    {
        *entry
            .value
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(value);
        cached.bytes = bytes;
        cached.accessed = Instant::now();
    }
    cache.trim();
}

pub async fn load_assets(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    tab: ManageTab,
    subtype: ManagePackSubtype,
    user: Option<&str>,
    locale: &str,
) -> Result<Arc<[ManageAssetEntry]>, String> {
    let request = Request {
        version,
        config,
        tab,
        subtype,
        user,
        locale,
    };
    let key = request.key().await?;
    let expected = key.clone();
    let value = load(key, async {
        let entries = data::scan_assets(version, config, tab, subtype, user, locale)
            .await
            .map(|entries| Snapshot::Assets(Arc::from(entries)))?;
        request.validate(&expected).await?;
        Ok(entries)
    })
    .await?;
    match value {
        Snapshot::Assets(entries) => Ok(entries),
        _ => Err("资源缓存类型错误".into()),
    }
}

pub async fn load_screenshots(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    user: Option<&str>,
) -> Result<Arc<[ManageScreenshotEntry]>, String> {
    let request = Request {
        version,
        config,
        tab: ManageTab::Screenshot,
        subtype: ManagePackSubtype::Resource,
        user,
        locale: "",
    };
    let key = request.key().await?;
    let expected = key.clone();
    let value = load(key, async {
        let entries = data::scan_screenshots(version, config, user)
            .await
            .map(|entries| Snapshot::Screenshots(Arc::from(entries)))?;
        request.validate(&expected).await?;
        Ok(entries)
    })
    .await?;
    match value {
        Snapshot::Screenshots(entries) => Ok(entries),
        _ => Err("截图缓存类型错误".into()),
    }
}

pub async fn load_external_servers(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    user: Option<&str>,
) -> Result<Arc<[ManageServerEntry]>, String> {
    let request = Request {
        version,
        config,
        tab: ManageTab::Server,
        subtype: ManagePackSubtype::Resource,
        user,
        locale: "",
    };
    let key = request.key().await?;
    let expected = key.clone();
    let value = load(key, async {
        let entries = data::scan_external_servers(version, config, user)
            .await
            .map(|entries| Snapshot::Servers(Arc::from(entries)))?;
        request.validate(&expected).await?;
        Ok(entries)
    })
    .await?;
    match value {
        Snapshot::Servers(entries) => Ok(entries),
        _ => Err("服务器缓存类型错误".into()),
    }
}

/// 丢弃全部已加载列表；下一次请求重新扫描。
pub(super) fn invalidate() {
    CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entries
        .clear();
}

#[cfg(test)]
mod tests;
