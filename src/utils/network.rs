use crate::http::proxy::clients::blocking_client;
use reqwest::Url;
use serde::Serialize;
use std::time::{Duration, Instant};

pub fn measure_response_latency(url: String) -> Result<u64, String> {
    let client = blocking_client().map_err(|e| e.to_string())?;

    let start = Instant::now();

    let _response = client
        .head(&url)
        .timeout(Duration::from_secs(5))
        .send()
        .map_err(|e| e.to_string())?;

    Ok(start.elapsed().as_millis() as u64)
}

#[derive(Debug, Clone, Serialize)]
pub struct CdnProbeResult {
    pub base: String,
    pub url: String,
    pub latency_ms: Option<u64>,
    pub sample_ms: u64,
    pub error: Option<String>,
}

pub fn probe_gdk_asset_cdns(
    nodes: impl Iterator<Item = (&'static str, Url)>,
) -> Result<Vec<CdnProbeResult>, String> {
    let client = crate::http::proxy::clients::download_client().map_err(|e| e.to_string())?;
    Ok(crate::tasks::runtime::app_runtime()?.block_on(probe_nodes(&client, nodes)))
}

pub(crate) async fn probe_nodes(
    client: &reqwest::Client,
    nodes: impl Iterator<Item = (&'static str, Url)>,
) -> Vec<CdnProbeResult> {
    use futures::future::join_all;
    // A HEAD error (including 405) does not determine GET availability.
    let mut nodes = join_all(nodes.map(|(base, url)| async move {
        let start = Instant::now();
        let response = client
            .head(url.clone())
            .timeout(Duration::from_secs(2))
            .send()
            .await;
        let latency = response.ok().map(|_| start.elapsed().as_millis() as u64);
        (base, url, latency)
    }))
    .await;
    nodes.sort_by_key(|node| node.2.unwrap_or(u64::MAX));
    let mut results = join_all(nodes.into_iter().map(|(base, url, latency)| async move {
        let start = Instant::now();
        let error = sample_package(client, &url).await.err();
        let sample_ms = start.elapsed().as_millis() as u64;
        CdnProbeResult {
            base: base.into(),
            url: url.into(),
            latency_ms: error.is_none().then_some(latency.unwrap_or(sample_ms)),
            sample_ms,
            error,
        }
    }))
    .await;
    results.sort_by_key(|node| node.latency_ms.map_or(u64::MAX, |ms| ms + node.sample_ms));
    results
}

async fn sample_package(client: &reqwest::Client, url: &Url) -> Result<(), String> {
    use reqwest::header::{CONTENT_RANGE, RANGE};
    const SIZE: usize = 65536;
    let mut response = crate::http::download::apply_request_headers(client.get(url.clone()))
        .header(RANGE, format!("bytes=0-{}", SIZE - 1))
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(format!("HTTP {}", response.status()));
    }
    crate::http::download::validate_response(url.as_str(), &response).map_err(|e| e.to_string())?;
    let total = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes 0-65535/"))
        .and_then(|v| v.parse::<u64>().ok());
    if total.unwrap_or_default() < SIZE as u64 {
        return Err("Invalid Content-Range".into());
    }
    let mut received = 0;
    while received < SIZE {
        let chunk = response
            .chunk()
            .await
            .map_err(|e| e.without_url().to_string())?
            .ok_or("Incomplete sample")?;
        received += chunk.len();
    }
    Ok(())
}
