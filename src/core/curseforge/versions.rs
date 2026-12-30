use super::{
    CurseForgeClient, FetchError, GAME_ID, auth_cache_tag, cache, mirror_in_cooldown,
    mirror_mark_unhealthy, version_compare,
};
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer};
use url::Url;

// The Bedrock games/78022/version-types endpoint publishes this as "Game".
// Java (432) has separate game, Java-runtime, loader and shader version types.
const BEDROCK_GAME_VERSION_TYPE: i32 = 73249;

#[derive(Deserialize)]
struct Response {
    data: Vec<Group>,
}

#[derive(Deserialize)]
struct Group {
    #[serde(rename = "type")]
    type_id: i32,
    versions: Vec<Version>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Version {
    // The documented v1 endpoint supplies the exact gameVersion query strings.
    Name(String),
    // Same-origin v2 compatibility for sources that expose detailed IDs only.
    Detailed { name: String },
}

struct Catalog(Vec<String>);

impl<'de> Deserialize<'de> for Catalog {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let response = Response::deserialize(deserializer)?;
        let mut versions = response
            .data
            .into_iter()
            .filter(|group| group.type_id == BEDROCK_GAME_VERSION_TYPE)
            .flat_map(|group| group.versions)
            .map(|version| match version {
                Version::Name(name) | Version::Detailed { name } => name,
            })
            .filter(|name| {
                !name.trim().is_empty()
                    && name == name.trim()
                    && !name.chars().any(char::is_control)
            })
            .collect::<Vec<_>>();
        // Empty or mismatched responses are not working catalogs. Reject
        // before caching them instead of silently disabling filtering for 12h.
        if versions.is_empty() {
            return Err(serde::de::Error::custom("no Bedrock game-version entries"));
        }
        versions.sort();
        versions.dedup();
        versions.sort_by(|a, b| version_compare(b, a).then_with(|| b.cmp(a)));
        Ok(Self(versions))
    }
}

pub(super) fn is_catalog_url(url: &Url) -> bool {
    let mut segments = url.path_segments().into_iter().flatten().rev();
    segments.next() == Some("versions")
        && segments.next().and_then(|id| id.parse::<i32>().ok()) == Some(GAME_ID)
        && segments.next() == Some("games")
}

struct Route {
    url: Url,
    mirror: bool,
    api: &'static str,
}

impl Route {
    fn cache_key(&self, client: &CurseForgeClient) -> String {
        format!(
            "{}#auth={:016x}",
            self.url,
            auth_cache_tag(client.credential_for(&self.url))
        )
    }
    fn label(&self) -> String {
        format!("{} {}", self.url.host_str().unwrap_or("API"), self.api)
    }
}

fn unsupported(error: &FetchError) -> bool {
    error.invalid_response
        || matches!(
            error.status,
            Some(StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED)
        )
}

/// v1 is the lightweight documented list; v2 is a same-origin compatibility route.
/// Auto alone adds official candidates, keeping every endpoint and credential
/// cache identity separate. Pinned sources are never replaced.
fn routes(client: &CurseForgeClient) -> Result<Vec<Route>, String> {
    let primary = Url::parse(&format!("{}/games/{GAME_ID}/versions", client.base_v1))
        .map_err(|error| error.to_string())?;
    let detail = Url::parse(&format!("{}/games/{GAME_ID}/versions", client.base_v2))
        .map_err(|error| error.to_string())?;
    let fallback = client
        .official_fallback_url(&primary)
        .zip(client.official_fallback_url(&detail));
    let mut routes = vec![
        Route {
            url: primary,
            mirror: fallback.is_some(),
            api: "v1",
        },
        Route {
            url: detail,
            mirror: fallback.is_some(),
            api: "v2",
        },
    ];
    if let Some((official, detail)) = fallback {
        routes.extend([
            Route {
                url: official,
                mirror: false,
                api: "v1",
            },
            Route {
                url: detail,
                mirror: false,
                api: "v2",
            },
        ]);
    }
    Ok(routes)
}

async fn cached_route<'a>(client: &CurseForgeClient, routes: &'a [Route]) -> Option<&'a Route> {
    // Re-use successful v2/fallback routes without repeating a known 404.
    // Prefer fresh data at any authorized endpoint to stale data.
    for stale in [false, true] {
        for route in routes {
            let policy = cache::policy_for(&route.url);
            let age = if stale {
                policy.stale_for
            } else {
                policy.fresh_for
            };
            let key = route.cache_key(client);
            if let Some(body) = cache::load(&key, age).await {
                if serde_json::from_slice::<Catalog>(&body).is_ok() {
                    return Some(route);
                }
                cache::invalidate(&key).await;
            }
        }
    }
    None
}

impl CurseForgeClient {
    /// Publish an already-known catalog synchronously without disk access or
    /// inventing versions from a partial results page.
    pub(crate) fn cached_game_versions(&self) -> Option<Vec<String>> {
        let routes = routes(self).ok()?;
        for stale in [false, true] {
            for route in &routes {
                let policy = cache::policy_for(&route.url);
                let age = if stale {
                    policy.stale_for
                } else {
                    policy.fresh_for
                };
                if let Some(body) = cache::load_memory(&route.cache_key(self), age)
                    && let Ok(catalog) = serde_json::from_slice::<Catalog>(&body)
                {
                    return Some(catalog.0);
                }
            }
        }
        None
    }

    pub async fn fetch_game_versions(&self) -> Result<Vec<String>, String> {
        let routes = routes(self)?;
        // request_one handles stale-while-revalidate on the selected actual origin.
        let cached = cached_route(self, &routes).await;
        let mut errors = Vec::new();
        if let Some(route) = cached {
            match self
                .request_one::<Catalog>(route.url.clone(), route.mirror)
                .await
            {
                Ok(catalog) => return Ok(catalog.0),
                Err(error) => errors.push(format!("{}: {}", route.label(), error.message)),
            }
        }

        // A transport/auth/server failure isn't a missing version route. Don't
        // issue another equivalent request against that origin. Only unsupported
        // v1 routes probe v2; each endpoint is attempted at most once.
        for group in routes.chunks(2) {
            if group[0].mirror && mirror_in_cooldown() {
                continue;
            }
            let mut fallback = true;
            for route in group {
                if cached.is_some_and(|previous| previous.url == route.url) {
                    continue;
                }
                let result = self
                    .request_one::<Catalog>(route.url.clone(), route.mirror)
                    .await;
                match result {
                    Ok(catalog) => return Ok(catalog.0),
                    Err(error) => {
                        let can_try_detail = unsupported(&error);
                        fallback = error.fallback_allowed || can_try_detail;
                        errors.push(format!("{}: {}", route.label(), error.message));
                        // A route-local 404 or bad schema is not proof that
                        // mirror search and category endpoints are broken.
                        if route.mirror && error.mirror_health_failure && !can_try_detail {
                            mirror_mark_unhealthy();
                        }
                        if !can_try_detail {
                            break;
                        }
                    }
                }
            }
            if !fallback {
                break;
            }
        }
        Err(if errors.is_empty() {
            "CurseForge version catalog temporarily unavailable".into()
        } else {
            errors.join("; ")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::settings::CurseForgeSource;
    use std::{sync::Arc, time::Duration};

    const V1: &str = r#"{"data":[{"type":73249,"versions":["1.21.10","26.70","1.21.2","26.70"]},{"type":3,"versions":["65.1.11"]},{"type":2,"versions":["Java 25"]}]}"#;
    const V2: &str = r#"{"data":[{"type":73249,"versions":[{"id":17558,"slug":"26-70","name":"26.70"},{"id":14406,"slug":"1-21-10","name":"1.21.10"}]}]}"#;

    #[test]
    fn versions_are_real_query_names_deduplicated_numeric_and_bedrock_only() {
        let parsed: Catalog = serde_json::from_str(V1).unwrap();
        assert_eq!(parsed.0, ["26.70", "1.21.10", "1.21.2"]);
        let parsed: Catalog = serde_json::from_str(V2).unwrap();
        assert_eq!(parsed.0, ["26.70", "1.21.10"]);
        for wrong in [
            r#"{"data":[]}"#,
            r#"{"data":[{"type":1,"versions":["26.4"]}]}"#,
            r#"{"data":[{"type":73249,"versions":[]}]}"#,
            r#"{"data":[{"type":73249,"versions":[" "]}]}"#,
            r#"{"data":[{"type":73249,"versions":[{"slug":"26-70"}]}]}"#,
        ] {
            assert!(serde_json::from_str::<Catalog>(wrong).is_err());
        }
    }

    #[test]
    fn candidate_routes_respect_explicit_source_and_game_id() {
        for source in [
            CurseForgeSource::Custom,
            CurseForgeSource::Official,
            CurseForgeSource::MirrorOnly,
            CurseForgeSource::Auto,
        ] {
            let client = CurseForgeClient::from_source(
                source,
                "https://fixture-catalog.invalid/custom",
                String::new(),
            )
            .unwrap();
            let routes = routes(&client).unwrap();
            assert_eq!(
                routes.len(),
                if source == CurseForgeSource::Auto {
                    4
                } else {
                    2
                }
            );
            assert!(routes.iter().all(|route| is_catalog_url(&route.url)));
            assert!(routes[0].url.path().ends_with("/v1/games/78022/versions"));
            assert!(routes[1].url.path().ends_with("/v2/games/78022/versions"));
            if source == CurseForgeSource::Custom {
                assert!(
                    routes
                        .iter()
                        .all(|route| route.url.host_str() == Some("fixture-catalog.invalid"))
                );
            }
        }
        let client =
            CurseForgeClient::from_source(CurseForgeSource::Auto, "", "local-personal-key".into())
                .unwrap();
        assert_eq!(routes(&client).unwrap().len(), 2);
    }

    #[test]
    fn catalog_cache_is_source_credential_api_and_age_scoped() {
        let client = CurseForgeClient::from_source(
            CurseForgeSource::Custom,
            "https://fixture-catalog-cache.invalid",
            "first-key".into(),
        )
        .unwrap();
        let route = &routes(&client).unwrap()[1];
        let key = route.cache_key(&client);
        assert!(client.cached_game_versions().is_none());
        cache::seed_memory(key.clone(), Arc::from(V2.as_bytes()), Duration::ZERO);
        assert_eq!(client.cached_game_versions().unwrap(), ["26.70", "1.21.10"]);
        let other = CurseForgeClient::from_source(
            CurseForgeSource::Custom,
            "https://fixture-catalog-cache.invalid",
            "second-key".into(),
        )
        .unwrap();
        assert!(other.cached_game_versions().is_none());
        cache::seed_memory(
            key.clone(),
            Arc::from(V2.as_bytes()),
            Duration::from_secs(24 * 60 * 60),
        );
        assert_eq!(client.cached_game_versions().unwrap(), ["26.70", "1.21.10"]);
        cache::seed_memory(
            key,
            Arc::from(V2.as_bytes()),
            Duration::from_secs(8 * 24 * 60 * 60),
        );
        assert!(client.cached_game_versions().is_none());
    }

    // Integration tests explicitly opt in and use an isolated APPDATA (Windows)
    // or XDG_DATA_HOME/XDG_CACHE_HOME (Linux), not the running launcher's cache.
    #[tokio::test]
    #[ignore = "requires isolated fixture profile"]
    async fn pinned_catalog_missing_v1_uses_v2_once_then_filters_and_pages() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        assert_eq!(std::env::var("BMCBL_CF_ISOLATED_QA").as_deref(), Ok("1"));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = received.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                    let mut byte = [0];
                    if stream.read(&mut byte).await.unwrap() == 0 {
                        break;
                    }
                    request.extend(byte);
                }
                let request = String::from_utf8(request).unwrap();
                let path = request
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                captured.lock().unwrap().push(path.clone());
                let (status, body) = if path.ends_with("/v1/games/78022/versions") {
                    ("404 Not Found", "{}")
                } else if path.ends_with("/v2/games/78022/versions") {
                    ("200 OK", V2)
                } else if path.starts_with("/custom/v1/mods/search?") {
                    (
                        "200 OK",
                        r#"{"data":[],"pagination":{"resultCount":0,"totalCount":0}}"#,
                    )
                } else {
                    ("404 Not Found", "{}")
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let base = format!("http://{address}/custom");
        let client =
            CurseForgeClient::from_source(CurseForgeSource::Custom, &base, String::new()).unwrap();
        let versions = client.fetch_game_versions().await.unwrap();
        assert_eq!(versions, ["26.70", "1.21.10"]);
        assert_eq!(client.fetch_game_versions().await.unwrap(), versions);
        let _ = client
            .search_mods(crate::core::curseforge::SearchModsQuery {
                game_version: Some(versions[0].clone()),
                page_size: Some(6),
                index: Some(18),
                ..Default::default()
            })
            .await
            .unwrap();
        server.abort();
        let paths = received.lock().unwrap();
        assert_eq!(paths.len(), 3);
        assert_eq!(paths[0], "/custom/v1/games/78022/versions");
        assert_eq!(paths[1], "/custom/v2/games/78022/versions");
        let query = Url::parse(&format!("http://localhost{}", paths[2])).unwrap();
        let pairs = query
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(pairs.get("gameId").map(|v| v.as_ref()), Some("78022"));
        assert_eq!(pairs.get("gameVersion").map(|v| v.as_ref()), Some("26.70"));
        assert_eq!(pairs.get("index").map(|v| v.as_ref()), Some("18"));
        assert_eq!(pairs.get("pageSize").map(|v| v.as_ref()), Some("6"));
    }

    #[tokio::test]
    #[ignore = "requires isolated fixture profile and live official network"]
    async fn live_official_bedrock_catalog_filters_two_pages() {
        assert_eq!(std::env::var("BMCBL_CF_ISOLATED_QA").as_deref(), Ok("1"));
        let client =
            CurseForgeClient::from_source(CurseForgeSource::Official, "", String::new()).unwrap();
        let versions = client.fetch_game_versions().await.unwrap();
        assert!(versions.contains(&"26.70".into()));
        assert!(versions.len() > 50);
        for page in [0, 3] {
            let response = client
                .search_mods(crate::core::curseforge::SearchModsQuery {
                    game_version: Some("26.70".into()),
                    page_size: Some(6),
                    index: Some(page * 6),
                    sort_field: Some(2),
                    sort_order: Some("desc".into()),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(response.data.len(), 6);
            assert!(
                response
                    .data
                    .iter()
                    .all(|project| project.matches_bedrock_catalog(None, None, "26.70"))
            );
            assert!(
                response
                    .pagination
                    .and_then(|metadata| metadata.total_count)
                    .is_some_and(|total| total > 24)
            );
        }
    }
}
