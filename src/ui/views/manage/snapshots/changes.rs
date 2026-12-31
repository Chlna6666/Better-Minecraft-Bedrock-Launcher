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
                cx.update(|cx| crate::ui::state::import::publish_asset_changes(None, cx))?;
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
                cx.update(|cx| crate::ui::state::import::publish_asset_changes(Some(paths), cx))?;
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

type Base = (Key, Snapshot, u64);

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
            let (rescans, deltas): (Vec<_>, Vec<_>) = bases
                .into_iter()
                .partition(|(key, _, _)| key.requires_rescan());
            let mut results = Vec::new();
            // Keep the ready cache entry available until the replacement has
            // finished scanning. Use the same bounded scan slots as page loads.
            for (key, _, revision) in rescans {
                let snapshot = async {
                    let _slot = super::SCANS.acquire().await.map_err(|error| error.to_string())?;
                    key.scan().await
                }.await;
                let value = match snapshot {
                    Ok(value) => {
                        let bytes = value.estimated_bytes();
                        Some((value, bytes))
                    }
                    Err(error) => {
                        tracing::warn!(%error, kind = ?key.kind(), "Failed to refresh Manage snapshot");
                        None
                    }
                };
                results.push((key, revision, value));
            }
            if !deltas.is_empty() {
                let mut parsed = crate::tasks::runtime::blocking::run_io(move || {
                    deltas
                        .into_iter()
                        .filter_map(|(key, snapshot, revision)| {
                            let Snapshot::Assets(entries) = snapshot else { return None };
                            let value = match parse_asset_changes(&key, &paths, &entries) {
                                Cow::Owned(items) => {
                                    let value = Snapshot::Assets(items.into());
                                    let bytes = value.estimated_bytes();
                                    Some((value, bytes))
                                }
                                Cow::Borrowed(_) => None,
                            };
                            Some((key, revision, value))
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(anyhow::Error::msg)?;
                results.append(&mut parsed);
            }
            Ok::<_, anyhow::Error>(results)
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
            let visual_change = entry.value.presentation_changed(&value);
            if entry.value.observation_equal(&value) {
                continue;
            }
            if bytes <= MAX_BYTES {
                // Advance the canonical observation even when presentation is
                // identical. The active hook reads this same-scope baseline;
                // no AssetChange or view rebuild is needed for a disk touch.
                cache.insert(key, value, bytes);
                changed |= visual_change;
            } else {
                cache.entries.remove(&key);
                changed = true;
            }
        }
    }
    (retry, changed)
}

fn base(cache: &Cache, key: &Key) -> Option<Base> {
    let entry = cache.entries.get(key)?;
    match &entry.value {
        Snapshot::Assets(_)
        | Snapshot::Screenshots(_)
        | Snapshot::Servers(..)
        | Snapshot::Mods(..) => Some((key.clone(), entry.value.clone(), entry.revision)),
        _ => None,
    }
}

fn needs_users(key: &Key, users: &[super::ManageGdkUser], paths: &[PathBuf]) -> bool {
    paths
        .iter()
        .filter(|path| key.matches_change(path))
        .any(|path| {
            let Ok(relative) = path.strip_prefix(key.root().join("Users")) else {
                return false;
            };
            let mut components = relative.iter();
            let Some(folder) = components.next().and_then(std::ffi::OsStr::to_str) else {
                return false;
            };
            let Some(user) = users
                .iter()
                .find(|entry| entry.folder_name.as_ref() == folder)
            else {
                return true;
            };
            if components.next() != Some(std::ffi::OsStr::new("games"))
                || components.next() != Some(std::ffi::OsStr::new("com.mojang"))
            {
                return false;
            }
            // Only refresh a directory summary for the affected capability.
            // Avoid invalidating all GDK users every time a pack is updated.
            match components.next().and_then(std::ffi::OsStr::to_str) {
                Some("minecraftWorlds") => !user.has_worlds,
                Some("Screenshots") => !user.has_screenshots,
                Some("minecraftpe")
                    if components.next() == Some(std::ffi::OsStr::new("external_servers.txt")) =>
                {
                    !user.has_servers
                }
                _ => false,
            }
        })
}

/// A failed read is not proof that an asset was removed. Preserve existing
/// rows on transient sharing/permission errors and invalid partial writes.
fn asset_missing(kind: Kind, path: &Path) -> bool {
    let absent = |path: &Path| {
        fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
    };
    if absent(path) {
        return true;
    }
    match kind {
        Kind::ResourcePack | Kind::BehaviorPack => absent(&path.join("manifest.json")),
        Kind::SkinPack => matches!(
            crate::core::minecraft::skin_packs::read_manifest(path),
            Ok(None)
        ),
        Kind::Cape if path.is_dir() => {
            absent(&path.join("manifest.json")) || absent(&path.join("cape.json"))
        }
        Kind::Mod => [
            "manifest.json",
            ".manifest.json",
            "bloader.json",
            ".bloader.json",
        ]
        .iter()
        .all(|name| absent(&path.join(name))),
        _ => false,
    }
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
                registrations
                    .as_ref()
                    .and_then(|registrations| {
                        crate::tasks::manage_service::registered_mod_manifest(
                            Path::new(instance.as_ref()),
                            path,
                            path.parent() == Some(&bloader),
                            registrations,
                        )
                    })
                    .map(data::asset_from_mod)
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
            (Some(index), None) if asset_missing(key.kind(), path) => {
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
        let pack = com_mojang_dir(tmp.path())
            .join("skin_packs")
            .join("fixture");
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
    fn full_refresh_targets_cached_screenshots_servers_and_registration() {
        use crate::core::minecraft::paths::{
            BuildType, Edition, GameDataRoot, user_com_mojang_dir,
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = GameDataRoot {
            path: tmp.path().into(),
            build_type: BuildType::Gdk,
            edition: Edition::Release,
        };
        let a = gpui::SharedString::from("A");
        let b = gpui::SharedString::from("B");
        let locale = gpui::SharedString::from("en-US");
        let screenshots = Key::game(&root, Kind::Screenshot, Some(&a), &locale);
        let servers = Key::game(&root, Kind::Server, Some(&a), &locale);
        let other_screenshots = Key::game(&root, Kind::Screenshot, Some(&b), &locale);
        let other_servers = Key::game(&root, Kind::Server, Some(&b), &locale);
        let mods = Key::Mods(tmp.path().to_string_lossy().into_owned().into());
        let other_mods = Key::Mods(
            tmp.path()
                .join("other")
                .to_string_lossy()
                .into_owned()
                .into(),
        );
        let mut cache = Cache::default();
        for key in [&screenshots, &other_screenshots] {
            cache.insert(key.clone(), Snapshot::Screenshots(Arc::from([])), 10);
        }
        for key in [&servers, &other_servers] {
            cache.insert(
                key.clone(),
                Snapshot::Servers(Arc::from([]), Arc::default()),
                10,
            );
        }
        for key in [&mods, &other_mods] {
            cache.insert(
                key.clone(),
                Snapshot::Mods(Arc::from([]), Arc::default()),
                10,
            );
        }
        let mojang = user_com_mojang_dir(tmp.path(), "A");
        let paths = [
            mojang.join("Screenshots/day/photo.png"),
            mojang.join("minecraftpe/external_servers.txt"),
            tmp.path().join(".bmcbl-levilamina-lock.json"),
        ];
        let (bases, changed) = collect_bases(&paths, &mut cache);
        assert!(!changed);
        assert_eq!(bases.len(), 3);
        assert_eq!(cache.entries.len(), 6);
        assert!(bases.iter().all(|(key, _, _)| key.requires_rescan()));
        assert!(bases.iter().any(|(key, _, _)| key == &screenshots));
        assert!(bases.iter().any(|(key, _, _)| key == &servers));
        assert!(bases.iter().any(|(key, _, _)| key == &mods));
        let results = bases
            .into_iter()
            .map(|(key, value, revision)| (key, revision, Some((value, 12))))
            .collect();
        let (retry, committed) = commit(&mut cache, results);
        // A complete rescan can be necessary to verify content, but equal
        // snapshots don't replace their cache entry or publish UI changes.
        assert!(!committed && retry.is_empty());
        for key in [
            &screenshots,
            &servers,
            &mods,
            &other_screenshots,
            &other_servers,
            &other_mods,
        ] {
            assert_eq!(cache.entries[key].bytes, 10);
        }

        // An observed file revision with identical rendered server entries
        // must replace the backend snapshot and correct its byte accounting,
        // without producing a visual event or touching another user's cache.
        fs::create_dir_all(paths[1].parent().unwrap()).unwrap();
        fs::write(&paths[1], b"[]").unwrap();
        let observed = Arc::new(super::super::revision::read_scope(&paths[1..2]).unwrap());
        let observation = Snapshot::Servers(Arc::from([]), observed.clone());
        let bytes = observation.estimated_bytes();
        let prior = cache.entries[&servers].revision;
        let (retry, visible_change) = commit(
            &mut cache,
            vec![(servers.clone(), prior, Some((observation, bytes)))],
        );
        assert!(retry.is_empty() && !visible_change);
        assert_ne!(cache.entries[&servers].revision, prior);
        assert_eq!(cache.entries[&servers].bytes, bytes);
        assert!(
            matches!(&cache.entries[&servers].value, Snapshot::Servers(_, revision) if revision == &observed)
        );
        assert_eq!(cache.entries[&other_servers].bytes, 10);

        // A genuine new screenshot does change list presentation and is
        // published once, with the replacement's true memory estimate.
        fs::create_dir_all(paths[0].parent().unwrap()).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]))
            .save(&paths[0])
            .unwrap();
        let image_path: gpui::SharedString = paths[0].to_string_lossy().into_owned().into();
        let mut row = super::super::ManageScreenshotEntry {
            key: image_path.clone(),
            image_path,
            asset_revision: None,
            folder_path: paths[0]
                .parent()
                .unwrap()
                .to_string_lossy()
                .into_owned()
                .into(),
            file_name: "photo.png".into(),
            capture_time_iso: None,
            capture_time_label: None,
            modified_iso: None,
            modified_label: None,
            size_bytes: Some(fs::metadata(&paths[0]).unwrap().len()),
            size_label: None,
            gdk_user: Some(a.clone()),
        };
        row.asset_revision = Some(Arc::new(
            super::super::revision::read_screenshot(&row).unwrap(),
        ));
        let snapshot = Snapshot::Screenshots(Arc::from([row]));
        let bytes = snapshot.estimated_bytes();
        let prior = cache.entries[&screenshots].revision;
        let (retry, visible_change) = commit(
            &mut cache,
            vec![(screenshots.clone(), prior, Some((snapshot.clone(), bytes)))],
        );
        assert!(retry.is_empty() && visible_change);
        assert_ne!(cache.entries[&screenshots].revision, prior);
        assert_eq!(cache.entries[&screenshots].bytes, bytes);
        assert_eq!(cache.entries[&other_screenshots].bytes, 10);
        let prior = cache.entries[&screenshots].revision;
        let (retry, visible_change) = commit(
            &mut cache,
            vec![(screenshots.clone(), prior, Some((snapshot, bytes)))],
        );
        assert!(retry.is_empty() && !visible_change);
        assert_eq!(cache.entries[&screenshots].revision, prior);
        assert_eq!(cache.entries[&screenshots].bytes, bytes);
    }

    #[test]
    fn descriptors_removed_from_existing_asset_folders_evict_without_malformed_reads() {
        use crate::core::minecraft::paths::{BuildType, Edition, GameDataRoot, com_mojang_dir};
        let tmp = tempfile::tempdir().unwrap();
        let root = GameDataRoot {
            path: tmp.path().into(),
            build_type: BuildType::Uwp,
            edition: Edition::Release,
        };
        for (kind, folder) in [
            (Kind::ResourcePack, "resource_packs"),
            (Kind::BehaviorPack, "behavior_packs"),
        ] {
            let key = Key::game(&root, kind, None, &"en-US".into());
            let pack = com_mojang_dir(tmp.path()).join(folder).join("fixture");
            let manifest = pack.join("manifest.json");
            fs::create_dir_all(&pack).unwrap();
            fs::write(&manifest, r#"{"header":{"name":"Fixture"}}"#).unwrap();
            let paths = [pack.clone()];
            let base = parse_asset_changes(&key, &paths, &[]).into_owned();
            assert_eq!(base.len(), 1);
            fs::write(&manifest, b"{").unwrap();
            assert!(matches!(
                parse_asset_changes(&key, &paths, &base),
                Cow::Borrowed(_)
            ));
            fs::remove_file(&manifest).unwrap();
            assert!(parse_asset_changes(&key, &paths, &base).is_empty());
            assert!(pack.is_dir());
        }
        let cape = tmp.path().join("cape");
        fs::create_dir_all(&cape).unwrap();
        fs::write(cape.join("manifest.json"), b"{}").unwrap();
        fs::write(cape.join("cape.json"), b"{").unwrap();
        assert!(!asset_missing(Kind::Cape, &cape));
        fs::remove_file(cape.join("cape.json")).unwrap();
        assert!(asset_missing(Kind::Cape, &cape));
        let module = tmp.path().join("module");
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join(".manifest.json"), b"{").unwrap();
        assert!(!asset_missing(Kind::Mod, &module));
        fs::remove_file(module.join(".manifest.json")).unwrap();
        assert!(asset_missing(Kind::Mod, &module));
    }

    #[test]
    fn stale_delta_keeps_the_newest_entry_and_retries_from_it() {
        let mut cache = Cache::default();
        let key = Key::Mods("mods".into());
        let items = Snapshot::Mods(Arc::from([]), Arc::default());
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

    #[test]
    fn world_delta_updates_same_path_cover_and_saved_metadata() {
        use crate::core::minecraft::paths::{BuildType, Edition, GameDataRoot, com_mojang_dir};
        let tmp = tempfile::tempdir().unwrap();
        let root = GameDataRoot {
            path: tmp.path().into(),
            build_type: BuildType::Uwp,
            edition: Edition::Release,
        };
        let key = Key::game(&root, Kind::World, None, &"en-US".into());
        let world = com_mojang_dir(tmp.path())
            .join("minecraftWorlds")
            .join("fixture");
        fs::create_dir_all(&world).unwrap();
        fs::write(world.join("level.dat"), b"fixture").unwrap();
        fs::write(world.join("levelname.txt"), "Fixture").unwrap();
        let cover = world.join("world_icon.png");
        let paths = [world.clone()];
        let initial = parse_asset_changes(&key, &paths, &[]).into_owned();
        assert!(initial[0].icon_path.is_none());

        fs::write(&cover, b"red").unwrap();
        let before = parse_asset_changes(&key, &paths, &initial).into_owned();
        assert!(before[0].icon_path.is_some());
        std::thread::sleep(std::time::Duration::from_millis(25));
        fs::write(&cover, b"blu").unwrap();
        let updated = parse_asset_changes(&key, &paths, &before);
        assert!(matches!(updated, Cow::Owned(_)));
        assert_eq!(before[0].icon_path, updated[0].icon_path);
        assert_ne!(before[0].world_revision, updated[0].world_revision);
        assert!(matches!(
            parse_asset_changes(&key, &paths, &updated),
            Cow::Borrowed(_)
        ));
        fs::remove_file(&cover).unwrap();
        let no_cover = parse_asset_changes(&key, &paths, &updated);
        assert_eq!(no_cover.len(), 1);
        assert!(no_cover[0].icon_path.is_none());
    }
}
