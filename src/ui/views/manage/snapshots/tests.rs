use super::*;
use crate::core::minecraft::paths::{BuildType, Edition, GameDataRoot};
use std::sync::atomic::{AtomicUsize, Ordering};

fn key(path: impl AsRef<Path>, layout: BuildType, kind: Kind) -> Key {
    Key::game(
        &GameDataRoot {
            path: Arc::from(path.as_ref()),
            build_type: layout,
            edition: Edition::Release,
        },
        kind,
        None,
        &SharedString::from("zh-CN"),
    )
}

fn servers(name: &str) -> Snapshot {
    Snapshot::Servers(
        Arc::from([ManageServerEntry {
            key: "server:0".into(),
            index: 0,
            name: name.to_owned().into(),
            address: "localhost".into(),
            port: 19132,
            file_path: "external_servers.txt".into(),
            line_number: 1,
        }]),
        Arc::default(),
    )
}

fn pending(key: &Key) -> (Arc<Flight>, Interest) {
    let Lookup::Pending(flight) = lookup(key) else {
        panic!("expected a pending scan");
    };
    let consumer = flight.subscribe();
    (flight, consumer)
}

#[test]
fn game_keys_follow_the_root_and_only_use_relevant_fields() {
    let root = GameDataRoot {
        path: Arc::from(Path::new("shared")),
        build_type: BuildType::Gdk,
        edition: Edition::Release,
    };
    let isolated = GameDataRoot {
        path: Arc::from(Path::new("isolated")),
        ..root.clone()
    };
    let uwp = GameDataRoot {
        build_type: BuildType::Uwp,
        ..root.clone()
    };
    let a = SharedString::from("A");
    let b = SharedString::from("B");
    let en = SharedString::from("en-US");
    let zh = SharedString::from("zh-CN");
    let resource = |root, user, locale| Key::game(root, Kind::ResourcePack, user, locale);
    assert_ne!(
        resource(&root, Some(&a), &en),
        resource(&root, Some(&b), &en)
    );
    assert_eq!(resource(&uwp, Some(&a), &en), resource(&uwp, Some(&b), &en));
    assert_ne!(
        resource(&root, Some(&a), &en),
        resource(&root, Some(&a), &zh)
    );
    assert_ne!(
        resource(&root, Some(&a), &en),
        resource(&isolated, Some(&a), &en)
    );
    assert_ne!(
        resource(&root, Some(&a), &en),
        resource(&uwp, Some(&a), &en)
    );

    let maps = |root, user, locale| Key::game(root, Kind::World, user, locale);
    assert_eq!(maps(&root, Some(&a), &en), maps(&root, Some(&a), &zh));
    assert_ne!(maps(&root, Some(&a), &en), maps(&root, Some(&b), &en));
    assert_eq!(maps(&uwp, Some(&a), &en), maps(&uwp, Some(&b), &en));

    let pack = Path::new("shared/Users/Shared/games/com.mojang/resource_packs/pack_a");
    assert!(resource(&root, None, &en).matches_change(pack));
    assert!(resource(&root, Some(&a), &en).matches_change(pack));
    assert!(!resource(&root, Some(&b), &en).matches_change(Path::new(
        "shared/Users/A/games/com.mojang/resource_packs/private"
    )));
    assert!(!resource(&isolated, None, &en).matches_change(pack));
    assert!(!Key::game(&root, Kind::BehaviorPack, None, &en).matches_change(pack));
    assert!(!maps(&root, Some(&a), &en).matches_change(pack));
}

#[test]
fn external_asset_paths_respect_account_and_file_kind() {
    let root = GameDataRoot {
        path: Arc::from(Path::new("instance")),
        build_type: BuildType::Gdk,
        edition: Edition::Release,
    };
    let user = SharedString::from("A");
    let locale = SharedString::from("en-US");
    let screenshot = Key::game(&root, Kind::Screenshot, Some(&user), &locale);
    let server = Key::game(&root, Kind::Server, Some(&user), &locale);
    let base = Path::new("instance/Users/A/games/com.mojang");
    for relative in [
        "Screenshots",
        "Screenshots/day",
        "Screenshots/photo.PNG",
        "Screenshots/day/photo.jpeg",
        "Screenshots/day/photo.json",
        "Screenshots/photo.mc",
    ] {
        assert!(
            screenshot.matches_change(&base.join(relative)),
            "{relative}"
        );
    }
    for relative in [
        "Screenshots/day/too/deep.png",
        "Screenshots/photo.txt",
        "minecraftpe/external_servers.txt",
        "resource_packs/pack/pack_icon.png",
    ] {
        assert!(
            !screenshot.matches_change(&base.join(relative)),
            "{relative}"
        );
    }
    assert!(!screenshot.matches_change(Path::new(
        "instance/Users/B/games/com.mojang/Screenshots/photo.png"
    )));
    assert!(server.matches_change(&base.join("minecraftpe/external_servers.txt")));
    assert!(!server.matches_change(&base.join("minecraftpe/options.txt")));
    assert!(!server.matches_change(Path::new(
        "instance/Users/Shared/games/com.mojang/minecraftpe/external_servers.txt"
    )));
    let mods = Key::Mods("instance".into());
    let lock = Path::new("instance/.bmcbl-levilamina-lock.json");
    assert!(mods.matches_change(lock));
    assert!(mods.requires_rescan());
    assert!(mods.matches_change(Path::new("instance/mods/fixture")));
    assert!(mods.matches_change(Path::new("instance/BLoader/mods/fixture")));
    assert!(!mods.matches_change(Path::new("instance/mods/fixture/entry.dll")));
    assert!(!mods.matches_change(Path::new("other/.bmcbl-levilamina-lock.json")));
}

#[test]
fn cache_bounds_ready_entries_and_bytes() {
    let mut cache = Cache::default();
    let first = key("first", BuildType::Uwp, Kind::Server);
    cache.insert(first.clone(), servers("first"), 64);
    for index in 0..MAX_ENTRIES {
        let next = key(format!("root-{index}"), BuildType::Uwp, Kind::Server);
        cache.insert(next, servers("next"), 64);
    }
    assert_eq!(cache.entries.len(), MAX_ENTRIES);
    assert!(!cache.entries.contains_key(&first));

    let next = key("full-budget", BuildType::Uwp, Kind::Server);
    cache.insert(next.clone(), servers("budget"), MAX_BYTES);
    assert_eq!(cache.entries.len(), 1);
    assert!(cache.entries.contains_key(&next));
}

#[test]
fn an_import_reads_only_its_changed_pack() {
    let temp = tempfile::tempdir().unwrap();
    let key = key(temp.path(), BuildType::Uwp, Kind::ResourcePack);
    let pack_root = temp.path().join("games/com.mojang/resource_packs");
    let existing = pack_root.join("existing");
    let added = pack_root.join("added");
    for path in [&existing, &added] {
        std::fs::create_dir_all(path).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        std::fs::write(
            path.join("manifest.json"),
            format!(r#"{{"header":{{"name":"{name}"}}}}"#),
        )
        .unwrap();
    }
    let base = parse_asset_changes(&key, std::slice::from_ref(&existing), &[]);
    assert_eq!(base.len(), 1);
    let untouched = parse_asset_changes(&key, std::slice::from_ref(&existing), &base);
    assert!(matches!(untouched, std::borrow::Cow::Borrowed(_)));
    // A partial external write is not evidence of deletion. Truly removed
    // descriptors are covered by the dedicated eviction regression.
    std::fs::write(existing.join("manifest.json"), b"{").unwrap();
    let unreadable = parse_asset_changes(&key, std::slice::from_ref(&existing), &base);
    assert!(matches!(unreadable, std::borrow::Cow::Borrowed(_)));

    let updated = parse_asset_changes(&key, std::slice::from_ref(&added), &base);
    assert_eq!(updated.len(), 2);
    assert_eq!(updated[0].display_name.as_ref(), "existing");
    assert_eq!(updated[1].display_name.as_ref(), "added");
}

#[tokio::test]
async fn a_hundred_warm_lookups_share_one_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let key = key(temp.path(), BuildType::Uwp, Kind::Server);
    let (flight, _consumer) = pending(&key);
    let Snapshot::Servers(first, _) = flight
        .load(&key, async { Ok(servers("first")) })
        .await
        .unwrap()
    else {
        panic!("expected servers");
    };
    for _ in 0..100 {
        let Lookup::Ready(Snapshot::Servers(next, _)) = lookup(&key) else {
            panic!("warm lookup would have to scan");
        };
        assert!(Arc::ptr_eq(&first, &next));
    }
}

#[tokio::test]
async fn in_flight_waiters_receive_the_same_oversized_result() {
    let temp = tempfile::tempdir().unwrap();
    let key = key(temp.path(), BuildType::Gdk, Kind::Server);
    let (first, _first_consumer) = pending(&key);
    let (second, _second_consumer) = pending(&key);
    assert!(Arc::ptr_eq(&first, &second));

    let reads = AtomicUsize::new(0);
    let scan = || async {
        reads.fetch_add(1, Ordering::Relaxed);
        tokio::task::yield_now().await;
        Ok(servers(&"x".repeat(MAX_BYTES / 2)))
    };
    let (left, right) = tokio::join!(first.load(&key, scan()), second.load(&key, scan()));
    let (Snapshot::Servers(left, _), Snapshot::Servers(right, _)) = (left.unwrap(), right.unwrap())
    else {
        panic!("expected servers");
    };
    assert!(Arc::ptr_eq(&left, &right));
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    assert!(cached(&key).is_none());
}

#[tokio::test]
async fn invalidation_rejects_old_results_without_discarding_other_roots() {
    let temp = tempfile::tempdir().unwrap();
    let key = key(temp.path(), BuildType::Uwp, Kind::Server);
    let other = Key::Mods("unrelated-instance".into());
    store(other.clone(), servers("unaffected"));
    let (flight, _consumer) = pending(&key);
    let result = flight
        .load(&key, async {
            invalidate_matching(|candidate| candidate == &key);
            Ok(servers("old"))
        })
        .await;
    assert!(result.is_err());
    assert!(cached(&key).is_none());
    assert!(cached(&other).is_some());

    let (latest, _consumer) = pending(&key);
    assert!(!Arc::ptr_eq(&latest, &flight));
    assert!(
        latest
            .load(&key, async { Ok(servers("current")) })
            .await
            .is_ok()
    );
    assert!(matches!(lookup(&key), Lookup::Ready(_)));
}

#[tokio::test]
async fn queued_work_without_a_consumer_never_runs() {
    let temp = tempfile::tempdir().unwrap();
    let key = key(temp.path(), BuildType::Uwp, Kind::Server);
    let (flight, consumer) = pending(&key);
    let permits = SCANS.acquire_many(2).await.unwrap();
    let scan = flight.load(&key, async { panic!("abandoned scan ran") });
    tokio::pin!(scan);
    assert!(futures::poll!(&mut scan).is_pending());
    drop(consumer);
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), scan)
        .await
        .unwrap();
    assert!(result.is_err());
    drop(permits);
    let (next, _consumer) = pending(&key);
    assert!(!Arc::ptr_eq(&flight, &next));
}

#[tokio::test]
async fn started_work_warms_the_cache_after_its_consumer_leaves() {
    let temp = tempfile::tempdir().unwrap();
    let key = key(temp.path(), BuildType::Uwp, Kind::Server);
    let (flight, consumer) = pending(&key);
    flight
        .load(&key, async {
            drop(consumer);
            Ok(servers("completed"))
        })
        .await
        .unwrap();
    assert!(matches!(lookup(&key), Lookup::Ready(_)));
}
