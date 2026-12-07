use super::AuthError;
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use std::time::Duration;

const CLIENT_ID: &str = "00000000402b5328";
const SCOPE: &str = "service::user.auth.xboxlive.com::MBI_SSL";
const DEVICE_CODE_ENDPOINT: &str = "https://login.live.com/oauth20_connect.srf";
const TOKEN_ENDPOINT: &str = "https://login.live.com/oauth20_token.srf";
const REMOTE_CONNECT_ENDPOINT: &str = "https://login.live.com/oauth20_remoteconnect.srf";

#[derive(Clone, Debug)]
pub(super) struct DeviceCode {
    pub(super) device_code: SecretString,
    pub(super) user_code: String,
    pub(super) verification_url: String,
    pub(super) interval: Duration,
    pub(super) expires_in: Duration,
}

#[derive(Debug)]
pub(super) struct MsaToken {
    pub(super) access_token: SecretString,
    pub(super) refresh_token: SecretString,
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: Option<String>,
    user_code: Option<String>,
    verification_uri: Option<String>,
    verification_url: Option<String>,
    interval: Option<u64>,
    expires_in: Option<u64>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

pub(super) fn client() -> Result<reqwest::Client, AuthError> {
    reqwest::Client::builder()
        .user_agent("BMCBL")
        .timeout(Duration::from_secs(30))
        .https_only(true)
        .build()
        .map_err(AuthError::Http)
}

pub(super) async fn request_device_code(client: &reqwest::Client) -> Result<DeviceCode, AuthError> {
    let response = client
        .post(DEVICE_CODE_ENDPOINT)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&[
            ("client_id", CLIENT_ID),
            ("scope", SCOPE),
            ("response_type", "device_code"),
        ])
        .send()
        .await
        .map_err(AuthError::Http)?;
    let status = response.status();
    let payload: DeviceCodeResponse = response.json().await.map_err(AuthError::Http)?;
    let device_code = payload.device_code.filter(|value| !value.is_empty());
    let user_code = payload.user_code.filter(|value| !value.is_empty());
    match (device_code, user_code) {
        (Some(device_code), Some(user_code)) if status.is_success() => Ok(DeviceCode {
            device_code: SecretString::from(device_code),
            verification_url: if cfg!(target_os = "android") {
                android_verification_url(
                    payload.verification_uri.as_deref(),
                    payload.verification_url.as_deref(),
                    &user_code,
                )
            } else {
                remote_connect_url(&user_code)
            },
            user_code,
            interval: Duration::from_secs(payload.interval.unwrap_or(5).max(1)),
            expires_in: Duration::from_secs(payload.expires_in.unwrap_or(900).max(60)),
        }),
        _ => Err(AuthError::OAuth(
            payload
                .error_description
                .or(payload.error)
                .unwrap_or_else(|| format!("设备代码请求失败（HTTP {status}）")),
        )),
    }
}

pub(super) async fn poll_device_code(
    client: &reqwest::Client,
    code: &DeviceCode,
) -> Result<MsaToken, AuthError> {
    poll_token(client, code, TOKEN_ENDPOINT).await
}

async fn poll_token(
    client: &reqwest::Client,
    code: &DeviceCode,
    endpoint: &str,
) -> Result<MsaToken, AuthError> {
    let deadline = tokio::time::Instant::now() + code.expires_in;
    let mut interval = code.interval;
    let mut delay = interval;
    let mut failures = 0_u8;
    loop {
        let now = tokio::time::Instant::now();
        if delay >= deadline.saturating_duration_since(now) {
            tokio::time::sleep_until(deadline).await;
            return Err(AuthError::TimedOut);
        }
        tokio::time::sleep_until(now + delay).await;
        let response = tokio::time::timeout_at(
            deadline,
            client
                .post(endpoint)
                .header(reqwest::header::ACCEPT, "application/json")
                .form(&[
                    ("client_id", CLIENT_ID),
                    ("grant_type", "device_code"),
                    ("device_code", code.device_code.expose_secret()),
                ])
                .send(),
        )
        .await
        .map_err(|_| AuthError::TimedOut)?;
        let response = match response {
            Ok(response) => response,
            Err(error) if (error.is_connect() || error.is_timeout()) && failures < 3 => {
                failures += 1;
                delay = retry_delay(interval, failures, None);
                continue;
            }
            Err(error) => return Err(AuthError::DevicePollNetwork(error)),
        };
        let status = response.status();
        if status.as_u16() == 429 || status.is_server_error() {
            if failures == 3 {
                return Err(AuthError::DevicePollResponse(status.as_u16()));
            }
            failures += 1;
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .map(Duration::from_secs);
            delay = retry_delay(interval, failures, retry_after);
            // Do not extend the device-code lifetime or attempt to schedule an unbounded delay.
            if delay >= deadline.saturating_duration_since(tokio::time::Instant::now()) {
                return Err(AuthError::DevicePollResponse(status.as_u16()));
            }
            continue;
        }
        let payload: TokenResponse = tokio::time::timeout_at(deadline, response.json())
            .await
            .map_err(|_| AuthError::TimedOut)?
            .map_err(|error| {
                if error.is_decode() {
                    AuthError::DevicePollResponse(status.as_u16())
                } else {
                    AuthError::DevicePollNetwork(error)
                }
            })?;
        failures = 0;
        delay = interval;
        match payload.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval = interval.saturating_add(Duration::from_secs(5));
                delay = interval;
                continue;
            }
            Some("expired_token") => return Err(AuthError::TimedOut),
            Some(_) => {
                return Err(AuthError::OAuth(
                    payload
                        .error_description
                        .or(payload.error)
                        .unwrap_or_else(|| "Microsoft 登录失败".to_string()),
                ));
            }
            None if status.is_success() => return token_from_response(payload),
            None => return Err(AuthError::DevicePollResponse(status.as_u16())),
        }
    }
}

fn retry_delay(interval: Duration, failures: u8, retry_after: Option<Duration>) -> Duration {
    let backoff = interval
        .saturating_mul(1 << failures)
        .min(Duration::from_secs(45));
    interval.max(backoff).max(retry_after.unwrap_or_default())
}

pub(super) async fn refresh(
    client: &reqwest::Client,
    refresh_token: &SecretString,
) -> Result<MsaToken, AuthError> {
    let response = client
        .post(TOKEN_ENDPOINT)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&[
            ("client_id", CLIENT_ID),
            ("scope", SCOPE),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.expose_secret()),
        ])
        .send()
        .await
        .map_err(AuthError::Http)?;
    let payload: TokenResponse = response.json().await.map_err(AuthError::Http)?;
    if let Some(error) = payload.error {
        return Err(AuthError::OAuth(payload.error_description.unwrap_or(error)));
    }
    token_from_response(payload)
}

fn token_from_response(payload: TokenResponse) -> Result<MsaToken, AuthError> {
    let access_token = payload
        .access_token
        .filter(|token| !token.is_empty())
        .ok_or_else(|| AuthError::InvalidResponse("缺少 Microsoft access token"))?;
    let refresh_token = payload
        .refresh_token
        .filter(|token| !token.is_empty())
        .ok_or_else(|| AuthError::InvalidResponse("缺少 Microsoft refresh token"))?;
    Ok(MsaToken {
        access_token: SecretString::from(access_token),
        refresh_token: SecretString::from(refresh_token),
    })
}

fn android_verification_url(
    provider_uri: Option<&str>,
    legacy_provider_url: Option<&str>,
    user_code: &str,
) -> String {
    // The response may supply the public page on which the user types their code.
    // Never forward provider query/fragment values, credentials, or arbitrary URLs
    // to Android's browser or clipboard.
    let validate = |value| {
        let url = reqwest::Url::parse(value).ok()?;
        if url.scheme() != "https"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        match (url.host_str()?, url.path()) {
            ("microsoft.com" | "www.microsoft.com", "/devicelogin")
            | ("aka.ms", "/remoteconnect")
            | ("login.live.com", "/oauth20_remoteconnect.srf") => Some(url.to_string()),
            _ => None,
        }
    };
    provider_uri
        .and_then(validate)
        .or_else(|| legacy_provider_url.and_then(validate))
        .unwrap_or_else(|| remote_connect_url(user_code))
}

fn remote_connect_url(user_code: &str) -> String {
    let mut url = reqwest::Url::parse(REMOTE_CONNECT_ENDPOINT)
        .expect("the known Microsoft remote-connect endpoint is a valid HTTPS URL");
    url.query_pairs_mut().append_pair("otc", user_code);
    url.into()
}

#[cfg(test)]
mod tests {
    use super::{DeviceCodeResponse, android_verification_url, remote_connect_url};

    #[test]
    fn remote_connect_url_contains_only_encoded_user_code() {
        let raw = "ABCD-EFGH&token=untrusted";
        let url = reqwest::Url::parse(&remote_connect_url(raw)).unwrap();
        assert_eq!(
            url.query_pairs().into_owned().collect::<Vec<_>>(),
            [("otc".to_owned(), raw.to_owned())],
        );
    }

    #[test]
    fn android_uses_canned_provider_verification_uri_and_legacy_alias() {
        for json in [
            r#"{"user_code":"ABCD-EFGH","verification_uri":"https://www.microsoft.com/devicelogin"}"#,
            r#"{"user_code":"ABCD-EFGH","verification_url":"https://www.microsoft.com/devicelogin"}"#,
            r#"{"user_code":"ABCD-EFGH","verification_uri":"https://invalid.example/devicelogin","verification_url":"https://www.microsoft.com/devicelogin"}"#,
        ] {
            let payload: DeviceCodeResponse = serde_json::from_str(json).unwrap();
            assert_eq!(
                android_verification_url(
                    payload.verification_uri.as_deref(),
                    payload.verification_url.as_deref(),
                    payload.user_code.as_deref().unwrap(),
                ),
                "https://www.microsoft.com/devicelogin",
            );
        }
        assert_eq!(
            android_verification_url(Some("https://aka.ms/remoteconnect"), None, "ABCD-EFGH"),
            "https://aka.ms/remoteconnect",
        );
    }

    #[test]
    fn android_falls_back_without_forwarding_untrusted_provider_url_data() {
        let expected = "https://login.live.com/oauth20_remoteconnect.srf?otc=ABCD-EFGH";
        for value in [
            None,
            Some("https://www.microsoft.com.evil.example/devicelogin"),
            Some("https://www.microsoft.com@evil.example/devicelogin"),
            Some("https://other-user@www.microsoft.com/devicelogin"),
            Some("https://www.microsoft.com:444/devicelogin"),
            Some("http://www.microsoft.com/devicelogin"),
            Some("https://www.microsoft.com/unexpected"),
            Some("https://aka.ms/unexpected"),
            Some("https://www.microsoft.com/devicelogin?access_token=not-forwarded"),
            Some("https://www.microsoft.com/devicelogin#not-forwarded"),
        ] {
            assert_eq!(android_verification_url(value, None, "ABCD-EFGH"), expected);
        }
    }
    #[tokio::test]
    async fn polls_past_transient_server_failure_without_a_new_code() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/token", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            for (status, body) in [
                ("503 Service Unavailable", "temporary service error"),
                ("400 Bad Request", r#"{"error":"authorization_pending"}"#),
                (
                    "200 OK",
                    r#"{"access_token":"synthetic-access","refresh_token":"synthetic-refresh"}"#,
                ),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut request = [0; 4096];
                assert!(socket.read(&mut request).unwrap() > 0);
                write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let code = super::DeviceCode {
            device_code: secrecy::SecretString::from("synthetic-device".to_owned()),
            user_code: "TEST-HERE".to_owned(),
            verification_url: "https://www.microsoft.com/devicelogin".to_owned(),
            interval: std::time::Duration::from_millis(10),
            expires_in: std::time::Duration::from_secs(3),
        };
        let result = super::poll_token(&reqwest::Client::new(), &code, &endpoint).await;
        let token = result.expect("one transient failure and a pending response should recover");
        use secrecy::ExposeSecret as _;
        assert_eq!(token.access_token.expose_secret(), "synthetic-access");
        server.join().unwrap();
    }

    #[test]
    fn polling_backoff_respects_server_intervals() {
        use std::time::Duration;
        let secs = Duration::from_secs;
        assert_eq!(super::retry_delay(secs(5), 1, None), secs(10));
        assert_eq!(super::retry_delay(secs(5), 1, Some(secs(60))), secs(60));
        assert_eq!(super::retry_delay(secs(60), 3, None), secs(60));
    }
}
