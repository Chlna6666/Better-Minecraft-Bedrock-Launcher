//! Per-profile process exclusion and coalesced activation.
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};
use tokio::sync::mpsc;

/// Result of claiming a profile's instance.
pub enum Instance {
    /// The caller owns the profile while the guard lives.
    Primary(Primary),
    /// Another instance owns the profile and was asked to activate.
    Secondary,
}

/// Owns the OS lock, automatically released on process exit.
pub struct Primary {
    _lock: File,
    activation: PathBuf,
}

/// Watches the profile for requests without polling.
pub struct Activations {
    _watcher: RecommendedWatcher,
    events: mpsc::Receiver<()>,
    path: PathBuf,
}

/// Claims a stable, local directory owned by the current application/user.
/// Never delete the lock file; its open OS lock (not its existence) is authoritative.
/// A secondary process sends an empty signal, never arguments or executable data.
///
/// # Errors
/// Returns filesystem errors. Lock errors never start a second instance.
pub fn acquire(directory: &Path) -> io::Result<Instance> {
    fs::create_dir_all(directory)?;
    let directory = directory.canonicalize()?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("instance.lock"))?;
    let activation = directory.join("activate");
    match lock.try_lock() {
        Ok(()) => Ok(Instance::Primary(Primary {
            _lock: lock,
            activation,
        })),
        Err(TryLockError::WouldBlock) => {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(activation)
            {
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            Ok(Instance::Secondary)
        }
        Err(TryLockError::Error(error)) => Err(error),
    }
}

impl Primary {
    /// Watches for activation, including launches before the watcher was ready.
    ///
    /// # Errors
    /// Returns watcher setup errors.
    pub fn watch(&self) -> notify::Result<Activations> {
        let path = self.activation.clone();
        let (send, events) = mpsc::channel(1);
        let changed = path.clone();
        let signal = send.clone();
        let mut watcher =
            notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                if let Ok(event) = result
                    && (event.need_rescan()
                        || event
                            .paths
                            .iter()
                            .any(|path| path.file_name() == changed.file_name()))
                {
                    let _ = signal.try_send(());
                }
            })?;
        watcher.watch(
            path.parent()
                .ok_or_else(|| notify::Error::generic("instance signal has no directory"))?,
            RecursiveMode::NonRecursive,
        )?;
        let _ = send.try_send(());
        Ok(Activations {
            _watcher: watcher,
            events,
            path,
        })
    }
}

impl Activations {
    /// Consumes one activation; returns false after the channel closes.
    ///
    /// # Errors
    /// Returns errors consuming the signal.
    pub async fn recv(&mut self) -> io::Result<bool> {
        while self.events.recv().await.is_some() {
            match fs::remove_file(&self.path) {
                Ok(()) => return Ok(true),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn lock_is_reusable_and_activation_is_coalesced() {
        let dir = tempfile::tempdir().unwrap();
        let Instance::Primary(first) = acquire(dir.path()).unwrap() else {
            panic!("first launch")
        };
        assert!(matches!(acquire(dir.path()).unwrap(), Instance::Secondary));
        assert!(matches!(acquire(dir.path()).unwrap(), Instance::Secondary));
        let mut events = first.watch().unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(3), events.recv())
                .await
                .unwrap()
                .unwrap()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(150), events.recv())
                .await
                .is_err()
        );
        assert!(matches!(acquire(dir.path()).unwrap(), Instance::Secondary));
        assert!(
            tokio::time::timeout(Duration::from_secs(3), events.recv())
                .await
                .unwrap()
                .unwrap()
        );
        drop(events);
        drop(first);
        assert!(matches!(acquire(dir.path()).unwrap(), Instance::Primary(_)));
    }
}
