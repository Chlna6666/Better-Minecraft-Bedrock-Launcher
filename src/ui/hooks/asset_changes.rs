//! Unified filesystem asset-change scheduling for GPUI views.
//!
//! One cancellable scoped hook owns native non-recursive directory watches,
//! coalesces bursts, and uses a low-frequency backstop only for missed
//! notifications or unsupported/missing paths. Domain code supplies the
//! current snapshot and a metadata-only probe; no I/O occurs on the UI thread.

use futures::future::{Either, select};
use gpui::{App, Context, Task};
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::sync::mpsc;

const DEBOUNCE: Duration = Duration::from_millis(120);
const BACKSTOP: Duration = Duration::from_secs(5);
const MAX_WATCH_DIRECTORIES: usize = 512;

enum WatchSignal {
    Paths(Vec<PathBuf>),
    Rebind,
    Rescan,
}

#[derive(Default)]
pub(crate) struct ChangeSet {
    pub paths: Vec<PathBuf>,
    pub directories: Vec<PathBuf>,
}

pub(crate) struct FileChangeHook {
    sender: mpsc::Sender<WatchSignal>,
    overflow: Arc<AtomicBool>,
    _task: Task<()>,
}
impl FileChangeHook {
    pub(crate) fn rebind(&self) {
        if self.sender.try_send(WatchSignal::Rebind).is_err() {
            self.overflow.store(true, Ordering::Release);
        }
    }
}

/// Own a single scope's native watches and dispatch changed source paths.
/// Dropping the handle cancels the subscription and releases watcher handles.
pub(crate) fn observe<V, B, S, Read, Probe, Publish>(
    cx: &mut Context<V>,
    read_baseline: Read,
    probe: Probe,
    publish: Publish,
) -> FileChangeHook
where
    V: 'static,
    B: Clone + Send + 'static,
    S: Default + Send + 'static,
    Read: Fn(&V, &App) -> Option<B> + 'static,
    Probe: Fn(Option<&B>, Option<&[PathBuf]>, &mut S) -> ChangeSet + Send + Sync + 'static,
    Publish: Fn(&mut V, &mut Context<V>, &B, ChangeSet) + 'static,
{
    let (sender, mut receiver) = mpsc::channel(64);
    let tx = sender.clone();
    let overflow = Arc::new(AtomicBool::new(false));
    let over = overflow.clone();
    let probe = Arc::new(probe);
    let task = cx.spawn(async move |view, cx| {
        let mut observer = Observer::default();
        let mut retained = S::default();
        let mut hints: Option<Vec<PathBuf>> = None;
        loop {
            let Ok(current) = view.update(cx, |this, cx| read_baseline(this, cx)) else {
                break;
            };
            let baseline = current.clone();
            let tx = tx.clone();
            let over_worker = over.clone();
            let action = probe.clone();
            let work = gpui_tokio::Tokio::spawn_result(cx, async move {
                crate::tasks::runtime::blocking::run_io(move || {
                    let mut result = action(baseline.as_ref(), hints.as_deref(), &mut retained);
                    observer.set(std::mem::take(&mut result.directories), &tx, &over_worker);
                    (observer, retained, result)
                })
                .await
                .map_err(anyhow::Error::msg)
            })
            .await;
            let Ok((next, state, result)) = work else {
                break;
            };
            observer = next;
            retained = state;
            if !result.paths.is_empty()
                && let Some(current) = current.as_ref()
                && view
                    .update(cx, |this, cx| publish(this, cx, current, result))
                    .is_err()
            {
                break;
            }

            // End the mutable receive borrow before draining the burst queue.
            let wake = {
                let timer = cx.background_executor().timer(BACKSTOP);
                let signal = receiver.recv();
                futures::pin_mut!(timer, signal);
                match select(signal, timer).await {
                    Either::Left((signal, _)) => Some(signal),
                    Either::Right(_) => None,
                }
            };
            match wake {
                Some(Some(first)) => {
                    cx.background_executor().timer(DEBOUNCE).await;
                    let mut paths = Vec::new();
                    let mut rescan = over.swap(false, Ordering::AcqRel);
                    let mut add = |signal| match signal {
                        WatchSignal::Paths(changed) => paths.extend(changed),
                        WatchSignal::Rebind | WatchSignal::Rescan => rescan = true,
                    };
                    add(first);
                    while let Ok(signal) = receiver.try_recv() {
                        add(signal);
                    }
                    paths.sort();
                    paths.dedup();
                    hints = (!rescan).then_some(paths);
                }
                Some(None) => break,
                None => {
                    hints = None;
                    over.store(false, Ordering::Release);
                }
            }
        }
    });
    FileChangeHook {
        sender,
        overflow,
        _task: task,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DirectoryIdentity {
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
}
fn directory_identity(path: &Path) -> Option<DirectoryIdentity> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let md = std::fs::metadata(path).ok()?;
    md.is_dir().then(|| DirectoryIdentity {
        created: md.created().ok(),
        #[cfg(unix)]
        inode: (md.dev(), md.ino()),
    })
}
fn existing_directory(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|candidate| candidate.parent().is_some() && candidate.is_dir())
        .map(Path::to_owned)
}

#[derive(Default)]
struct Observer {
    watcher: Option<RecommendedWatcher>,
    directories: HashMap<PathBuf, DirectoryIdentity>,
}
impl Observer {
    fn set(
        &mut self,
        desired: Vec<PathBuf>,
        sender: &mpsc::Sender<WatchSignal>,
        overflow: &Arc<AtomicBool>,
    ) {
        if self.watcher.is_none() {
            let tx = sender.clone();
            let overflow = overflow.clone();
            self.watcher = RecommendedWatcher::new(
                move |result: notify::Result<notify::Event>| {
                    let signal = match result {
                        Ok(event) if !matches!(event.kind, EventKind::Access(_)) => {
                            if event.paths.is_empty() || event.need_rescan() {
                                WatchSignal::Rescan
                            } else {
                                WatchSignal::Paths(event.paths)
                            }
                        }
                        Ok(_) => return,
                        Err(_) => WatchSignal::Rescan,
                    };
                    if tx.try_send(signal).is_err() {
                        overflow.store(true, Ordering::Release);
                    }
                },
                Config::default(),
            )
            .ok();
        }
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        let mut paths = HashMap::new();
        let mut seen = HashSet::new();
        for path in desired {
            if !seen.insert(path.clone()) {
                continue;
            }
            let Some(dir) = existing_directory(&path) else {
                continue;
            };
            if let Some(identity) = directory_identity(&dir) {
                paths.insert(dir, identity);
                if paths.len() >= MAX_WATCH_DIRECTORIES {
                    break;
                }
            }
        }
        self.directories.retain(|dir, identity| {
            if paths.get(dir) == Some(identity) {
                true
            } else {
                let _ = watcher.unwatch(dir);
                false
            }
        });
        for (dir, identity) in paths {
            if !self.directories.contains_key(&dir)
                && watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok()
            {
                self.directories.insert(dir, identity);
            }
        }
    }
}
