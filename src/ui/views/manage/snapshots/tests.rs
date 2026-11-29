use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

// 异步用例共享进程级 CACHE，必须串行执行，否则失效动作会互相清空结果。
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|error| error.into_inner())
}

fn test_key(root: &std::path::Path) -> Key {
    Key {
        root: root.into(),
        kind: Kind::Server,
        locale: String::new(),
        user: None,
        source: "Uwp:Release".into(),
    }
}

fn servers(name: &str) -> Snapshot {
    Snapshot::Servers(Arc::from([ManageServerEntry {
        key: "server:0".into(),
        index: 0,
        name: name.to_owned().into(),
        address: "localhost".into(),
        port: 19132,
        file_path: "external_servers.txt".into(),
        line_number: 1,
    }]))
}

#[test]
fn cache_separates_locale_user_and_kind_and_bounds_entries_and_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let mut cache = Cache::default();
    let first = test_key(directory.path());
    let original = cache.entry(&first);
    let same = cache.entry(&first);
    assert!(Arc::ptr_eq(&original, &same));

    for index in 0..MAX_ENTRIES + 4 {
        let key = Key {
            locale: format!("locale-{index}"),
            user: Some(index.to_string()),
            ..first.clone()
        };
        cache.entry(&key);
    }
    assert_eq!(cache.entries.len(), MAX_ENTRIES);
    assert!(!cache.entries.contains_key(&first));

    // 字节上限同样按最久未使用淘汰。
    let retained = cache
        .entries
        .keys()
        .next()
        .cloned()
        .expect("cache should retain entries");
    cache
        .entries
        .get_mut(&retained)
        .expect("retained entry should exist")
        .bytes = MAX_BYTES + 1;
    cache.trim();
    assert!(!cache.entries.contains_key(&retained));
    assert!(
        cache
            .entries
            .values()
            .map(|entry| entry.bytes)
            .sum::<usize>()
            <= MAX_BYTES
    );
}

#[tokio::test]
async fn concurrent_requests_share_one_scan_and_the_same_allocation() {
    let _serial = serial();
    crate::tasks::runtime::initialize_app_runtime().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let key = test_key(directory.path());
    let scans = AtomicUsize::new(0);
    let scan = || async {
        scans.fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(30)).await;
        Ok(servers("cached"))
    };
    let (first, second) = tokio::join!(load(key.clone(), scan()), load(key.clone(), scan()));
    let Snapshot::Servers(first) = first.unwrap() else {
        panic!("expected servers")
    };
    let Snapshot::Servers(second) = second.unwrap() else {
        panic!("expected servers")
    };
    assert!(Arc::ptr_eq(&first, &second));
    let Snapshot::Servers(third) = load(key, scan()).await.unwrap() else {
        panic!("expected servers")
    };
    assert!(Arc::ptr_eq(&first, &third));
    assert_eq!(scans.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn invalidation_drops_published_and_in_flight_lists_and_errors_remain_retryable() {
    let _serial = serial();
    crate::tasks::runtime::initialize_app_runtime().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let key = test_key(directory.path());
    load(key.clone(), async { Ok(servers("before")) })
        .await
        .unwrap();
    assert!(
        CACHE.lock().unwrap().entries[&key]
            .entry
            .snapshot()
            .is_some()
    );

    invalidate();
    assert!(!CACHE.lock().unwrap().entries.contains_key(&key));

    // 扫描期间被失效的结果不会写回缓存。
    let in_flight = Key {
        kind: Kind::World,
        ..key.clone()
    };
    load(in_flight.clone(), async {
        invalidate();
        Ok(servers("in flight"))
    })
    .await
    .unwrap();
    assert!(!CACHE.lock().unwrap().entries.contains_key(&in_flight));

    let Snapshot::Servers(after) = load(key.clone(), async { Ok(servers("after")) })
        .await
        .unwrap()
    else {
        panic!("expected servers")
    };
    assert_eq!(after[0].name.as_ref(), "after");

    // 扫描失败不写缓存：同一个键的下一次请求会重新扫描。
    let failing = Key {
        kind: Kind::Statistics,
        ..key.clone()
    };
    assert!(
        load(failing.clone(), async { Err("read failed".into()) })
            .await
            .is_err()
    );
    let Snapshot::Servers(retried) = load(failing, async { Ok(servers("retried")) })
        .await
        .unwrap()
    else {
        panic!("expected servers")
    };
    assert_eq!(retried[0].name.as_ref(), "retried");
}

#[tokio::test]
async fn oversized_snapshots_are_returned_without_being_retained() {
    let _serial = serial();
    crate::tasks::runtime::initialize_app_runtime().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let key = test_key(directory.path());
    let large = servers(&"x".repeat(MAX_BYTES / 2));
    assert!(large.estimated_bytes() > MAX_BYTES);
    load(key.clone(), async { Ok(large) }).await.unwrap();
    assert!(
        CACHE.lock().unwrap().entries[&key]
            .entry
            .snapshot()
            .is_none()
    );
}
