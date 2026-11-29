//! Bounded, on-demand snapshots for the Manage page.
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};
use std::time::Instant;

use gpui::SharedString;
use tokio::sync::{Notify, OnceCell, Semaphore};

use super::data;
use super::state::{
    ManageAssetEntry, ManageGdkUser, ManagePackSubtype, ManageScreenshotEntry, ManageServerEntry,
    ManageTab, ManageVersionConfig,
};

mod memory;
mod request;

pub(super) use request::{Key, Kind};

const MAX_ENTRIES: usize = 48;
const MAX_BYTES: usize = 16 * 1024 * 1024;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));
static SCANS: Semaphore = Semaphore::const_new(2);

#[derive(Clone)]
pub(super) enum Snapshot {
    Assets(Arc<[ManageAssetEntry]>),
    Screenshots(Arc<[ManageScreenshotEntry]>),
    Servers(Arc<[ManageServerEntry]>),
    Users(Arc<[ManageGdkUser]>),
    Config(Arc<ManageVersionConfig>),
}

#[derive(Default)]
pub(super) struct Flight {
    result: OnceCell<Result<Snapshot, String>>,
    invalidated: AtomicBool,
    consumers: AtomicUsize,
    unused: Notify,
}

pub(super) struct Interest(Arc<Flight>);

impl Interest {
    pub(super) fn is_for(&self, flight: &Arc<Flight>) -> bool {
        Arc::ptr_eq(&self.0, flight)
    }
}

impl Drop for Interest {
    fn drop(&mut self) {
        if self.0.consumers.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.unused.notify_one();
        }
    }
}

impl Flight {
    pub(super) fn subscribe(self: &Arc<Self>) -> Interest {
        self.consumers.fetch_add(1, Ordering::AcqRel);
        Interest(self.clone())
    }

    fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
        self.unused.notify_one();
    }

    async fn scan_slot(&self) -> Result<tokio::sync::SemaphorePermit<'static>, String> {
        loop {
            self.ensure_current()?;
            if self.consumers.load(Ordering::Acquire) == 0 {
                self.invalidate();
                return Err("管理资源请求已无人等待".into());
            }
            tokio::select! {
                permit = SCANS.acquire() => {
                    let permit = permit.map_err(|error| error.to_string())?;
                    self.ensure_current()?;
                    if self.consumers.load(Ordering::Acquire) != 0 {
                        return Ok(permit);
                    }
                }
                () = self.unused.notified() => {}
            }
        }
    }

    pub(super) fn ensure_current(&self) -> Result<(), String> {
        if self.invalidated.load(Ordering::Acquire) {
            return Err("管理资源请求已失效".into());
        }
        Ok(())
    }

    pub(super) async fn read(&self, key: &Key) -> Result<Snapshot, String> {
        self.load(key, key.scan()).await
    }

    async fn load(
        &self,
        key: &Key,
        scan: impl Future<Output = Result<Snapshot, String>>,
    ) -> Result<Snapshot, String> {
        let result = self
            .result
            .get_or_init(|| async {
                let _slot = self.scan_slot().await?;
                let start = Instant::now();
                let result = scan.await;
                let bytes = result.as_ref().ok().map(Snapshot::estimated_bytes);
                tracing::debug!(kind = ?key.kind(), root = %key.root().display(), ?bytes,
                elapsed_ms = start.elapsed().as_millis(), "Manage snapshot scanned");

                let mut cache = cache();
                self.ensure_current()?;
                if let (Ok(snapshot), Some(bytes)) = (&result, bytes)
                    && bytes <= MAX_BYTES
                {
                    cache.insert(key.clone(), snapshot.clone(), bytes);
                }
                result
            })
            .await;
        self.ensure_current()?;
        result.clone()
    }
}

struct CachedEntry {
    value: Snapshot,
    accessed: Instant,
    bytes: usize,
    revision: u64,
}

#[derive(Default)]
struct Cache {
    revision: u64,
    entries: HashMap<Key, CachedEntry>,
    // In-flight work is outside the LRU. A cancelled consumer leaves only a weak
    // reference and a future lookup can start a new flight for that key.
    flights: HashMap<Key, Weak<Flight>>,
}

fn cache() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|error| error.into_inner())
}

impl Cache {
    fn insert(&mut self, key: Key, value: Snapshot, bytes: usize) {
        self.revision = self.revision.wrapping_add(1);
        self.entries.insert(
            key,
            CachedEntry {
                value,
                accessed: Instant::now(),
                bytes,
                revision: self.revision,
            },
        );
        self.trim();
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
                bytes -= entry.bytes;
            }
        }
    }

    fn invalidate_flights(&mut self, matches: &impl Fn(&Key) -> bool) {
        self.flights.retain(|key, flight| {
            let Some(flight) = flight.upgrade() else {
                return false;
            };
            if matches(key) {
                flight.invalidate();
                return false;
            }
            true
        });
    }
}

pub(super) enum Lookup {
    Ready(Snapshot),
    Pending(Arc<Flight>),
}

pub(super) fn cached(key: &Key) -> Option<Snapshot> {
    let mut cache = cache();
    let entry = cache.entries.get_mut(key)?;
    entry.accessed = Instant::now();
    Some(entry.value.clone())
}

pub(super) fn lookup(key: &Key) -> Lookup {
    let mut cache = cache();
    if let Some(entry) = cache.entries.get_mut(key) {
        entry.accessed = Instant::now();
        return Lookup::Ready(entry.value.clone());
    }
    if let Some(flight) = cache.flights.get(key).and_then(Weak::upgrade)
        && !flight.invalidated.load(Ordering::Acquire)
        && !flight.result.get().is_some_and(Result::is_err)
    {
        return Lookup::Pending(flight);
    }
    cache.flights.retain(|_, flight| flight.strong_count() != 0);
    let flight = Arc::new(Flight::default());
    cache.flights.insert(key.clone(), Arc::downgrade(&flight));
    Lookup::Pending(flight)
}

pub(super) fn update_matching(
    matches: impl Fn(&Key) -> bool,
    update: impl Fn(&Key, &Snapshot) -> Option<Snapshot>,
) {
    let mut cache = cache();
    cache.invalidate_flights(&matches);
    cache.revision = cache.revision.wrapping_add(1);
    let revision = cache.revision;
    cache.entries.retain(|key, entry| {
        if !matches(key) {
            return true;
        }
        let Some(value) = update(key, &entry.value) else {
            return false;
        };
        entry.bytes = value.estimated_bytes();
        entry.value = value;
        entry.revision = revision;
        entry.bytes <= MAX_BYTES
    });
    cache.trim();
}

pub(super) fn invalidate_matching(matches: impl Fn(&Key) -> bool) {
    let mut cache = cache();
    cache.invalidate_flights(&matches);
    cache.entries.retain(|key, _| !matches(key));
}

pub(super) fn store(key: Key, value: Snapshot) {
    let bytes = value.estimated_bytes();
    let mut cache = cache();
    cache.invalidate_flights(&|candidate| candidate == &key);
    if bytes <= MAX_BYTES {
        cache.insert(key, value, bytes);
    } else {
        cache.entries.remove(&key);
    }
}

pub(crate) fn apply_asset_changes(paths: Arc<[PathBuf]>, cx: &mut gpui::App) {
    let matches = |key: &Key| paths.iter().any(|path| key.matches_change(path));
    let bases = {
        let mut cache = cache();
        cache.invalidate_flights(&matches);
        // A world import can create or populate a new GDK user. Resolve that
        // user's metadata on demand.
        cache.entries.retain(|key, entry| {
            let Snapshot::Users(users) = &entry.value else {
                return true;
            };
            !paths.iter().any(|path| {
                if !key.matches_change(path) {
                    return false;
                }
                let Some(user) = path
                    .strip_prefix(key.root().join("Users"))
                    .ok()
                    .and_then(|relative| relative.iter().next())
                    .and_then(std::ffi::OsStr::to_str)
                else {
                    return false;
                };
                !users
                    .iter()
                    .any(|entry| entry.folder_name.as_ref() == user && entry.has_worlds)
            })
        });
        cache
            .entries
            .iter()
            .filter_map(|(key, entry)| {
                let Snapshot::Assets(assets) = &entry.value else {
                    return None;
                };
                matches(key).then(|| (key.clone(), assets.clone(), entry.revision))
            })
            .collect::<Vec<_>>()
    };
    if bases.is_empty() {
        crate::ui::state::import::publish_asset_changes(paths, cx);
        return;
    }

    let changed = paths.clone();
    let affected_keys = bases
        .iter()
        .map(|(key, _, _)| key.clone())
        .collect::<Vec<_>>();
    let parsed = gpui_tokio::Tokio::spawn_result(cx, async move {
        crate::tasks::runtime::blocking::run_io(move || {
            bases
                .into_iter()
                .map(|(key, base, revision)| {
                    let assets = parse_asset_changes(&key, &changed, &base);
                    let value = Snapshot::Assets(assets.into());
                    let bytes = value.estimated_bytes();
                    (key, revision, value, bytes)
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        match parsed.await {
            Ok(changes) => {
                let mut cache = cache();
                for (key, revision, value, bytes) in changes {
                    // If a later mutation replaced the base during parsing,
                    // force one scoped reread instead of overwriting its data.
                    if let Some(entry) = cache.entries.get(&key) {
                        if entry.revision == revision && bytes <= MAX_BYTES {
                            cache.insert(key, value, bytes);
                        } else {
                            cache.entries.remove(&key);
                        }
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Failed to read installed Manage assets");
                invalidate_matching(|key| affected_keys.contains(key));
            }
        }
        cx.update(|cx| crate::ui::state::import::publish_asset_changes(paths, cx))?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn parse_asset_changes(
    key: &Key,
    paths: &[PathBuf],
    base: &[ManageAssetEntry],
) -> Vec<ManageAssetEntry> {
    let matching = paths
        .iter()
        .filter(|path| key.matches_change(path))
        .collect::<Vec<_>>();
    let mut assets = base
        .iter()
        .filter(|asset| {
            let path = Path::new(if key.kind() == Kind::Mod {
                asset.open_path.as_ref()
            } else {
                asset.file_path.as_ref()
            });
            !matching.iter().any(|changed| changed.as_path() == path)
        })
        .cloned()
        .collect::<Vec<_>>();
    for path in matching {
        let parsed = match key {
            Key::Game {
                root, kind, locale, ..
            } => data::read_asset(*kind, root, locale, path),
            Key::Mods(instance) => {
                let bloader = Path::new(instance.as_ref()).join("BLoader").join("mods");
                crate::tasks::manage_service::mod_manifest(path, path.parent() == Some(&bloader))
                    .map(data::asset_from_mod)
            }
            Key::Config { .. } => None,
        };
        if let Some(asset) = parsed
            && !assets
                .iter()
                .any(|entry| entry.file_path == asset.file_path)
        {
            assets.push(asset);
        }
    }
    assets
}

pub(super) fn invalidate() {
    invalidate_matching(|_| true);
}

#[cfg(test)]
mod tests;
