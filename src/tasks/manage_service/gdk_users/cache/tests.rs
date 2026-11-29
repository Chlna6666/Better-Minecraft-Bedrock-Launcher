use std::fs;
use std::path::Path;
use std::time::Duration;

use super::*;
use crate::tasks::manage_service::gdk_users::tests::write_file;

#[test]
fn cache_reuses_paths_and_evicts_the_least_recently_used_root() {
    let mut cache = Cache::default();
    for index in 0..MAX_CACHED_ROOTS {
        cache.entry(PathBuf::from(format!("root-{index}")));
    }
    let first = cache.entry(PathBuf::from("root-0"));
    let same = cache.entry(PathBuf::from("root-0"));
    assert!(Arc::ptr_eq(&first, &same));
    // 固定顺序，避免依赖平台时钟精度：root-0 最新，root-1 最旧。
    let accessed = Instant::now();
    for (path, (_, time)) in &mut cache.entries {
        let index = path
            .to_string_lossy()
            .trim_start_matches("root-")
            .parse::<u64>()
            .unwrap_or(0);
        *time = accessed
            + if index == 0 {
                Duration::from_secs(1_000)
            } else {
                Duration::from_secs(index)
            };
    }

    cache.entry(PathBuf::from("root-new"));

    assert_eq!(cache.entries.len(), MAX_CACHED_ROOTS);
    assert!(cache.entries.contains_key(Path::new("root-0")));
    assert!(cache.entries.contains_key(Path::new("root-new")));
    assert!(!cache.entries.contains_key(Path::new("root-1")));
}

#[tokio::test]
async fn explicit_invalidation_forces_a_rescan_and_warm_hits_do_not() {
    crate::tasks::runtime::initialize_app_runtime().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let users = directory.path().join("Users");
    let modified = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    write_file(
        &users.join("100/settings/account.json"),
        b"current",
        modified,
    );
    let entry = Entry::default();
    entry.read(users.clone()).await.unwrap();
    entry.read(users.clone()).await.unwrap();
    assert_eq!(entry.scans.load(Ordering::Relaxed), 1);

    // 没有监听：新增用户不会自己出现在缓存里。
    write_file(
        &users.join("200/settings/account.json"),
        b"new",
        modified + Duration::from_secs(60),
    );
    entry.read(users.clone()).await.unwrap();
    assert_eq!(entry.scans.load(Ordering::Relaxed), 1);

    entry.invalidate();
    let users = entry.read(users).await.unwrap();

    assert_eq!(entry.scans.load(Ordering::Relaxed), 2);
    assert_eq!(users.len(), 2);
}

#[tokio::test]
async fn missing_root_is_cached_until_the_next_invalidation() {
    crate::tasks::runtime::initialize_app_runtime().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let users = directory.path().join("missing/Users");
    let entry = Entry::default();

    assert!(entry.read(users.clone()).await.unwrap().is_empty());
    fs::create_dir_all(users.join("100")).unwrap();
    assert!(entry.read(users.clone()).await.unwrap().is_empty());
    assert_eq!(entry.scans.load(Ordering::Relaxed), 1);

    entry.invalidate();
    let users = entry.read(users).await.unwrap();
    assert_eq!(users[0].folder_name, "100");
}

#[tokio::test]
async fn concurrent_requests_and_warm_hits_share_one_scan() {
    crate::tasks::runtime::initialize_app_runtime().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let users = directory.path().join("Users");
    for user in 0..4 {
        let settings = users.join(user.to_string()).join("settings");
        fs::create_dir_all(&settings).unwrap();
        for file in 0..256 {
            fs::write(settings.join(format!("{file}.json")), b"fixture").unwrap();
        }
    }
    let entry = Entry::default();
    let cold_started = Instant::now();
    let (first, second) = tokio::join!(entry.read(users.clone()), entry.read(users.clone()));
    let cold_elapsed = cold_started.elapsed();
    assert_eq!(first.unwrap().len(), 4);
    assert_eq!(second.unwrap().len(), 4);
    let warm_started = Instant::now();
    assert_eq!(entry.read(users).await.unwrap().len(), 4);
    let warm_elapsed = warm_started.elapsed();

    assert_eq!(entry.scans.load(Ordering::Relaxed), 1);
    println!(
        "GDK cache fixture: users=4 files=1024 cold_ms={:.3} warm_ms={:.3} scans=1",
        cold_elapsed.as_secs_f64() * 1000.0,
        warm_elapsed.as_secs_f64() * 1000.0
    );
}
