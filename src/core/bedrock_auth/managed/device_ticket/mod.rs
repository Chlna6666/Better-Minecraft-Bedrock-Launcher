//! Device credential provisioning and RPS ticket acquisition for managed Xbox
//! accounts.
//!
//! The flow registers a Live device credential, authenticates it with WS-Trust
//! RST2, and exchanges the resulting device token for the compact RPS ticket
//! accepted by device.auth.xboxlive.com.

mod clep;
mod xbox_live;

use super::{AuthError, secret_store};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

const DEVICE_LICENSE_KEY: &str = "xbox-rps-device-license";
const DEVICE_TOKEN_KEY: &str = "xbox-rps-device-sts";
const CHARSET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

#[derive(Serialize, Deserialize)]
struct StoredDevice {
    username: String,
    password: String,
    puid: String,
    hwid: String,
    device_id: String,
    splicense: String,
}

fn random_string(length: usize) -> String {
    let mut output = String::with_capacity(length);
    while output.len() < length {
        let mut value: u64 = rand::random();
        while value != 0 && output.len() < length {
            output.push(CHARSET[(value % CHARSET.len() as u64) as usize] as char);
            value /= CHARSET.len() as u64;
        }
    }
    output
}

fn token_is_fresh(token: &xbox_live::LegacyDeviceToken) -> bool {
    DateTime::parse_from_rfc3339(&token.expires)
        .map(|expires| expires.with_timezone(&Utc) > Utc::now() + Duration::minutes(5))
        .unwrap_or(false)
}

fn save_device(device: &StoredDevice) -> Result<(), AuthError> {
    let encoded = serde_json::to_string(device)
        .map_err(|error| AuthError::Protocol(format!("无法序列化 Xbox 设备许可证：{error}")))?;
    secret_store::store_chunked_secret(DEVICE_LICENSE_KEY, &encoded).map_err(AuthError::Storage)
}

fn save_token(
    device: &StoredDevice,
    token: &xbox_live::LegacyDeviceToken,
) -> Result<(), AuthError> {
    let encoded = serde_json::to_string(&(&device.username, token))
        .map_err(|error| AuthError::Protocol(format!("无法序列化 Xbox 设备令牌：{error}")))?;
    secret_store::store_chunked_secret(DEVICE_TOKEN_KEY, &encoded).map_err(AuthError::Storage)
}

fn device_rsa_key(device: &StoredDevice) -> Result<rsa::PrivateKey, AuthError> {
    let signing_state =
        clep::signing_state_from_splicense(&device.splicense).map_err(AuthError::Protocol)?;
    let blob = signing_state.rsa_key_blob();
    clep::rsa_private_from_blob(&blob)
        .map_err(|error| AuthError::Protocol(format!("无法解析 Xbox 设备 RSA 密钥：{error}")))
}

async fn register_new_device(
    client: &reqwest::Client,
) -> Result<(StoredDevice, xbox_live::LegacyDeviceToken), AuthError> {
    let username = format!("02{}", random_string(14));
    let password = random_string(20);
    let (clep_v2, clep_v4) = clep::build_challenges([0u8; 256], [0u8; 64]);
    let registration =
        xbox_live::register_device(client, &username, &password, &clep_v2, &clep_v4).await?;
    let device = StoredDevice {
        username,
        password,
        puid: registration.puid,
        hwid: registration.hwid,
        device_id: registration.device_id,
        splicense: registration.splicense_block,
    };
    let key = device_rsa_key(&device)?;
    let token = xbox_live::authenticate_device(client, &device.username, &key).await?;
    save_device(&device)?;
    save_token(&device, &token)?;
    Ok((device, token))
}

async fn refresh_device_token(
    client: &reqwest::Client,
    device: &StoredDevice,
) -> Result<xbox_live::LegacyDeviceToken, AuthError> {
    let key = device_rsa_key(device)?;
    let token = xbox_live::authenticate_device(client, &device.username, &key).await?;
    save_token(device, &token)?;
    Ok(token)
}

// Replacing device credentials cannot repair a transport failure or a service outage.
fn transient_failure(error: &AuthError) -> bool {
    matches!(
        error,
        AuthError::Http(_)
            | AuthError::Storage(_)
            | AuthError::XboxService {
                status: 408 | 429 | 500..=599,
                ..
            }
    )
}

async fn load_or_register_device(
    client: &reqwest::Client,
) -> Result<(StoredDevice, xbox_live::LegacyDeviceToken), AuthError> {
    let stored_device = secret_store::load_chunked_secret(DEVICE_LICENSE_KEY)
        .map_err(AuthError::Storage)?
        .and_then(|json| serde_json::from_str::<StoredDevice>(&json).ok());
    let stored_token = secret_store::load_chunked_secret(DEVICE_TOKEN_KEY)
        .map_err(AuthError::Storage)?
        .and_then(|json| {
            serde_json::from_str::<(String, xbox_live::LegacyDeviceToken)>(&json).ok()
        });

    match (stored_device, stored_token) {
        (Some(device), Some((owner, token)))
            if owner == device.username && token_is_fresh(&token) =>
        {
            Ok((device, token))
        }
        (Some(device), _) => match refresh_device_token(client, &device).await {
            Ok(token) => Ok((device, token)),
            Err(error) if transient_failure(&error) => Err(error),
            Err(error) => {
                tracing::warn!(%error, "Xbox 设备凭证刷新失败，将重新注册设备");
                register_new_device(client).await
            }
        },
        (None, _) => register_new_device(client).await,
    }
}

/// Returns a compact/delegated Windows Live device ticket accepted by
/// `device.auth.xboxlive.com` as `RpsTicket` with `AuthMethod=RPS`.
pub(super) async fn acquire_device_rps_ticket(
    client: &reqwest::Client,
) -> Result<String, AuthError> {
    static DEVICE_REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = DEVICE_REFRESH.lock().await;
    let (device, token) = load_or_register_device(client).await?;
    match xbox_live::exchange_device_ticket(client, &token).await {
        Ok(ticket) => Ok(ticket),
        Err(error) if transient_failure(&error) => Err(error),
        Err(first_error) => {
            tracing::warn!(%first_error, "Xbox 设备令牌交换失败，将刷新设备凭证后重试");
            match refresh_device_token(client, &device).await {
                Ok(refreshed) => xbox_live::exchange_device_ticket(client, &refreshed).await,
                Err(error) if transient_failure(&error) => Err(error),
                Err(error) => {
                    tracing::warn!(%error, "Xbox 设备凭证刷新失败，将重新注册设备");
                    let (_, fresh) = register_new_device(client).await?;
                    xbox_live::exchange_device_ticket(client, &fresh).await
                }
            }
        }
    }
}
