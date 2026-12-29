//! Public image transport only. Anonymous GitHub Raw raster resources have a
//! separate request budget, connection pools, and HTTP cache. No global proxy
//! settings are changed, and no arbitrary URLs or credentials are routed here.
mod cache;
mod registry_icon;

pub(super) use registry_icon::uri as registry_icon_uri;

use crate::config::settings::{self, ProxyConfig, ProxyType};
use anyhow::{Context as _, Result};
use reqwest::{StatusCode, Url, blocking::Client, header};
use std::{
    collections::HashMap,
    io::{self, Read as _},
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak},
    time::{Duration, Instant},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(7);
pub(super) const TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
const SESSION_TTL: Duration = Duration::from_secs(300);
const ROUTE_TTL: Duration = Duration::from_secs(120);
const CIRCUIT_COOLDOWN: Duration = Duration::from_secs(45);
const HOST_CONCURRENCY: usize = 4;
const MAX_BYTES: u64 = 8 * 1024 * 1024;

pub(super) struct ImageResponse {
    pub status: StatusCode,
    pub headers: header::HeaderMap,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Representation {
    Raster,
    RegistryIcon,
}

impl Representation {
    fn max_bytes(self) -> u64 {
        match self {
            Self::Raster => MAX_BYTES,
            Self::RegistryIcon => registry_icon::MAX_BYTES,
        }
    }
}

pub(super) fn registry_icon_request(
    uri: &str,
    method: &reqwest::Method,
    headers: &header::HeaderMap,
    empty_body: bool,
) -> Option<Result<Url>> {
    if !uri
        .split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("bmcbl-registry-icon"))
    {
        return None;
    }
    // A malformed tagged source must never fall through to arbitrary HTTP.
    Some(
        (method == reqwest::Method::GET && empty_body && anonymous_headers(headers))
            .then(|| registry_icon::remote_url(uri))
            .flatten()
            .context("invalid registry icon request"),
    )
}

fn anonymous_headers(headers: &header::HeaderMap) -> bool {
    headers
        .iter()
        .all(|(name, value)| *name == header::USER_AGENT && value.as_bytes() == b"BMCBL")
}

/// Only unsigned, explicitly public GitHub Raw raster paths are eligible.
/// Query strings and private/unknown hosts remain on the configured client.
pub(super) fn eligible_url(url: &str, headers: &header::HeaderMap) -> Option<Url> {
    if !anonymous_headers(headers) {
        return None;
    }
    let url = Url::parse(url).ok()?;
    let path = url.path().to_ascii_lowercase();
    let valid = url.scheme() == "https"
        && url.host_str() == Some("raw.githubusercontent.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url
            .path_segments()
            .is_some_and(|segments| segments.count() >= 4)
        && !path.contains('%')
        && [".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico"]
            .iter()
            .any(|extension| path.ends_with(extension));
    valid.then_some(url)
}

#[derive(Clone, PartialEq, Eq)]
struct Policy {
    configured: ProxyConfig,
    auto: bool,
    generation: u64,
}

impl Policy {
    fn read() -> Result<Self> {
        let (configured, enabled, generation) = settings::read_public_image_proxy()?;
        let auto = enabled && configured.proxy_type == ProxyType::None;
        Ok(Self {
            configured,
            auto,
            generation,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    Configured,
    SystemFallback,
}
impl Route {
    fn other(self) -> Self {
        match self {
            Self::Configured => Self::SystemFallback,
            Self::SystemFallback => Self::Configured,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Configured => 0,
            Self::SystemFallback => 1,
        }
    }
}

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// A small deadline-aware admission gate. A dropped Permit always releases
/// its slot, including on early return or unwind.
struct Gate {
    active: Mutex<usize>,
    changed: Condvar,
    limit: usize,
}
impl Gate {
    fn new(limit: usize) -> Self {
        Self {
            active: Mutex::new(0),
            changed: Condvar::new(),
            limit,
        }
    }

    fn acquire(&self, deadline: Instant) -> Result<Permit<'_>> {
        let mut active = lock(&self.active);
        loop {
            let remaining = remaining(deadline)?;
            if *active < self.limit {
                *active += 1;
                return Ok(Permit(self));
            }
            active = self
                .changed
                .wait_timeout(active, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}
struct Permit<'a>(&'a Gate);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *lock(&self.0.active) -= 1;
        self.0.changed.notify_one();
    }
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .context("public image request budget exhausted")
}

#[derive(Default)]
struct RouteHealth {
    failures: u8,
    cooldown_until: Option<Instant>,
    probing: bool,
}
#[derive(Default)]
struct Health {
    routes: [RouteHealth; 2],
    preferred: Option<(Route, Instant)>,
}
impl Health {
    fn admit(&mut self, route: Route, now: Instant) -> bool {
        let state = &mut self.routes[route.index()];
        if let Some(until) = state.cooldown_until {
            if now < until || state.probing {
                return false;
            }
            // One half-open trial after the circuit cooldown.
            state.probing = true;
        }
        true
    }

    fn select(&mut self, fallback: bool, now: Instant) -> Option<Route> {
        let first = self
            .preferred
            .filter(|(_, until)| now < *until)
            .map_or(Route::Configured, |(route, _)| route);
        if (first == Route::Configured || fallback) && self.admit(first, now) {
            return Some(first);
        }
        if fallback && self.admit(first.other(), now) {
            return Some(first.other());
        }
        None
    }

    fn finish(&mut self, route: Route, outcome: Outcome, now: Instant) {
        let state = &mut self.routes[route.index()];
        state.probing = false;
        match outcome {
            Outcome::Reachable(success) => {
                *state = RouteHealth::default();
                if success {
                    self.preferred = Some((route, now + ROUTE_TTL));
                }
            }
            Outcome::Transient => {
                state.failures = state.failures.saturating_add(1);
                if state.failures >= 2 || state.cooldown_until.is_some() {
                    state.cooldown_until = Some(now + CIRCUIT_COOLDOWN);
                }
                if self
                    .preferred
                    .is_some_and(|(preferred, _)| preferred == route)
                {
                    self.preferred = None;
                }
            }
            // TLS/security/protocol failures do not justify selecting a
            // different route. Keep an existing circuit state conservative.
            Outcome::Other => {}
        }
    }
}

#[derive(Default)]
struct RateLimit(Mutex<Option<Instant>>);
impl RateLimit {
    fn blocked(&self) -> bool {
        lock(&self.0).is_some_and(|until| Instant::now() < until)
    }
    fn pause(&self, delay: Duration) {
        let now = Instant::now();
        let until = now
            .checked_add(delay)
            .unwrap_or(now + Duration::from_secs(86400 * 365 * 100));
        let mut current = lock(&self.0);
        *current = Some(current.map_or(until, |previous| previous.max(until)));
    }
}
#[derive(Clone, Copy)]
enum Outcome {
    Reachable(bool),
    Transient,
    Other,
}

#[derive(Clone, Copy)]
struct IconFailure {
    until: Instant,
    recover_at: Option<Instant>,
}

#[derive(Debug)]
pub(super) struct RegistryIconRetry(Instant);

impl std::fmt::Display for RegistryIconRetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("registry icon transport failed")
    }
}

impl RegistryIconRetry {
    pub(super) fn delay(&self) -> Duration {
        self.0.saturating_duration_since(Instant::now())
    }
}

struct Session {
    policy: Policy,
    created: Instant,
    attempt_timeout: Duration,
    configured: Client,
    fallback: Option<Client>,
    // The allowlist currently contains a single origin. Keeping all routes
    // and health in this session prevents mixing different proxy settings.
    health: Mutex<Health>,
    retry_after: Arc<RateLimit>,
    network: Gate,
    pending: Mutex<HashMap<String, Weak<Gate>>>,
    icon_failures: Mutex<HashMap<Url, IconFailure>>,
}
static SESSION: Mutex<Option<Arc<Session>>> = Mutex::new(None);

fn client(configured: &ProxyConfig, system_fallback: bool) -> Result<Client> {
    let mut builder = Client::builder()
        .gzip(true)
        .deflate(true)
        .zstd(true)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TOTAL_TIMEOUT)
        .pool_max_idle_per_host(HOST_CONCURRENCY)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(60))
        .http2_adaptive_window(true)
        .user_agent("BMCBL")
        // No redirect to a different origin, TLS downgrade, or implicit
        // internal protocol retries beyond this layer's two-attempt budget.
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
    if !system_fallback {
        builder = match configured.proxy_type {
            ProxyType::None => builder.no_proxy(),
            ProxyType::System => builder,
            ProxyType::Http | ProxyType::Socks5 => {
                let (value, scheme) = if configured.proxy_type == ProxyType::Http {
                    (&configured.http_proxy_url, "http")
                } else {
                    (&configured.socks_proxy_url, "socks5")
                };
                let value = value.trim();
                anyhow::ensure!(!value.is_empty(), "public image proxy is not configured");
                let address = if value.contains("://") {
                    value.to_owned()
                } else {
                    format!("{scheme}://{value}")
                };
                let proxy = reqwest::Proxy::all(&address)
                    .map_err(|_| anyhow::anyhow!("invalid configured public image proxy"))?;
                builder.proxy(proxy)
            }
        }
    }
    builder
        .build()
        .map_err(|_| anyhow::anyhow!("could not build public image client"))
}

impl Session {
    fn new(policy: Policy) -> Result<Self> {
        let configured = client(&policy.configured, false)?;
        let fallback = policy
            .auto
            .then(|| client(&policy.configured, true))
            .transpose()?;
        Ok(Self::with_clients(policy, configured, fallback))
    }

    fn with_clients(policy: Policy, configured: Client, fallback: Option<Client>) -> Self {
        Self {
            policy,
            created: Instant::now(),
            attempt_timeout: ATTEMPT_TIMEOUT,
            configured,
            fallback,
            health: Mutex::new(Health::default()),
            retry_after: Arc::new(RateLimit::default()),
            network: Gate::new(HOST_CONCURRENCY),
            pending: Mutex::new(HashMap::new()),
            icon_failures: Mutex::default(),
        }
    }

    fn coalesce(&self, url: &Url) -> Arc<Gate> {
        let mut pending = lock(&self.pending);
        pending.retain(|_, gate| gate.strong_count() != 0);
        let key = url.as_str();
        if let Some(gate) = pending.get(key).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(Gate::new(1));
        pending.insert(key.to_owned(), Arc::downgrade(&gate));
        gate
    }

    fn route_client(&self, route: Route) -> &Client {
        match route {
            Route::Configured => &self.configured,
            Route::SystemFallback => self.fallback.as_ref().expect("admitted fallback route"),
        }
    }

    /// A transport failure during headers or body shares the same two-attempt
    /// budget and route health. Only anonymous, replayable GETs reach this layer.
    fn retry_route(
        &self,
        route: Route,
        attempt: usize,
        error: &(dyn std::error::Error + 'static),
        deadline: Instant,
        policy_current: &impl Fn() -> bool,
    ) -> Option<Route> {
        let retry = transport_retry(error);
        let mut state = lock(&self.health);
        let now = Instant::now();
        state.finish(
            route,
            if retry == Retry::AlternateAllowed {
                Outcome::Transient
            } else {
                Outcome::Other
            },
            now,
        );
        if attempt != 0
            || retry == Retry::Never
            || !policy_current()
            || self.retry_after.blocked()
            || remaining(deadline).is_err()
        {
            return None;
        }
        if retry == Retry::AlternateAllowed
            && self.fallback.is_some()
            && state.admit(route.other(), now)
        {
            return Some(route.other());
        }
        // Strict modes may repeat once on the same route, never implicitly
        // select a different proxy.
        state.admit(route, now).then_some(route)
    }

    fn fetch(
        &self,
        url: Url,
        representation: Representation,
        cache_directory: &Path,
        deadline: Instant,
        policy_current: impl Fn() -> bool,
    ) -> Result<ImageResponse> {
        let key_gate = self.coalesce(&url);
        let _key = key_gate.acquire(deadline)?;
        if representation == Representation::RegistryIcon
            && let Some(failure) = lock(&self.icon_failures).get(&url).copied()
            && Instant::now() < failure.until
        {
            let error = anyhow::anyhow!("registry icon is temporarily unavailable");
            return Err(match failure.recover_at {
                Some(when) => error.context(RegistryIconRetry(when)),
                None => error,
            });
        }
        let result = self.fetch_admitted(
            &url,
            representation,
            cache_directory,
            deadline,
            policy_current,
        );
        if representation == Representation::RegistryIcon
            && let Err(error) = &result
        {
            // Only in-memory, per-URL, bounded and short-lived. The gate above
            // makes concurrent consumers see the first failure, not issue N GETs.
            let now = Instant::now();
            let mut failures = lock(&self.icon_failures);
            failures.retain(|_, failure| now < failure.recover_at.unwrap_or(failure.until));
            if failures.len() >= 256
                && let Some(oldest) = failures
                    .iter()
                    .min_by_key(|(_, failure)| failure.until)
                    .map(|(key, _)| key.clone())
            {
                failures.remove(&oldest);
            }
            // Respect both per-resource backoff and route circuit recovery.
            // Invalid PNGs/statuses/certificate errors do not get a visible retry.
            let recover_at =
                (transport_retry(error.as_ref()) != Retry::Never).then_some(now + CIRCUIT_COOLDOWN);
            failures.insert(
                url,
                IconFailure {
                    until: now + Duration::from_secs(30),
                    recover_at,
                },
            );
            if let Some(when) = recover_at {
                return result.context(RegistryIconRetry(when));
            }
        } else if representation == Representation::RegistryIcon {
            lock(&self.icon_failures).remove(&url);
        }
        result
    }

    fn fetch_admitted(
        &self,
        url: &Url,
        representation: Representation,
        cache_directory: &Path,
        deadline: Instant,
        policy_current: impl Fn() -> bool,
    ) -> Result<ImageResponse> {
        let path = match representation {
            Representation::Raster => cache::path(cache_directory, url),
            Representation::RegistryIcon => {
                cache::path(&cache_directory.join("registry-icons"), url)
            }
        };
        let mut cached = cache::read(&path, representation);
        if cached.as_ref().is_some_and(cache::Entry::fresh) {
            return Ok(cached.take().expect("fresh entry").response());
        }
        let _network = self.network.acquire(deadline)?;
        anyhow::ensure!(policy_current(), "public image route settings changed");
        anyhow::ensure!(
            !self.retry_after.blocked(),
            "public image origin requested a retry delay"
        );
        let mut route = lock(&self.health)
            .select(self.fallback.is_some(), Instant::now())
            .context("public image origin is temporarily unavailable")?;
        for attempt in 0..2 {
            // Explicit proxy modes never receive a fallback. An opt-in
            // fallback is used only after a timeout/reset on this public GET.
            let timeout = match remaining(deadline) {
                Ok(remaining) if policy_current() && !self.retry_after.blocked() => {
                    remaining.min(self.attempt_timeout)
                }
                _ => {
                    lock(&self.health).finish(route, Outcome::Other, Instant::now());
                    anyhow::bail!("public image request cancelled or budget exhausted");
                }
            };
            let mut request = self.route_client(route).get(url.clone()).timeout(timeout);
            if let Some(entry) = &cached {
                request = entry.conditional_request(request);
            }
            match request.send() {
                Ok(response) => {
                    let status = response.status();
                    let headers = response.headers().clone();
                    // Headers alone are not proof that the route can deliver
                    // a successful image. Leave half-open probes and failure
                    // counters intact until the body has completed.
                    if status != StatusCode::OK {
                        lock(&self.health).finish(route, Outcome::Reachable(false), Instant::now());
                    }
                    let retry_after = headers.get(header::RETRY_AFTER).and_then(parse_retry_after);
                    if status == StatusCode::TOO_MANY_REQUESTS {
                        self.retry_after
                            .pause(retry_after.unwrap_or(Duration::from_secs(30)));
                    } else if status == StatusCode::SERVICE_UNAVAILABLE {
                        if let Some(delay) = retry_after {
                            self.retry_after.pause(delay);
                        }
                    }
                    if status == StatusCode::NOT_MODIFIED {
                        let mut entry = cached.take().context("unsolicited public image 304")?;
                        if !entry.revalidate(&headers) {
                            cache::remove(&path);
                            anyhow::bail!("public image cache validation rejected");
                        }
                        cache::write(&path, &entry);
                        lock(&self.health).finish(route, Outcome::Reachable(true), Instant::now());
                        return Ok(entry.response());
                    }
                    if representation == Representation::RegistryIcon {
                        anyhow::ensure!(
                            status == StatusCode::OK,
                            "registry icon returned HTTP {status}"
                        );
                    }
                    // Error status is returned to the asset loader without
                    // route switching; bounded error bodies are sufficient.
                    let limit = if status == StatusCode::OK {
                        representation.max_bytes()
                    } else {
                        4096
                    };
                    if status == StatusCode::OK
                        && response.content_length().is_some_and(|len| len > limit)
                    {
                        lock(&self.health).finish(route, Outcome::Reachable(false), Instant::now());
                        anyhow::bail!("public image exceeds size limit");
                    }
                    let mut bytes = Vec::new();
                    if let Err(error) = response.take(limit + 1).read_to_end(&mut bytes) {
                        // Reqwest wraps body timeouts/resets in io::Error.
                        // Never retry a known HTTP error or redirect merely
                        // because reading its diagnostic body failed.
                        if status == StatusCode::OK
                            && let Some(next) =
                                self.retry_route(route, attempt, &error, deadline, &policy_current)
                        {
                            route = next;
                            continue;
                        }
                        return Err(error.into());
                    }
                    lock(&self.health).finish(route, Outcome::Reachable(false), Instant::now());
                    anyhow::ensure!(
                        bytes.len() as u64 <= limit,
                        "public image response exceeds size limit"
                    );
                    if representation == Representation::RegistryIcon {
                        anyhow::ensure!(
                            registry_icon::valid_response(&headers, &bytes),
                            "invalid registry PNG"
                        );
                    }
                    let response = ImageResponse {
                        status,
                        headers,
                        bytes,
                    };
                    if status.is_success() {
                        lock(&self.health).finish(route, Outcome::Reachable(true), Instant::now());
                    }
                    if let Some(entry) = cache::Entry::from_response(&response) {
                        cache::write(&path, &entry);
                    } else if status == StatusCode::OK || status.is_client_error() {
                        cache::remove(&path);
                    }
                    return Ok(response);
                }
                Err(error) => {
                    if let Some(next) =
                        self.retry_route(route, attempt, &error, deadline, &policy_current)
                    {
                        route = next;
                        continue;
                    }
                    return Err(error.into());
                }
            }
        }
        unreachable!("two-attempt public image transport")
    }
}

fn parse_retry_after(value: &header::HeaderValue) -> Option<Duration> {
    let value = value.to_str().ok()?;
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some((date.timestamp() - chrono::Utc::now().timestamp()).max(0) as u64).map(Duration::from_secs)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Retry {
    Never,
    SameRoute,
    AlternateAllowed,
}

/// Never interpret a status response, invalid certificate, or general TLS
/// protocol failure as a signal to try a different route. A local software
/// abort may repeat on the same route, but must not trip an alternate-route
/// circuit or lead an Auto request to change proxy.
fn transport_retry(error: &(dyn std::error::Error + 'static)) -> Retry {
    let mut timeout_or_reset = false;
    let mut local_abort = false;
    let mut source = Some(error);
    while let Some(cause) = source {
        let description = cause.to_string().to_ascii_lowercase();
        if [
            "certificate",
            "证书",
            "憑證",
            "証明書",
            "인증서",
            "unknownissuer",
            "unknown issuer",
            "invalid peer",
            "tls alert",
            "ssl error",
            "tls handshake",
            "unexpected eof during handshake",
            "invalid certificate",
            "authentication",
            "access denied",
            "forbidden",
        ]
        .iter()
        .any(|marker| description.contains(marker))
        {
            return Retry::Never;
        }
        if let Some(error) = cause.downcast_ref::<reqwest::Error>() {
            timeout_or_reset |= error.is_timeout();
        }
        if let Some(error) = cause.downcast_ref::<io::Error>() {
            if error.kind() == io::ErrorKind::PermissionDenied
                || (cfg!(windows)
                    && error.raw_os_error().is_some_and(|code| {
                        // Windows certificate-chain and SSPI security HRESULTs.
                        matches!((code as u32) & 0xffff_ff00, 0x800b0100 | 0x80090300)
                    }))
            {
                return Retry::Never;
            }
            timeout_or_reset |= matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset
            );
            local_abort |= error.kind() == io::ErrorKind::ConnectionAborted;
            // io::Error::source may delegate past its direct wrapped error;
            // inspect it too so reqwest's private timeout kind stays visible.
            if let Some(inner) = error.get_ref() {
                source = Some(inner);
                continue;
            }
        }
        source = cause.source();
    }
    if local_abort {
        Retry::SameRoute
    } else if timeout_or_reset {
        Retry::AlternateAllowed
    } else {
        Retry::Never
    }
}

pub(super) fn fetch(
    url: Url,
    representation: Representation,
    deadline: Instant,
) -> Result<ImageResponse> {
    remaining(deadline)?;
    let policy = Policy::read()?;
    let session = {
        let mut slot = lock(&SESSION);
        if let Some(session) = slot.as_ref()
            && session.policy == policy
            && session.created.elapsed() < SESSION_TTL
        {
            session.clone()
        } else {
            let mut new_session = Session::new(policy.clone())?;
            // Origin Retry-After survives pool refreshes and proxy changes.
            if let Some(previous) = slot.as_ref() {
                new_session.retry_after = previous.retry_after.clone();
            }
            let session = Arc::new(new_session);
            *slot = Some(session.clone());
            session
        }
    };
    let directory = crate::utils::file_ops::cache_subdir("catalog-images-v2");
    session.fetch(url, representation, &directory, deadline, || {
        Policy::read().is_ok_and(|current| current == policy)
    })
}

#[cfg(test)]
mod tests;
