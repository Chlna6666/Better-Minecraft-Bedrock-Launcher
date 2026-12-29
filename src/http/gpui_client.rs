use crate::http::{proxy::clients::blocking_client, public_images};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::io::AsyncReadExt as _;
use gpui::http_client;
use gpui::http_client::HttpClient;
use std::sync::Arc;

/// Translate a validated registry URL into a stable, policy-scoped GPUI cache key.
pub(crate) fn registry_icon_uri(url: &str) -> Option<String> {
    public_images::registry_icon_uri(url)
}

/// Only the typed transport failure may reopen a failed decoded registry icon.
pub(crate) fn registry_icon_retry_delay(
    error: &gpui::ImageCacheError,
) -> Option<std::time::Duration> {
    let gpui::ImageCacheError::Other(error) = error else {
        return None;
    };
    error
        .downcast_ref::<public_images::RegistryIconRetry>()
        .map(|retry| retry.delay())
}

pub fn create() -> Arc<dyn HttpClient> {
    Arc::new(ReqwestClient::new())
}

struct ReqwestClient {
    user_agent: http_client::http::HeaderValue,
}

impl ReqwestClient {
    fn new() -> Self {
        Self {
            user_agent: http_client::http::HeaderValue::from_static("BMCBL"),
        }
    }
}

impl HttpClient for ReqwestClient {
    fn type_name(&self) -> &'static str {
        std::any::type_name::<Self>()
    }

    fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
        Some(&self.user_agent)
    }

    fn send(
        &self,
        request: http_client::Request<http_client::AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<http_client::Response<http_client::AsyncBody>>> {
        async move {
            let (parts, mut body) = request.into_parts();
            let url = parts.uri.to_string();
            let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())?;

            let mut body_bytes = Vec::new();
            body.read_to_end(&mut body_bytes).await?;

            send_on_io(method, url, parts.headers, body_bytes).await
        }
        .boxed()
    }

    fn proxy(&self) -> Option<&http_client::Url> {
        None
    }
}

async fn send_on_io(
    method: reqwest::Method,
    url: String,
    headers: http_client::http::HeaderMap,
    body_bytes: Vec<u8>,
) -> anyhow::Result<http_client::Response<http_client::AsyncBody>> {
    let deadline = std::time::Instant::now() + public_images::TOTAL_TIMEOUT;
    crate::tasks::runtime::blocking::run_io(move || {
        build_blocking_response(method, url, headers, body_bytes, deadline)
    })
    .await
    .map_err(anyhow::Error::msg)?
}

fn build_blocking_response(
    method: reqwest::Method,
    url: String,
    headers: http_client::http::HeaderMap,
    body_bytes: Vec<u8>,
    deadline: std::time::Instant,
) -> anyhow::Result<http_client::Response<http_client::AsyncBody>> {
    if let Some(icon) =
        public_images::registry_icon_request(&url, &method, &headers, body_bytes.is_empty())
    {
        let response =
            public_images::fetch(icon?, public_images::Representation::RegistryIcon, deadline)?;
        return build_response(response.status, &response.headers, response.bytes.into());
    }
    if method == reqwest::Method::GET
        && body_bytes.is_empty()
        && let Some(public_url) = public_images::eligible_url(&url, &headers)
    {
        let response =
            public_images::fetch(public_url, public_images::Representation::Raster, deadline)?;
        return build_response(response.status, &response.headers, response.bytes.into());
    }

    let client = blocking_client()
        .map_err(|error| anyhow::anyhow!("blocking client init failed: {error}"))?;
    let mut builder = client.request(method, url);
    for (name, value) in &headers {
        builder = builder.header(name, value);
    }
    if !body_bytes.is_empty() {
        builder = builder.body(body_bytes);
    }

    let response = builder.send()?;
    let status = response.status();
    let headers = response.headers().clone();
    build_response(status, &headers, response.bytes()?.into())
}

fn build_response(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: http_client::AsyncBody,
) -> anyhow::Result<http_client::Response<http_client::AsyncBody>> {
    let mut output = http_client::Response::builder().status(status);
    for (name, value) in headers {
        output = output.header(name, value);
    }
    Ok(output.body(body)?)
}
