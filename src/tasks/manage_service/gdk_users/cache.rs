//! 按需加载的 GDK 用户缓存。
//!
//! 只在页面请求时枚举用户目录，命中缓存直接返回；没有文件监听，也没有后台轮询。
//! 缓存由显式的 `invalidate`（刷新或业务变更）丢弃，外部变化在下次刷新时体现。
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use crate::tasks::runtime::BlockingTaskOptions;
use crate::tasks::runtime::blocking;

use super::{GdkUserDirectory, scan_user_directories, user_directories};

const MAX_CACHED_ROOTS: usize = 8;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));

#[derive(Default)]
struct Cache {
    entries: HashMap<PathBuf, (Arc<Entry>, Instant)>,
}

impl Cache {
    fn entry(&mut self, root: PathBuf) -> Arc<Entry> {
        if let Some((entry, accessed)) = self.entries.get_mut(&root) {
            *accessed = Instant::now();
            return Arc::clone(entry);
        }
        if self.entries.len() >= MAX_CACHED_ROOTS
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, accessed))| *accessed)
                .map(|(path, _)| path.clone())
        {
            self.entries.remove(&oldest);
        }
        let entry = Arc::new(Entry::default());
        self.entries
            .insert(root, (Arc::clone(&entry), Instant::now()));
        entry
    }
}

#[derive(Default)]
struct Entry {
    state: tokio::sync::Mutex<State>,
    generation: AtomicU64,
    #[cfg(test)]
    scans: AtomicU64,
}

#[derive(Default)]
struct State {
    snapshot: Option<(u64, Vec<GdkUserDirectory>)>,
}

impl Entry {
    async fn read(&self, root: PathBuf) -> Result<Vec<GdkUserDirectory>, String> {
        let mut state = self.state.lock().await;
        let generation = self.generation.load(Ordering::Acquire);
        if let Some((cached_generation, users)) = &state.snapshot
            && *cached_generation == generation
        {
            return Ok(users.clone());
        }
        #[cfg(test)]
        self.scans.fetch_add(1, Ordering::Relaxed);
        let directories = blocking::run(
            BlockingTaskOptions::hidden("枚举 GDK 用户"),
            move || user_directories(&root),
        )
        .await?;
        let users = scan_user_directories(directories).await?;
        // 扫描期间被失效的结果不写回缓存。
        if self.generation.load(Ordering::Acquire) == generation {
            state.snapshot = Some((generation, users.clone()));
        }
        Ok(users)
    }

    fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

pub(super) async fn load(root: PathBuf) -> Result<Vec<GdkUserDirectory>, String> {
    let entry = CACHE
        .lock()
        .map_err(|error| format!("GDK 用户缓存不可用: {error}"))?
        .entry(root.clone());
    entry.read(root).await
}

/// 丢弃已发布的用户列表；下一次请求重新枚举。
pub(super) fn invalidate() -> Result<(), String> {
    let cache = CACHE
        .lock()
        .map_err(|error| format!("GDK 用户缓存不可用: {error}"))?;
    for (entry, _) in cache.entries.values() {
        entry.invalidate();
    }
    Ok(())
}

#[cfg(test)]
mod tests;
