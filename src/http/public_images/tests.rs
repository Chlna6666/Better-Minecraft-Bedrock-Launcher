use super::*;
use std::{
    net::{SocketAddr, TcpListener, TcpStream},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nsynthetic-body";
const IMAGE_HEADERS: &str = "Content-Type: image/png\r\nCache-Control: max-age=300\r\nVary: Authorization, Accept-Encoding\r\n";

/// Ordinary local HTTP (or HTTP forward-proxy) fixture. No external traffic,
/// account infrastructure, credential material, or system proxy changes.
struct Fixture {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn new(serve: impl Fn(TcpStream, String, usize) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let serve = Arc::new(serve);
        let task_hits = hits.clone();
        let task_stop = stop.clone();
        let join = thread::spawn(move || {
            while !task_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let serve = serve.clone();
                        let task_hits = task_hits.clone();
                        thread::spawn(move || {
                            // Accepted Winsock streams may inherit the listener's
                            // nonblocking mode before the client has written its GET.
                            socket.set_nonblocking(false).unwrap();
                            socket
                                .set_read_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            let mut bytes = Vec::new();
                            let mut b = [0; 1];
                            while bytes.len() < 32768 {
                                if socket.read_exact(&mut b).is_err() {
                                    return;
                                }
                                bytes.push(b[0]);
                                if bytes.ends_with(b"\r\n\r\n") {
                                    break;
                                }
                            }
                            if !bytes.ends_with(b"\r\n\r\n") {
                                return;
                            }
                            let count = task_hits.fetch_add(1, Ordering::SeqCst);
                            let request = String::from_utf8_lossy(&bytes).to_string();
                            serve(socket, request, count);
                        });
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        });
        Self {
            addr,
            hits,
            stop,
            join: Some(join),
        }
    }
    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("http://{}/{path}", self.addr)).unwrap()
    }
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.join.take().unwrap().join().unwrap();
    }
}

fn respond(mut socket: TcpStream, status: &str, headers: &str, body: &[u8]) {
    use std::io::Write;
    let head = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    );
    let _ = socket.write_all(head.as_bytes());
    let _ = socket.write_all(body);
    let _ = socket.flush();
}

fn fixture_session(fallback: Option<&Fixture>) -> Session {
    // Fixture responses deliberately close their socket; isolate connection
    // admission from a stale idle socket race in the Windows test runner.
    let configured = Client::builder()
        .no_proxy()
        .http1_only()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    let alternate = fallback.map(|fixture| {
        Client::builder()
            .proxy(reqwest::Proxy::all(format!("http://{}", fixture.addr)).unwrap())
            .timeout(Duration::from_secs(2))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .unwrap()
    });
    let mut session = Session::with_clients(
        Policy {
            configured: ProxyConfig::default(),
            auto: alternate.is_some(),
            generation: 0,
        },
        configured,
        alternate,
    );
    session.attempt_timeout = Duration::from_secs(2);
    session
}

fn get(session: &Session, url: Url, cache: &Path) -> Result<ImageResponse> {
    session.fetch(
        url,
        Representation::Raster,
        cache,
        Instant::now() + Duration::from_secs(5),
        || true,
    )
}

#[test]
fn public_path_only_no_credentials() {
    let url = "https://raw.githubusercontent.com/fABsonSwitch/fABsPhysicsPro/v0.9.0/icon.png";
    let headers = header::HeaderMap::new();
    assert!(eligible_url(url, &headers).is_some());
    for invalid in [
        "https://raw.githubusercontent.com/a/b/c/icon.png?signature=synthetic",
        "https://user@raw.githubusercontent.com/a/b/c/icon.png",
        "https://raw.githubusercontent.com.evil.invalid/a/b/c/icon.png",
        "https://private-user-images.githubusercontent.com/a/b/c/icon.png",
        "https://raw.githubusercontent.com/a/b/c/config.json",
        "https://raw.githubusercontent.com/a/b/c/a%2Ficon.png",
        "http://raw.githubusercontent.com/a/b/c/icon.png",
        "https://raw.githubusercontent.com:444/a/b/c/icon.png",
    ] {
        assert!(eligible_url(invalid, &headers).is_none(), "{invalid}");
    }
    for name in [
        header::AUTHORIZATION,
        header::COOKIE,
        header::REFERER,
        header::PROXY_AUTHORIZATION,
    ] {
        let mut headers = headers.clone();
        headers.insert(name, header::HeaderValue::from_static("synthetic"));
        assert!(eligible_url(url, &headers).is_none());
    }
}

#[test]
fn fresh_cache_handles_anonymous_authorization_vary() {
    let server = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, PNG));
    let temp = tempfile::tempdir().unwrap();
    for _ in 0..2 {
        let session = fixture_session(None);
        let response = get(&session, server.url("icon.png"), temp.path()).unwrap();
        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(response.bytes, PNG);
    }
    assert_eq!(server.hits(), 1);
}

#[test]
fn expired_cache_revalidates_and_304_refreshes_freshness() {
    let server = Fixture::new(|socket, request, count| {
        if count == 0 {
            respond(
                socket,
                "200 OK",
                "Content-Type: image/png\r\nCache-Control: max-age=0\r\nETag: \"abc\"\r\nVary: Authorization, Accept-Encoding\r\n",
                PNG,
            );
        } else {
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("if-none-match: \"abc\"")
            );
            respond(
                socket,
                "304 Not Modified",
                "Cache-Control: max-age=300\r\n",
                b"",
            );
        }
    });
    let temp = tempfile::tempdir().unwrap();
    let session = fixture_session(None);
    for _ in 0..3 {
        assert_eq!(
            get(&session, server.url("icon.png"), temp.path())
                .unwrap()
                .bytes,
            PNG
        );
    }
    assert_eq!(server.hits(), 2);
}

#[test]
fn private_or_unknown_cache_rules_never_persist() {
    for headers in [
        "Content-Type: image/png\r\nCache-Control: private, max-age=300\r\n",
        "Content-Type: image/png\r\nCache-Control: no-store, max-age=300\r\n",
        "Content-Type: image/png\r\nCache-Control: no-cache, max-age=300\r\n",
        "Content-Type: image/png\r\nCache-Control: max-age=300\r\nSet-Cookie: synthetic=value\r\n",
        "Content-Type: image/png\r\nCache-Control: max-age=300\r\nVary: Cookie\r\n",
        "Content-Type: image/png\r\nCache-Control: max-age=300\r\nVary: *\r\n",
        "Content-Type: image/png\r\n",
    ] {
        let server = Fixture::new(move |socket, _, _| respond(socket, "200 OK", headers, PNG));
        let temp = tempfile::tempdir().unwrap();
        let session = fixture_session(None);
        for _ in 0..2 {
            assert!(get(&session, server.url("icon.png"), temp.path()).is_ok());
        }
        assert_eq!(server.hits(), 2, "{headers}");
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}

#[test]
fn age_reduces_remaining_cache_lifetime() {
    let response = ImageResponse {
        status: StatusCode::OK,
        headers: [
            (
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("image/png"),
            ),
            (
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("max-age=300"),
            ),
            (header::AGE, header::HeaderValue::from_static("299")),
            (
                header::ETAG,
                header::HeaderValue::from_static("\"synthetic\""),
            ),
        ]
        .into_iter()
        .collect(),
        bytes: PNG.to_vec(),
    };
    let entry = cache::Entry::from_response(&response).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("cache.image");
    cache::write(&path, &entry);
    // Allow the one-second remainder to expire.
    thread::sleep(Duration::from_millis(1100));
    assert!(!cache::read(&path, Representation::Raster).unwrap().fresh());
}

#[test]
fn timeout_falls_back_once_and_remembers_working_route() {
    let origin = Fixture::new(|socket, _, _| {
        thread::sleep(Duration::from_secs(4));
        respond(socket, "200 OK", IMAGE_HEADERS, PNG);
    });
    let proxy = Fixture::new(|socket, request, _| {
        assert!(request.starts_with("GET http://"));
        respond(socket, "200 OK", IMAGE_HEADERS, PNG);
    });
    let temp = tempfile::tempdir().unwrap();
    let session = fixture_session(Some(&proxy));
    for path in ["first.png", "second.png"] {
        assert_eq!(
            get(&session, origin.url(path), temp.path()).unwrap().bytes,
            PNG
        );
    }
    assert_eq!((origin.hits(), proxy.hits()), (1, 2));
}

#[test]
fn strict_mode_does_not_try_an_alternate_and_circuit_cools_down() {
    let origin = Fixture::new(|socket, _, _| {
        thread::sleep(Duration::from_secs(4));
        respond(socket, "200 OK", IMAGE_HEADERS, PNG);
    });
    let temp = tempfile::tempdir().unwrap();
    let session = fixture_session(None);
    for path in ["a.png", "b.png", "c.png"] {
        assert!(get(&session, origin.url(path), temp.path()).is_err());
    }
    assert_eq!(origin.hits(), 2);
    let now = Instant::now();
    let mut state = lock(&session.health);
    assert_eq!(state.select(false, now), None);
    let later = now + CIRCUIT_COOLDOWN;
    assert_eq!(state.select(false, later), Some(Route::Configured));
    assert_eq!(state.select(false, later), None);
    state.finish(Route::Configured, Outcome::Reachable(true), later);
    assert_eq!(state.select(false, later), Some(Route::Configured));
}

#[test]
fn explicit_http_errors_do_not_switch_route() {
    let proxy = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, PNG));
    for (status, code) in [
        ("401 Unauthorized", 401),
        ("403 Forbidden", 403),
        ("404 Not Found", 404),
        ("503 Service Unavailable", 503),
        ("302 Found", 302),
    ] {
        let origin = Fixture::new(move |socket, _, _| {
            respond(
                socket,
                status,
                "Location: http://unexpected.invalid/\r\n",
                b"",
            )
        });
        let temp = tempfile::tempdir().unwrap();
        let session = fixture_session(Some(&proxy));
        assert_eq!(
            get(&session, origin.url("icon.png"), temp.path())
                .unwrap()
                .status
                .as_u16(),
            code
        );
        assert_eq!(origin.hits(), 1);
    }
    assert_eq!(proxy.hits(), 0);
}

#[test]
fn retry_after_blocks_origin_without_switching() {
    let origin = Fixture::new(|socket, _, _| {
        respond(socket, "429 Too Many Requests", "Retry-After: 60\r\n", b"")
    });
    let proxy = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, PNG));
    let temp = tempfile::tempdir().unwrap();
    let session = fixture_session(Some(&proxy));
    assert_eq!(
        get(&session, origin.url("a.png"), temp.path())
            .unwrap()
            .status
            .as_u16(),
        429
    );
    assert!(get(&session, origin.url("b.png"), temp.path()).is_err());
    assert_eq!((origin.hits(), proxy.hits()), (1, 0));
}

#[test]
fn duplicate_images_coalesce_and_per_origin_concurrency_is_bounded() {
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let active_copy = active.clone();
    let max_copy = maximum.clone();
    let server = Fixture::new(move |socket, _, _| {
        let count = active_copy.fetch_add(1, Ordering::SeqCst) + 1;
        max_copy.fetch_max(count, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(60));
        active_copy.fetch_sub(1, Ordering::SeqCst);
        respond(socket, "200 OK", IMAGE_HEADERS, PNG);
    });
    let temp = tempfile::tempdir().unwrap();
    let session = fixture_session(None);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                assert!(get(&session, server.url("same.png"), temp.path()).is_ok());
            });
        }
    });
    assert_eq!(server.hits(), 1);
    thread::scope(|scope| {
        for index in 0..12 {
            let server = &server;
            let session = &session;
            let directory = temp.path();
            scope.spawn(move || {
                get(session, server.url(&format!("{index}.png")), directory).unwrap();
            });
        }
    });
    assert_eq!(server.hits(), 13);
    assert!(maximum.load(Ordering::SeqCst) <= HOST_CONCURRENCY);
}

#[test]
fn revoking_the_auto_mode_prevents_pending_fallback() {
    let origin = Fixture::new(|socket, _, _| {
        thread::sleep(Duration::from_secs(4));
        respond(socket, "200 OK", IMAGE_HEADERS, PNG);
    });
    let proxy = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, PNG));
    let temp = tempfile::tempdir().unwrap();
    let session = fixture_session(Some(&proxy));
    let reads = AtomicUsize::new(0);
    assert!(
        session
            .fetch(
                origin.url("icon.png"),
                Representation::Raster,
                temp.path(),
                Instant::now() + Duration::from_secs(5),
                || reads.fetch_add(1, Ordering::SeqCst) < 2
            )
            .is_err()
    );
    assert_eq!((origin.hits(), proxy.hits()), (1, 0));
}

#[cfg(windows)]
#[test]
fn winsock_reset_falls_back_to_the_authorized_proxy_once() {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn setsockopt(s: usize, level: i32, optname: i32, value: *const u8, len: i32) -> i32;
    }
    let origin = Fixture::new(|socket, _, _| {
        // SO_LINGER zero makes closing the test socket emit a TCP reset.
        let linger = [1u16, 0u16];
        assert_eq!(
            unsafe {
                setsockopt(
                    socket.as_raw_socket() as usize,
                    0xffff,
                    0x0080,
                    linger.as_ptr().cast(),
                    4,
                )
            },
            0
        );
        drop(socket);
    });
    let proxy = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, PNG));
    let temp = tempfile::tempdir().unwrap();
    let session = fixture_session(Some(&proxy));
    assert_eq!(
        get(&session, origin.url("icon.png"), temp.path())
            .unwrap()
            .bytes,
        PNG
    );
    assert_eq!((origin.hits(), proxy.hits()), (1, 1));
}

#[test]
fn manual_proxy_uses_only_that_proxy_and_never_the_origin_directly() {
    let origin = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, PNG));
    let proxy = Fixture::new(|socket, request, _| {
        assert!(request.starts_with("GET http://"));
        respond(socket, "200 OK", IMAGE_HEADERS, PNG);
    });
    let temp = tempfile::tempdir().unwrap();
    let policy = Policy {
        configured: ProxyConfig {
            proxy_type: ProxyType::Http,
            http_proxy_url: format!("http://{}", proxy.addr),
            ..Default::default()
        },
        auto: false,
        generation: 1,
    };
    let session = Session::new(policy).unwrap();
    assert!(session.fallback.is_none());
    assert_eq!(
        get(&session, origin.url("manual.png"), temp.path())
            .unwrap()
            .bytes,
        PNG
    );
    assert_eq!((origin.hits(), proxy.hits()), (0, 1));
}

#[test]
fn rate_limit_survives_replacing_route_session_and_pool() {
    let origin = Fixture::new(|socket, _, _| {
        respond(socket, "429 Too Many Requests", "Retry-After: 60\r\n", b"")
    });
    let temp = tempfile::tempdir().unwrap();
    let previous = fixture_session(None);
    assert_eq!(
        get(&previous, origin.url("a.png"), temp.path())
            .unwrap()
            .status,
        StatusCode::TOO_MANY_REQUESTS
    );
    let mut replacement = fixture_session(None);
    replacement.retry_after = previous.retry_after.clone();
    assert!(get(&replacement, origin.url("b.png"), temp.path()).is_err());
    assert_eq!(origin.hits(), 1);
}

#[test]
fn unknown_tls_protocol_failure_does_not_switch_routes() {
    use std::io::Write;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let join = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut hello = [0; 4096];
        let _ = socket.read(&mut hello);
        let _ = socket.write_all(b"not a TLS handshake");
    });
    let proxy = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, PNG));
    let temp = tempfile::tempdir().unwrap();
    let session = fixture_session(Some(&proxy));
    assert!(
        get(
            &session,
            Url::parse(&format!("https://{address}/icon.png")).unwrap(),
            temp.path()
        )
        .is_err()
    );
    join.join().unwrap();
    assert_eq!(proxy.hits(), 0);
}

#[test]
fn expired_budget_does_not_open_a_connection() {
    let origin = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, PNG));
    let temp = tempfile::tempdir().unwrap();
    let session = fixture_session(None);
    assert!(
        session
            .fetch(
                origin.url("icon.png"),
                Representation::Raster,
                temp.path(),
                Instant::now(),
                || true
            )
            .is_err()
    );
    assert_eq!(origin.hits(), 0);
}

const ICON: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x64, 0x62, 0xfe,
    0x0f, 0x00, 0x01, 0x14, 0x01, 0x06, 0xd6, 0xb9, 0xa6, 0x45, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn get_icon(session: &Session, url: Url, cache: &Path) -> Result<ImageResponse> {
    session.fetch(
        url,
        Representation::RegistryIcon,
        cache,
        Instant::now() + Duration::from_secs(5),
        || true,
    )
}

#[test]
fn registry_asset_uses_only_canonical_anonymous_raw_get() {
    let url = "https://raw.githubusercontent.com/BMCBL/WorldPort/v0.0.16/plugin/assets/icon.png";
    let uri = registry_icon_uri(url).unwrap();
    // Round-trip through the same http::Request builder used by GPUI's image GET.
    let request = gpui::http_client::Request::get(&uri).body(()).unwrap();
    assert_eq!(request.uri().to_string(), uri);
    let headers = request.headers().clone();
    let get = request.method().clone();
    assert_eq!(
        registry_icon_request(&uri, &get, &headers, true)
            .unwrap()
            .unwrap()
            .as_str(),
        url
    );
    for value in [
        "https://raw.githubusercontent.com/a/b/v0/../icon.png",
        "https://raw.githubusercontent.com/a/b/v0/%2e%2e/icon.png",
        "https://raw.githubusercontent.com/a/b/v0//icon.png",
        "https://raw.githubusercontent.com/a/b/v0/icon.png?token=test",
        "https://raw.githubusercontent.com/a/b/v0/icon.png#fragment",
        "https://raw.githubusercontent.com/b/v0/icon.png",
        "https://raw.githubusercontent.com/a/b/v0/icon.svg",
        "https://user@raw.githubusercontent.com/a/b/v0/icon.png",
        "http://raw.githubusercontent.com/a/b/v0/icon.png",
        "https://example.invalid/a/b/v0/icon.png",
    ] {
        assert!(registry_icon_uri(value).is_none(), "{value}");
    }
    assert!(
        registry_icon_request(
            "bmcbl-registry-icon://127.0.0.1/example.png",
            &get,
            &headers,
            true
        )
        .unwrap()
        .is_err()
    );
    assert!(
        registry_icon_request(&uri, &reqwest::Method::POST, &headers, true)
            .unwrap()
            .is_err()
    );
    assert!(
        registry_icon_request(&uri, &get, &headers, false)
            .unwrap()
            .is_err()
    );
    for key in [
        header::COOKIE,
        header::AUTHORIZATION,
        header::REFERER,
        header::PROXY_AUTHORIZATION,
    ] {
        let mut headers = headers.clone();
        headers.insert(key, header::HeaderValue::from_static("fixture"));
        assert!(
            registry_icon_request(&uri, &get, &headers, true)
                .unwrap()
                .is_err()
        );
    }
}

#[test]
fn registry_icon_is_bounded_and_static() {
    assert!(registry_icon::valid("image/png", ICON));
    assert!(!registry_icon::valid("text/plain", ICON));
    assert!(!registry_icon::valid("image/png", PNG));
    for (offset, value) in [(16, 0u32), (16, 257), (20, u32::MAX)] {
        let mut b = ICON.to_vec();
        b[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        assert!(!registry_icon::valid("image/png", &b));
    }
    for chunk in [b"acTL", b"fcTL", b"fdAT", b"zTXt", b"iTXt", b"iCCP"] {
        let mut b = ICON.to_vec();
        b[37..41].copy_from_slice(chunk);
        assert!(!registry_icon::valid("image/png", &b));
    }
    assert!(!registry_icon::valid("image/png", &ICON[..ICON.len() - 1]));
    assert!(!registry_icon::valid("image/png", &[0; 65537]));
}

#[test]
fn registry_icon_keeps_the_positive_cache_separate_and_bounded() {
    let server = Fixture::new(|socket, request, _| {
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
        assert!(!request.to_ascii_lowercase().contains("cookie:"));
        respond(socket, "200 OK", IMAGE_HEADERS, ICON)
    });
    let temp = tempfile::tempdir().unwrap();
    let url = server.url("icon.png");
    let session = fixture_session(None);
    assert_eq!(get(&session, url.clone(), temp.path()).unwrap().bytes, ICON);
    for _ in 0..2 {
        assert_eq!(
            get_icon(&session, url.clone(), temp.path()).unwrap().bytes,
            ICON
        );
    }
    assert_eq!(server.hits(), 2);
    // A prior general-raster cache entry cannot smuggle invalid data into
    // the stricter asset cache, even with an otherwise fresh expiry.
    let general = cache::path(temp.path(), &url);
    let strict = cache::path(&temp.path().join("registry-icons"), &url);
    let mut bad = std::fs::read(&general).unwrap();
    let hdr = 4 + u32::from_le_bytes(bad[..4].try_into().unwrap()) as usize;
    bad[hdr + 16..hdr + 20].copy_from_slice(&500u32.to_be_bytes());
    std::fs::write(strict, bad).unwrap();
    assert_eq!(get_icon(&session, url, temp.path()).unwrap().bytes, ICON);
    assert_eq!(server.hits(), 3);
}

#[test]
fn bad_registry_icons_leave_a_short_bounded_failure_not_a_payload_or_redirect() {
    let redirect_target =
        Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, ICON));
    for (status, headers, bytes) in [
        (
            "302 Found",
            format!("Location: {}\r\n", redirect_target.url("never")),
            Vec::new(),
        ),
        (
            "200 OK",
            "Content-Type: text/plain\r\n".into(),
            ICON.to_vec(),
        ),
        ("200 OK", IMAGE_HEADERS.into(), PNG.to_vec()),
        ("200 OK", IMAGE_HEADERS.into(), vec![0; 65537]),
        ("206 Partial Content", IMAGE_HEADERS.into(), ICON.to_vec()),
        ("404 Not Found", String::new(), Vec::new()),
    ] {
        let server = Fixture::new(move |socket, _, _| respond(socket, status, &headers, &bytes));
        let temp = tempfile::tempdir().unwrap();
        let session = fixture_session(None);
        let url = server.url("icon.png");
        thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| assert!(get_icon(&session, url.clone(), temp.path()).is_err()));
            }
        });
        assert_eq!(server.hits(), 1);
        assert!(!cache::path(&temp.path().join("registry-icons"), &url).exists());
        lock(&session.icon_failures).insert(
            url.clone(),
            IconFailure {
                until: Instant::now() - Duration::from_secs(1),
                recover_at: None,
            },
        );
        assert!(get_icon(&session, url, temp.path()).is_err());
        assert_eq!(server.hits(), 2);
    }
    assert_eq!(redirect_target.hits(), 0);
}

fn stall_body(mut socket: TcpStream, status: &str) {
    use std::io::Write as _;
    // Send valid headers and a partial body, while keeping this connection
    // alive. request.send() succeeds; only reading the response times out.
    let head = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{IMAGE_HEADERS}\r\n",
        ICON.len()
    );
    let _ = socket.write_all(head.as_bytes());
    let _ = socket.write_all(&ICON[..12]);
    let _ = socket.flush();
    thread::sleep(Duration::from_secs(2));
}

#[test]
fn registry_icon_body_timeout_retries_once_on_configured_route() {
    let origin = Fixture::new(|socket, _, count| {
        if count == 0 {
            stall_body(socket, "200 OK");
        } else {
            respond(socket, "200 OK", IMAGE_HEADERS, ICON);
        }
    });
    let temp = tempfile::tempdir().unwrap();
    let mut session = fixture_session(None);
    session.attempt_timeout = Duration::from_millis(400);
    let url = origin.url("icon.png");
    for _ in 0..2 {
        assert_eq!(
            get_icon(&session, url.clone(), temp.path()).unwrap().bytes,
            ICON
        );
    }
    assert_eq!(origin.hits(), 2);
    assert!(lock(&session.icon_failures).is_empty());
    let health = lock(&session.health);
    assert_eq!(health.routes[Route::Configured.index()].failures, 0);
}

#[test]
fn registry_icon_body_timeout_can_use_opted_in_fallback() {
    let origin = Fixture::new(|socket, _, _| stall_body(socket, "200 OK"));
    let proxy = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, ICON));
    let temp = tempfile::tempdir().unwrap();
    let mut session = fixture_session(Some(&proxy));
    session.attempt_timeout = Duration::from_millis(400);
    for path in ["first.png", "second.png"] {
        assert_eq!(
            get_icon(&session, origin.url(path), temp.path())
                .unwrap()
                .bytes,
            ICON
        );
    }
    assert_eq!((origin.hits(), proxy.hits()), (1, 2));
    assert_eq!(
        lock(&session.health).routes[Route::Configured.index()].failures,
        1
    );
}

#[test]
fn registry_icon_body_failure_cooldown_recovers_without_stale_partial_bytes() {
    let origin = Fixture::new(|socket, _, count| {
        if count < 2 {
            stall_body(socket, "200 OK");
        } else {
            respond(socket, "200 OK", IMAGE_HEADERS, ICON);
        }
    });
    let temp = tempfile::tempdir().unwrap();
    let mut session = fixture_session(None);
    session.attempt_timeout = Duration::from_millis(400);
    let url = origin.url("icon.png");
    for _ in 0..2 {
        let error = get_icon(&session, url.clone(), temp.path()).err().unwrap();
        let retry = error
            .downcast_ref::<RegistryIconRetry>()
            .expect("typed transport retry");
        assert!(retry.delay() <= CIRCUIT_COOLDOWN);
        assert!(retry.delay() > Duration::from_secs(40));
    }
    assert_eq!(origin.hits(), 2);
    assert!(!cache::path(&temp.path().join("registry-icons"), &url).exists());
    {
        let health = lock(&session.health);
        assert_eq!(health.routes[Route::Configured.index()].failures, 2);
        assert!(
            health.routes[Route::Configured.index()]
                .cooldown_until
                .is_some()
        );
    }
    // Advance just the protected failure deadlines without a real 45s wait.
    lock(&session.health).routes[Route::Configured.index()].cooldown_until = Some(Instant::now());
    lock(&session.icon_failures).insert(
        url.clone(),
        IconFailure {
            until: Instant::now() - Duration::from_secs(1),
            recover_at: None,
        },
    );
    assert_eq!(get_icon(&session, url, temp.path()).unwrap().bytes, ICON);
    assert_eq!(origin.hits(), 3);
}

#[test]
fn status_error_body_timeout_does_not_switch_routes() {
    let origin = Fixture::new(|socket, _, _| stall_body(socket, "401 Unauthorized"));
    let proxy = Fixture::new(|socket, _, _| respond(socket, "200 OK", IMAGE_HEADERS, ICON));
    let temp = tempfile::tempdir().unwrap();
    let mut session = fixture_session(Some(&proxy));
    session.attempt_timeout = Duration::from_millis(400);
    assert!(get(&session, origin.url("icon.png"), temp.path()).is_err());
    assert_eq!((origin.hits(), proxy.hits()), (1, 0));
    let error = get_icon(&session, origin.url("icon.png"), temp.path())
        .err()
        .unwrap();
    assert!(error.downcast_ref::<RegistryIconRetry>().is_none());
    assert_eq!((origin.hits(), proxy.hits()), (2, 0));
    assert_eq!(
        lock(&session.health).routes[Route::Configured.index()].failures,
        0
    );
}
