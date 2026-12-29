use super::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::{TcpListener, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

/// Tests the real HTTP reader against ordinary static files. Unexpected routes
/// are observable: a client which silently fetches the rest of the catalog fails.
struct Fixture {
    origin: Origin,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Fixture {
    fn new(read: impl Fn(&str) -> Option<Vec<u8>> + Send + 'static) -> Self {
        Self::with_status(move |path| match read(path) {
            Some(body) => ("200 OK", body),
            None => ("404 Not Found", Vec::new()),
        })
    }
    fn with_status(read: impl Fn(&str) -> (&'static str, Vec<u8>) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let requests = Arc::new(Mutex::new(vec![]));
        let log = requests.clone();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                input.read_line(&mut first).unwrap();
                let Some(path) = first.split_ascii_whitespace().nth(1) else {
                    continue;
                };
                log.lock().unwrap().push(path.to_owned());
                let mut line = String::new();
                loop {
                    line.clear();
                    if input.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let (status, body) = read(path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        let mut origin = Origin::new(&format!("http://{address}"));
        origin.fixture_client = Some(reqwest::Client::builder().no_proxy().build().unwrap());
        Self {
            origin,
            requests,
            stop,
            worker: Some(worker),
        }
    }
    fn paths(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.origin.url.trim_start_matches("http://"));
        self.worker.take().unwrap().join().unwrap();
    }
}
fn key(locale: &str) -> Query {
    Query {
        size: 7,
        locale: locale.into(),
        ..Default::default()
    }
}
fn mock(n: usize) -> (String, BTreeMap<String, Value>) {
    let rev = "b".repeat(64);
    let r = format!("/v1/r/{rev}");
    let mut fs = BTreeMap::new();
    let ids: Vec<_> = (0..n).map(|i| format!("tool-{i:03}")).collect();
    let index = json!({"schema_version":1,"revision":rev,"total":n,"page_size":12,"locales":["zh-CN","en-US","zh-TW"]});
    fs.insert("/v1/index.json".into(), index);
    for (locale, desc) in [
        ("", "Tool"),
        ("/locales/zh-CN", "工具"),
        ("/locales/zh-TW", "工具說明"),
        ("/locales/en-US", "Tool"),
    ] {
        let prefix = format!("{r}{locale}");
        let records=ids.iter().map(|id|json!({
            "id":id,"name":id,"version":"1.0.0","description":desc,"publisher":"BMCBL","category":"worlds",
            "repository":"BMCBL/Tool","release_tag":"v1.0.0","status":"official"})).collect::<Vec<_>>();
        for (i, row) in records.iter().enumerate() {
            fs.insert(format!("{prefix}/items/{}.json", ids[i]), row.clone());
        }
        for (i, part) in records.chunks(12).enumerate() {
            fs.insert(
                format!("{prefix}/pages/downloads/{}.json", i + 1),
                json!({"total":n,"page":i+1,"items":part}),
            );
        }
    }
    let mut order = ids.clone();
    order.reverse();
    fs.insert(format!("{r}/orders/name.json"), json!(order));
    fs.insert(format!("{r}/filters/status/official.json"), json!(ids));
    fs.insert(
        format!("{r}/filters/category/worlds.json"),
        json!(&ids[0..n.min(9)]),
    );
    let digest = hex::encode(Sha256::digest("中日".as_bytes()));
    let postings = ids
        .iter()
        .take(7)
        .map(|id| json!([id, ["中日地图"]]))
        .collect::<Vec<_>>();
    fs.insert(
        format!("{r}/search/{digest}.json"),
        json!({"matches":postings[..4],"next":2}),
    );
    fs.insert(
        format!("{r}/search/{digest}.2.json"),
        json!({"matches":postings[4..],"next":null}),
    );
    (r, fs)
}
fn serve(fs: BTreeMap<String, Value>) -> Fixture {
    Fixture::new(move |p| fs.get(p).map(|value| serde_json::to_vec(value).unwrap()))
}

#[test]
fn locales_respect_script_and_region() {
    let langs = ["en-US", "zh-CN", "zh-TW", "fr-CA", "sr-Latn", "pt-BR"].map(str::to_owned);
    for (raw, want) in [
        ("ZH_hAnT-hK", "zh-TW"),
        ("zh-MO", "zh-TW"),
        ("zh-Hans-HK", "zh-CN"),
        ("zh-Hant-CN", "zh-TW"),
        ("zh-Hans-SG", "zh-CN"),
        ("en", "en-US"),
        ("fr", "fr-CA"),
        ("sr-Latn-RS", "sr-Latn"),
        ("pt", "pt-BR"),
    ] {
        assert_eq!(resolve_locale(raw, &langs), Some(want));
    }
    assert_eq!(resolve_locale("xx-YY", &langs), None);
    assert_eq!(resolve_locale("sr-Cyrl", &langs), None);
    assert_eq!(resolve_locale("../x", &langs), None);
}
#[tokio::test]
async fn five_hundred_projects_fetch_only_visible_pages_and_share_metadata_flights() {
    let (r, fs) = mock(500);
    let fixture = serve(fs);
    let q = key("zh-Hans");
    let previous = Catalog::default();
    let (a, b) = tokio::join!(
        fixture.origin.list(&q, &previous, false),
        fixture.origin.list(&q, &previous, false)
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!((a.total, a.plugins.len(), a.page), (500, 7, 0));
    assert_eq!(b.total, 500);
    assert!(a.plugins.iter().all(|p| p.description == "工具"));
    assert_eq!(
        fixture.paths(),
        [
            "/v1/index.json",
            &format!("{r}/locales/zh-CN/pages/downloads/1.json")
        ]
    );
    let q = Query { page: 1, ..q };
    let p = fixture.origin.list(&q, &a, false).await.unwrap();
    assert_eq!(p.plugins[0].id, "tool-007");
    assert_eq!(p.plugins[6].id, "tool-013");
    let p2 = fixture.origin.list(&q, &p, false).await.unwrap();
    assert!(Arc::ptr_eq(&p.plugins[0], &p2.plugins[0]));
    let last = fixture
        .origin
        .list(
            &Query {
                page: usize::MAX,
                ..q.clone()
            },
            &p,
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        (last.page, last.plugins.len(), last.plugins[0].id.as_str()),
        (71, 3, "tool-497")
    );
    let switched = fixture
        .origin
        .list(
            &Query {
                page: 0,
                locale: "en".into(),
                ..q.clone()
            },
            &p,
            false,
        )
        .await
        .unwrap();
    assert_eq!(switched.plugins[0].description, "Tool");
    assert_eq!(fixture.paths().len(), 5);
    assert!(
        !fixture
            .paths()
            .iter()
            .any(|p| p.contains("icon") || p.contains("/items/"))
    );
    assert_eq!(
        q.neighbors(500).iter().map(|q| q.page).collect::<Vec<_>>(),
        [0, 2]
    );
}
#[tokio::test]
async fn sorted_filtered_search_reads_only_intersection_and_handles_missing_shards() {
    let (r, fs) = mock(500);
    let fixture = serve(fs);
    let q = Query {
        size: 3,
        page: 1,
        locale: "zh-HK".into(),
        sort: Sort::Name,
        status: Some("official"),
        category: Some("worlds"),
        text: "中日地".into(),
    };
    let p = fixture
        .origin
        .list(&q, &Catalog::default(), false)
        .await
        .unwrap();
    assert_eq!(p.total, 7);
    assert_eq!(
        p.plugins.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["tool-003", "tool-002", "tool-001"]
    );
    assert!(p.plugins.iter().all(|p| p.description == "工具說明"));
    let paths = fixture.paths();
    assert_eq!(paths.iter().filter(|s| s.contains("/items/")).count(), 3);
    assert!(paths.contains(&format!("{r}/orders/name.json")));
    assert!(!paths.iter().any(|s| s.contains("/pages/")));
    let q = Query {
        text: "不存在".into(),
        ..q
    };
    let empty = fixture.origin.list(&q, &p, false).await.unwrap();
    assert_eq!((empty.total, empty.page), (0, 0));
    // A missing first shard isn't trusted until a fresh index and one retry.
    assert_eq!(fixture.paths().len(), paths.len() + 3);
    fixture.origin.list(&q, &p, false).await.unwrap();
    assert_eq!(fixture.paths().len(), paths.len() + 6);
}
#[tokio::test]
async fn missing_continuation_is_error_not_empty_and_oversize_rejected() {
    let (r, mut fs) = mock(500);
    let digest = hex::encode(Sha256::digest("中日".as_bytes()));
    fs.remove(&format!("{r}/search/{digest}.2.json"));
    fs.insert(
        format!("{r}/locales/zh-CN/pages/downloads/1.json"),
        json!("x".repeat(PAGE_BYTES)),
    );
    let fixture = serve(fs);
    let q = key("zh-CN");
    assert!(
        fixture
            .origin
            .list(&q, &Catalog::default(), false)
            .await
            .is_err()
    );
    assert!(
        fixture
            .origin
            .list(
                &Query {
                    text: "中日".into(),
                    sort: Sort::Name,
                    ..q
                },
                &Catalog::default(),
                false
            )
            .await
            .is_err()
    );
}
#[test]
fn query_identity_and_swr_invalidate_old_generation() {
    let q = key("zh-CN");
    let mut browser = Browser::default();
    let (g, cached) = browser.begin(&q, false).unwrap();
    assert!(cached.is_none());
    browser.remember(
        q.clone(),
        Catalog {
            total: 99,
            ..Default::default()
        },
    );
    assert!(browser.begin(&q, false).is_none());
    let other = Query {
        locale: "en-US".into(),
        ..q.clone()
    };
    let (new, cached) = browser.begin(&other, false).unwrap();
    assert!(cached.is_none());
    assert_ne!(g, new);
    assert_eq!(browser.begin(&q, false).unwrap().1.unwrap().total, 99);
}

#[tokio::test]
#[ignore = "Set BMCBL_REGISTRY_DIST to an actual static registry build"]
async fn published_tree_over_real_http() {
    let root = std::path::PathBuf::from(std::env::var_os("BMCBL_REGISTRY_DIST").unwrap());
    let fixture =
        Fixture::new(move |path| std::fs::read(root.join(path.strip_prefix('/').unwrap())).ok());
    let q = key("zh-CN");
    let p = fixture
        .origin
        .list(&q, &Catalog::default(), false)
        .await
        .unwrap();
    assert!(p.total >= 2);
    let w = p.plugins.iter().find(|p| p.id == "worldport").unwrap();
    assert!(w.description.contains("地图"));
    assert!(w.icon_url().is_some());
    let orig = w.description.clone();
    let en = fixture.origin.list(&key("en-US"), &p, false).await.unwrap();
    assert_ne!(
        en.plugins
            .iter()
            .find(|p| p.id == "worldport")
            .unwrap()
            .description,
        orig
    );
    let filtered = fixture
        .origin
        .list(
            &Query {
                text: "world".into(),
                status: Some("official"),
                category: Some("worlds"),
                sort: Sort::Name,
                ..q
            },
            &p,
            false,
        )
        .await
        .unwrap();
    assert!(filtered.plugins.iter().any(|p| p.id == "worldport"));
    assert!(
        !fixture
            .paths()
            .iter()
            .any(|p| p.ends_with(".png") || p.ends_with(".bmcblx"))
    );
}

fn switched_revision(
    n: usize,
) -> (
    String,
    String,
    BTreeMap<String, Value>,
    BTreeMap<String, Value>,
) {
    let (old_root, old) = mock(n);
    let next = "a".repeat(64);
    let next_root = format!("/v1/r/{next}");
    let mut newest: BTreeMap<_, _> = old
        .iter()
        .map(|(path, value)| (path.replace(&old_root, &next_root), value.clone()))
        .collect();
    newest.get_mut("/v1/index.json").unwrap()["revision"] = json!(next);
    (old_root, next_root, old, newest)
}

#[tokio::test]
async fn missing_first_search_shard_during_publication_restarts_original_query() {
    let (old_root, next_root, old, newest) = switched_revision(20);
    let old_prefix = old_root.clone();
    let idx_reads = std::cell::Cell::new(0);
    let fixture = Fixture::new(move |path| {
        if path == "/v1/index.json" {
            let previous = idx_reads.get();
            idx_reads.set(previous + 1);
            let index = if previous == 0 {
                &old[path]
            } else {
                &newest[path]
            };
            return Some(serde_json::to_vec(index).unwrap());
        }
        let row = if path.starts_with(&old_prefix) && path.contains("/search/") {
            None
        } else {
            old.get(path).or_else(|| newest.get(path))
        };
        row.map(|value| serde_json::to_vec(value).unwrap())
    });
    let q = Query {
        size: 3,
        page: 1,
        locale: "zh-HK".into(),
        sort: Sort::Name,
        category: Some("worlds"),
        status: Some("official"),
        text: "中日".into(),
    };
    let result = fixture
        .origin
        .list(&q, &Catalog::default(), false)
        .await
        .unwrap();
    assert_eq!(result.total, 7);
    assert_eq!(result.page, 1);
    assert!(
        result
            .plugins
            .iter()
            .all(|p| p.description == "工具說明" && next_root.ends_with(&p.revision))
    );
    let paths = fixture.paths();
    assert_eq!(
        paths
            .iter()
            .filter(|path| path.as_str() == "/v1/index.json")
            .count(),
        2
    );
    assert_eq!(
        paths.iter().filter(|path| path.contains("/items/")).count(),
        3
    );
    assert!(
        paths
            .iter()
            .any(|path| path.starts_with(&old_root) && path.contains("/search/"))
    );
    assert!(
        !paths
            .iter()
            .any(|path| path.starts_with(&old_root) && path.contains("/items/"))
    );
}

#[tokio::test]
async fn page_conflict_and_retired_detail_retry_once_and_do_not_keep_retrying() {
    let (old_root, next_root, old, mut newest) = switched_revision(20);
    let id = "tool-001";
    let old_path = format!("{old_root}/plugins/{id}.json");
    let new_path = format!("{next_root}/plugins/{id}.json");
    newest.insert(new_path.clone(), json!({"id":id,"version":"1.0.0"}));
    let prior = old_root.clone();
    let reads = std::cell::Cell::new(0);
    let fixture = Fixture::with_status(move |path| {
        if path == "/v1/index.json" {
            let first = reads.get() == 0;
            reads.set(reads.get() + 1);
            return (
                "200 OK",
                serde_json::to_vec(if first { &old[path] } else { &newest[path] }).unwrap(),
            );
        }
        if path.starts_with(&prior) && path.contains("/pages/") {
            return ("409 Conflict", vec![]);
        }
        newest
            .get(path)
            .map(|v| ("200 OK", serde_json::to_vec(v).unwrap()))
            .unwrap_or(("404 Not Found", vec![]))
    });
    let old_revision = old_root.rsplit('/').next().unwrap();
    let q = Query {
        page: 1,
        ..key("en-US")
    };
    let result = fixture
        .origin
        .list(&q, &Catalog::default(), false)
        .await
        .unwrap();
    assert_eq!(result.page, 1);
    assert_eq!(result.plugins[0].id, "tool-007");
    assert!(
        result
            .plugins
            .iter()
            .all(|p| next_root.ends_with(&p.revision))
    );
    let (data, revision) = fixture
        .origin
        .detail(id, old_revision)
        .await
        .map_err(Failure::message)
        .unwrap();
    assert!(next_root.ends_with(&revision));
    assert_eq!(serde_json::from_slice::<Value>(&data).unwrap()["id"], id);
    let paths = fixture.paths();
    assert!(paths.contains(&old_path) && paths.contains(&new_path));

    let (r, fs) = mock(20);
    let fixture = Fixture::with_status(move |path| {
        if path == "/v1/index.json" {
            ("200 OK", serde_json::to_vec(&fs[path]).unwrap())
        } else {
            ("409 Conflict", vec![])
        }
    });
    assert!(
        fixture
            .origin
            .list(&key("en-US"), &Catalog::default(), false)
            .await
            .is_err()
    );
    let paths = fixture.paths();
    let page = format!("{r}/locales/en-US/pages/downloads/1.json");
    assert_eq!(
        paths,
        [
            "/v1/index.json",
            page.as_str(),
            "/v1/index.json",
            page.as_str()
        ]
    );
}

#[tokio::test]
#[ignore = "Explicit opt-in to read the public production registry"]
async fn production_catalog_over_https() {
    let q = key("zh-CN");
    let origin = Origin::new(ORIGIN);
    let p = origin.list(&q, &Catalog::default(), true).await.unwrap();
    assert!(
        p.plugins
            .iter()
            .any(|p| p.id == "worldport" && p.description.contains("地图"))
    );
    assert!(p.plugins.iter().any(|p| p.id == "paperconnect"));
    assert!(p.plugins.iter().any(|p| p.id == "bedrock-l10n"));
    let q = Query {
        sort: Sort::Name,
        status: Some("official"),
        text: "bmcbl".into(),
        ..q
    };
    let p = origin.list(&q, &p, false).await.unwrap();
    assert!(p.plugins.iter().any(|p| p.id == "worldport"));
    let row = p.plugins.iter().find(|p| p.id == "worldport").unwrap();
    let (data, revision) = origin
        .detail(&row.id, &row.revision)
        .await
        .map_err(Failure::message)
        .unwrap();
    let detail: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(detail["id"], row.id);
    assert_eq!(detail["version"], row.version);
    assert!(valid_sha256(&revision));
}
