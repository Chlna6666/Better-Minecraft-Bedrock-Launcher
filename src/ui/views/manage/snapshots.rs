//! Bounded, on-demand snapshots for the Manage page.
use std::collections::HashMap;
use std::future::Future;
#[cfg(test)]
use std::path::Path;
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

mod changes;
mod memory;
mod observe;
pub(super) mod presentation;
pub(super) mod revision;
pub(super) use observe::{AssetImages, mod_scope_paths, server_scope_paths};
pub(super) use revision::AssetRevision;
mod request;

#[cfg(test)]
use changes::parse_asset_changes;
pub(crate) use changes::start_asset_change_bridge;
pub(super) use request::{Key, Kind};

const MAX_ENTRIES: usize = 48;
const MAX_BYTES: usize = 16 * 1024 * 1024;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));
static SCANS: Semaphore = Semaphore::const_new(2);

#[derive(Clone)]
pub(super) enum Snapshot {
    Assets(Arc<[ManageAssetEntry]>),
    Mods(Arc<[ManageAssetEntry]>, Arc<AssetRevision>),
    Screenshots(Arc<[ManageScreenshotEntry]>),
    Servers(Arc<[ManageServerEntry]>, Arc<AssetRevision>),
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

pub(super) fn invalidate() {
    invalidate_matching(|_| true);
}

#[cfg(test)]
mod tests;
