use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use futures::Stream;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

const HISTORY_LIMIT: usize = 64;
static LOCAL_VERSION_GENERATION: AtomicU64 = AtomicU64::new(0);
static LOCAL_VERSION_CHANGES: LazyLock<broadcast::Sender<u64>> =
    LazyLock::new(|| broadcast::channel(16).0);
static HISTORY: LazyLock<Mutex<VecDeque<(u64, Vec<PathBuf>)>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

pub(crate) fn notify_local_versions_changed(paths: impl IntoIterator<Item = PathBuf>) {
    let mut history = HISTORY.lock().unwrap_or_else(|error| error.into_inner());
    let generation = local_version_generation() + 1;
    history.push_back((generation, paths.into_iter().collect()));
    if history.len() > HISTORY_LIMIT {
        history.pop_front();
    }
    LOCAL_VERSION_GENERATION.store(generation, Ordering::Release);
    let _ = LOCAL_VERSION_CHANGES.send(generation);
}

pub fn local_version_generation() -> u64 {
    LOCAL_VERSION_GENERATION.load(Ordering::Acquire)
}

/// Returns changed instance paths for a contiguous range. Missing history requires enumeration.
pub(crate) fn paths_changed(after: u64, through: u64) -> Option<BTreeSet<PathBuf>> {
    let history = HISTORY.lock().unwrap_or_else(|error| error.into_inner());
    if after >= through {
        return Some(BTreeSet::new());
    }
    if history.front()?.0 > after + 1 || history.back()?.0 < through {
        return None;
    }
    Some(
        history
            .iter()
            .filter(|(generation, _)| *generation > after && *generation <= through)
            .flat_map(|(_, paths)| paths.iter().cloned())
            .collect(),
    )
}

pub fn local_version_changes() -> impl Stream<Item = u64> {
    let receiver = LOCAL_VERSION_CHANGES.subscribe();
    futures::stream::unfold(receiver, |mut receiver| async move {
        match receiver.recv().await {
            Ok(generation) => Some((generation, receiver)),
            Err(RecvError::Lagged(_)) => Some((local_version_generation(), receiver)),
            Err(RecvError::Closed) => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt as _;

    #[tokio::test]
    async fn catalog_change_stream_delivers_paths_and_deduplicates_them() {
        let previous = local_version_generation();
        let mut changes = Box::pin(local_version_changes());
        let path = PathBuf::from("new-version");
        notify_local_versions_changed([path.clone(), path.clone()]);
        let generation = changes.next().await.unwrap();
        assert_eq!(generation, previous + 1);
        assert_eq!(
            paths_changed(previous, generation),
            Some(BTreeSet::from([path]))
        );
    }
}
