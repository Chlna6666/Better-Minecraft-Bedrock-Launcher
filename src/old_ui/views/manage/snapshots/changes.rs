use std::borrow::Cow;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::StreamExt as _;
use gpui::{App, AsyncApp};

use super::{Cache, Key, Kind, MAX_BYTES, ManageAssetEntry, Snapshot, cache, data};

pub(crate) fn start_asset_change_bridge(cx: &mut App) {
    let batches = crate::core::minecraft::assets::path_changes().ready_chunks(32);
    cx.spawn(async move |cx| {
        futures::pin_mut!(batches);
        while let Some(batch) = batches.next().await {
            if batch.iter().any(Option::is_none) {
                super::invalidate_matching(|key| key.kind().tracks_asset_paths());
                cx.update(|cx| crate::old_ui::state::import::publish_asset_changes(None, cx))?;
                continue;
            }
            let mut paths: Vec<_> = batch
                .iter()
                .flatten()
                .flat_map(|paths| paths.iter().cloned())
                .collect();
            paths.sort_unstable();
            paths.dedup();
            let paths = Arc::<[PathBuf]>::from(paths);
            if apply(&paths, cx).await {
                cx.update(|cx| crate::old_ui::state::import::publish_asset_changes(Some(paths), cx))?;
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

type Base = (Key, Arc<[ManageAssetEntry]>, u64);

type Delta = (Key, u64, Option<(Snapshot, usize)>);

fn collect_bases(paths: &[PathBuf], cache: &mut Cache) -> (Vec<Base>, bool) {
    let matches = |key: &Key| paths.iter().any(|path| key.matches_change(path));
    let inflight = cache
        .flights
        .iter()
        .any(|(key, flight)| flight.strong_count() != 0 && matches(key));
    cache.invalidate_flights(&matches);
    let before = cache.entries.len();
    cache.entries.retain(|key, entry| match &entry.value {
        Snapshot::Users(users) => !needs_users(key, users, paths),
        _ => true,
    });
    let bases = cache
        .entries
        .keys()
        .filter(|key| matches(key))
        .filter_map(|key| base(cache, key))
        .collect::<Vec<_>>();
    let changed = inflight || cache.entries.len() != before || bases.is_empty();
    (bases, changed)
}

async fn apply(paths: &Arc<[PathBuf]>, cx: &AsyncApp) -> bool {
    let (mut bases, mut changed) = collect_bases(paths, &mut cache());
    while !bases.is_empty() {
        let paths = paths.clone();
        let revisions = bases
            .iter()
            .map(|(key, _, revision)| (key.clone(), *revision))
            .collect::<Vec<_>>();
        let parsed = gpui_tokio::Tokio::spawn_result(cx, async move {
            crate::tasks::runtime::blocking::run_io(move || {
                bases
                    .into_iter()
                    .map(|(key, entries, revision)| {
                        let value = match parse_asset_changes(&key, &paths, &entries) {
                            Cow::Owned(items) => {
                                let value = Snapshot::Assets(items.into());
                                let bytes = value.estimated_bytes();
                                Some((value, bytes))
                            }
                            Cow::Borrowed(_) => None,
                        };
                        (key, revision, value)
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .map_err(anyhow::Error::msg)
        })
        .await;
        let mut cache = cache();
        bases = Vec::new();
        match parsed {
            Ok(results) => {
                let (retry, committed) = commit(&mut cache, results);
                bases = retry;
                changed |= committed;
            }
            Err(error) => {
                tracing::warn!(%error, "Failed to read changed Manage assets");
                // Keep unrelated and already replaced cache entries intact.
                cache.entries.retain(|key, entry| {
                    !revisions
                        .iter()
                        .any(|(affected, rev)| affected == key && *rev == entry.revision)
                });
                changed = true;
            }
        }
    }
    changed
}

fn commit(cache: &mut Cache, results: Vec<Delta>) -> (Vec<Base>, bool) {
    let mut retry = Vec::new();
    let mut changed = false;
    for (key, revision, value) in results {
        let Some(entry) = cache.entries.get(&key) else {
            changed = true;
            continue;
        };
        if entry.revision != revision {
            if let Some(latest) = base(cache, &key) {
                retry.push(latest);
            }
            continue;
        }
        if let Some((value, bytes)) = value {
            if bytes <= MAX_BYTES {
                cache.insert(key, value, bytes);
            } else {
                cache.entries.remove(&key);
            }
            changed = true;
        }
    }
    (retry, changed)
}

fn base(cache: &Cache, key: &Key) -> Option<Base> {
    let entry = cache.entries.get(key)?;
    let Snapshot::Assets(assets) = &entry.value else {
        return None;
    };
    Some((key.clone(), assets.clone(), entry.revision))
}

fn needs_users(key: &Key, users: &[super::ManageGdkUser], paths: &[PathBuf]) -> bool {
    paths
        .iter()
        .filter(|path| key.matches_change(path))
        .any(|path| {
            path.strip_prefix(key.root().join("Users"))
                .ok()
                .and_then(|relative| relative.iter().next())
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|user| {
                    !users
                        .iter()
                        .any(|entry| entry.folder_name.as_ref() == user && entry.has_worlds)
                })
        })
}

pub(super) fn parse_asset_changes<'a>(
    key: &Key,
    paths: &[PathBuf],
    base: &'a [ManageAssetEntry],
) -> Cow<'a, [ManageAssetEntry]> {
    let registrations = if let Key::Mods(instance) = key {
        match crate::core::levilamina::mod_registration_index(Path::new(instance.as_ref())) {
            Ok(index) => Some(index),
            Err(error) => {
                tracing::warn!(%error, "Mod registration snapshot unavailable");
                return Cow::Borrowed(base);
            }
        }
    } else {
        None
    };
    let mut assets = Cow::Borrowed(base);
    for path in paths.iter().filter(|path| key.matches_change(path)) {
        let parsed = match key {
            Key::Game {
                root, kind, locale, ..
            } => match data::read_asset(*kind, root, locale, path) {
                Ok(asset) => asset,
                Err(error) => {
                    tracing::warn!("Unable to refresh asset: {error:#}");
                    // A sharing or permission error is not evidence of deletion.
                    if error.downcast_ref::<std::io::Error>().is_some() {
                        continue;
                    }
                    None
                }
            },
            Key::Mods(instance) => {
                let bloader = Path::new(instance.as_ref()).join("BLoader").join("mods");
                registrations.as_ref().and_then(|registrations| {
                    crate::tasks::manage_service::registered_mod_manifest(
                        Path::new(instance.as_ref()), path, path.parent() == Some(&bloader), registrations,
                    )
                }).map(data::asset_from_mod)
            }
            Key::Config { .. } => None,
        };
        let position = assets.iter().position(|asset| {
            let stored = if key.kind() == Kind::Mod {
                &asset.open_path
            } else {
                &asset.file_path
            };
            Path::new(stored.as_ref()) == path
        });
        match (position, parsed) {
            (Some(index), Some(asset)) if assets[index] != asset => assets.to_mut()[index] = asset,
            (None, Some(asset)) => assets.to_mut().push(asset),
            (Some(index), None)
                if key.kind() == Kind::SkinPack
                    || fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
                    || (key.kind() == Kind::Mod
                        && ["manifest.json", ".manifest.json", "bloader.json", ".bloader.json"]
                            .iter().all(|name| fs::symlink_metadata(path.join(name))
                                .is_err_and(|error| error.kind() == ErrorKind::NotFound))) =>
            {
                assets.to_mut().remove(index);
            }
            _ => {}
        }
    }
    assets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_empty_manifest_evicts_skin_while_folder_still_exists() {
        use crate::core::minecraft::paths::{BuildType, Edition, GameDataRoot, com_mojang_dir};
        let tmp = tempfile::tempdir().unwrap();
        let root = GameDataRoot {
            path: tmp.path().into(),
            build_type: BuildType::Uwp,
            edition: Edition::Release,
        };
        let key = Key::game(&root, Kind::SkinPack, None, &"en-US".into());
        let pack = com_mojang_dir(tmp.path()).join("skin_packs").join("fixture");
        let manifest = pack.join("manifest.json");
        fs::create_dir_all(&pack).unwrap();
        fs::write(&manifest, r#"{"header":{"name":"Fixture"}}"#).unwrap();
        let paths = [pack.clone()];
        let base = parse_asset_changes(&key, &paths, &[]).into_owned();
        assert_eq!(base.len(), 1);
        fs::remove_file(&manifest).unwrap();
        assert!(parse_asset_changes(&key, &paths, &base).is_empty());
        fs::write(&manifest, b"").unwrap();
        assert!(parse_asset_changes(&key, &paths, &base).is_empty());
        assert!(pack.is_dir());
    }

    #[test]
    fn stale_delta_keeps_the_newest_entry_and_retries_from_it() {
        let mut cache = Cache::default();
        let key = Key::Mods("mods".into());
        let items = Snapshot::Assets(Arc::from([]));
        cache.insert(key.clone(), items.clone(), 10);
        let revision = cache.entries[&key].revision;
        cache.insert(key.clone(), items.clone(), 10);
        let latest = cache.entries[&key].revision;

        let (retry, changed) = commit(&mut cache, vec![(key.clone(), revision, Some((items, 12)))]);
        assert!(!changed);
        assert_eq!(cache.entries[&key].revision, latest);
        assert_eq!(cache.entries[&key].bytes, 10);
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].2, latest);
    }
}
