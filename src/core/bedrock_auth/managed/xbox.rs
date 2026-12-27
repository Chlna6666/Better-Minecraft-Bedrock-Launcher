use super::{AuthError, XboxProfile};
use base64::Engine as _;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::rand_core::OsRng;
use secrecy::{ExposeSecret as _, SecretSlice, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

const DEVICE_AUTH_ENDPOINT: &str = "https://device.auth.xboxlive.com/device/authenticate";
const USER_AUTH_ENDPOINT: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS_ENDPOINT: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const TITLE_AUTH_ENDPOINT: &str = "https://title.auth.xboxlive.com/title/authenticate";
const SISU_ENDPOINT: &str = "https://sisu.xboxlive.com/authorize";
#[cfg(target_os = "windows")]
const SISU_APP_ID: &str = super::msa::CLIENT_ID;
#[cfg(not(target_os = "windows"))]
const SISU_APP_ID: &str = "0000000048183522";
const PROFILE_ENDPOINT: &str = "https://profile.xboxlive.com/users/batch/profile/settings";
const PROFILE_RELYING_PARTY: &str = "http://xboxlive.com";
const PLAYFAB_RELYING_PARTY: &str = "https://b980a380.minecraft.playfabapi.com/";
const MULTIPLAYER_RELYING_PARTY: &str = "https://multiplayer.minecraft.net/";
const REALMS_RELYING_PARTY: &str = "https://pocket.realms.minecraft.net/";
const LICENSING_RELYING_PARTY: &str = "http://licensing.xboxlive.com";
const WINDOWS_FILE_TIME_EPOCH_OFFSET_SECONDS: u64 = 11_644_473_600;

struct TitleRefreshTokens {
    rps_device: Token,
    title: Token,
}

pub(super) struct XboxPreauth {
    pub(super) profile: XboxProfile,
    device_id: String,
    private_key_blob: SecretSlice<u8>,
    device: Token,
    user: Token,
    profile_token: TokenWithClaims,
    title_xsts: Option<TokenWithClaims>,
    title_refresh: Option<TitleRefreshTokens>,
    achievements: Option<TokenWithClaims>,
    playfab: TokenWithClaims,
    multiplayer: TokenWithClaims,
    realms: TokenWithClaims,
    licensing: Option<TokenWithClaims>,
}

impl std::fmt::Debug for XboxPreauth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("XboxPreauth")
            .field("profile", &self.profile)
            .field("device_id", &self.device_id)
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug)]
struct DeviceIdentity {
    id: String,
    signing_key: SigningKey,
}

#[derive(Debug)]
struct Token {
    value: SecretString,
    not_after: String,
}

#[derive(Debug)]
struct TokenWithClaims {
    token: Token,
    claims: XboxClaims,
}

#[derive(Clone, Debug, Default)]
struct XboxClaims {
    xuid: Option<String>,
    gamertag: Option<String>,
    user_hash: Option<String>,
    age_group: Option<String>,
    modern_gamertag: Option<String>,
    modern_gamertag_suffix: Option<String>,
    unique_modern_gamertag: Option<String>,
    privileges: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    #[serde(rename = "Token")]
    token: String,
    #[serde(rename = "NotAfter", default)]
    not_after: String,
    #[serde(rename = "DisplayClaims", default)]
    display_claims: DisplayClaims,
}

#[derive(Deserialize)]
struct SisuResponse {
    #[serde(rename = "AuthorizationToken")]
    authorization_token: TokenResponse,
}

#[derive(Default, Deserialize)]
struct DisplayClaims {
    #[serde(default)]
    xui: Vec<HashMap<String, Value>>,
    #[serde(default)]
    xti: HashMap<String, Value>,
}

#[derive(Deserialize)]
struct ProfileResponse {
    #[serde(rename = "profileUsers", default)]
    profile_users: Vec<ProfileUser>,
}

#[derive(Deserialize)]
struct ProfileUser {
    id: String,
    #[serde(default)]
    settings: Vec<ProfileSetting>,
}

#[derive(Deserialize)]
struct ProfileSetting {
    id: String,
    value: String,
}

#[derive(Serialize)]
struct ProfileRequest<'a> {
    #[serde(rename = "userIds")]
    user_ids: [&'a str; 1],
    settings: [&'static str; 4],
}

pub(super) async fn authenticate(
    client: &reqwest::Client,
    msa_access_token: &SecretString,
) -> Result<XboxPreauth, AuthError> {
    let (identity, proof_key, device) = device_context(client).await?;

    let user_response: TokenResponse = post_signed_json(
        client,
        &identity.signing_key,
        USER_AUTH_ENDPOINT,
        "",
        &json!({
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("t={}", msa_access_token.expose_secret()),
            }
        }),
        "user-auth",
    )
    .await?;
    let user = token_from_response(user_response)?;

    let (title_xsts, title_refresh) = match acquire_title_scoped_xsts(
        client,
        &identity.signing_key,
        &proof_key,
        &user,
    )
    .await
    {
        Ok((token, refresh)) => (Some(token), Some(refresh)),
        Err(error) => {
            tracing::warn!(%error, "Minecraft XSTS 获取失败，仅保留 Xbox 档案登录，启动时将重新认证");
            (None, None)
        }
    };
    let achievements = if title_xsts.is_none() {
        xsts(
            client,
            &identity.signing_key,
            &user,
            None,
            "xsts-achievements",
        )
        .await
        .map_err(|error| {
            tracing::warn!(%error, "optional Xbox achievements token was unavailable");
            error
        })
        .ok()
    } else {
        None
    };

    let playfab = sisu(
        client,
        &identity.signing_key,
        msa_access_token,
        &device,
        &proof_key,
        PLAYFAB_RELYING_PARTY,
        "sisu-playfab",
    )
    .await?;
    let multiplayer = sisu(
        client,
        &identity.signing_key,
        msa_access_token,
        &device,
        &proof_key,
        MULTIPLAYER_RELYING_PARTY,
        "sisu-multiplayer",
    )
    .await?;
    let realms = sisu(
        client,
        &identity.signing_key,
        msa_access_token,
        &device,
        &proof_key,
        REALMS_RELYING_PARTY,
        "sisu-realms",
    )
    .await?;
    let licensing = sisu(
        client,
        &identity.signing_key,
        msa_access_token,
        &device,
        &proof_key,
        LICENSING_RELYING_PARTY,
        "sisu-licensing",
    )
    .await
    .map_err(|error| {
        tracing::warn!(%error, "optional Xbox licensing token was unavailable");
        error
    })
    .ok();

    let (profile, profile_token) =
        profile_context(client, &identity, &proof_key, &device, msa_access_token).await?;
    let private_key_blob = SecretSlice::from(bcrypt_private_blob(&identity.signing_key)?);

    Ok(XboxPreauth {
        profile,
        device_id: identity.id,
        private_key_blob,
        device,
        user,
        profile_token,
        title_xsts,
        title_refresh,
        achievements,
        playfab,
        multiplayer,
        realms,
        licensing,
    })
}

async fn device_context(
    client: &reqwest::Client,
) -> Result<(DeviceIdentity, Value, Token), AuthError> {
    let identity = load_or_create_device_identity().await?;
    let proof_key = proof_key(&identity.signing_key)?;

    let device_response: TokenResponse = post_signed_json(
        client,
        &identity.signing_key,
        DEVICE_AUTH_ENDPOINT,
        "",
        &json!({
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
            "Properties": {
                "AuthMethod": "ProofOfPossession",
                "Id": identity.id,
                "DeviceType": "Win32",
                "Version": "10.0.22631",
                "ProofKey": proof_key,
            }
        }),
        "device-auth",
    )
    .await?;
    Ok((identity, proof_key, token_from_response(device_response)?))
}

// Account verification needs the Xbox profile, not game-service tokens.
// The full pre-authentication path remains in use for game launch.
pub(super) async fn authenticate_profile(
    client: &reqwest::Client,
    msa_access_token: &SecretString,
) -> Result<XboxProfile, AuthError> {
    let (identity, proof_key, device) = device_context(client).await?;
    let (profile, _) =
        profile_context(client, &identity, &proof_key, &device, msa_access_token).await?;
    Ok(profile)
}

async fn profile_context(
    client: &reqwest::Client,
    identity: &DeviceIdentity,
    proof_key: &Value,
    device: &Token,
    msa_access_token: &SecretString,
) -> Result<(XboxProfile, TokenWithClaims), AuthError> {
    let profile_token = sisu(
        client,
        &identity.signing_key,
        msa_access_token,
        device,
        proof_key,
        PROFILE_RELYING_PARTY,
        "sisu-profile",
    )
    .await?;
    let xuid = profile_token
        .claims
        .xuid
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or(AuthError::InvalidResponse("Xbox profile token 缺少 XUID"))?;
    let profile = fetch_profile(client, &identity.signing_key, xuid, &profile_token).await?;
    Ok((profile, profile_token))
}

async fn load_or_create_device_identity() -> Result<DeviceIdentity, AuthError> {
    crate::tasks::runtime::blocking::run_io(|| {
        let _guard = super::ACCOUNT_LOCK
            .lock()
            .map_err(|_| "Xbox 设备身份锁已损坏".to_string())?;
        let stored_key = super::secret_store::load_device_private_key()?;
        let has_stored_key = stored_key.is_some();
        let signing_key = match stored_key {
            Some(bytes) => SigningKey::from_slice(bytes.expose_secret())
                .map_err(|_| "系统凭证存储中的 Xbox 设备密钥无效".to_string())?,
            None => {
                let signing_key = SigningKey::random(&mut OsRng);
                let secret = SecretSlice::from(signing_key.to_bytes().to_vec());
                super::secret_store::store_device_private_key(&secret)?;
                signing_key
            }
        };

        let id = load_or_create_device_id(has_stored_key)?;
        Ok(DeviceIdentity { id, signing_key })
    })
    .await
    .map_err(AuthError::Runtime)?
    .map_err(AuthError::Storage)
}

fn load_or_create_device_id(has_stored_key: bool) -> Result<String, String> {
    let configured = crate::config::settings::read()
        .map_err(|error| format!("读取 BMCBL 配置失败：{error}"))?
        .bedrock_auth
        .device_id;
    let legacy_path = crate::utils::file_ops::state_subdir("bedrock-auth").join("device-id");
    let legacy = std::fs::read_to_string(&legacy_path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| valid_device_id(value));
    let keyring = super::secret_store::load_device_id()?;
    let device_id = if has_stored_key {
        keyring
            .as_deref()
            .filter(|value| valid_device_id(value.trim()))
            .or_else(|| valid_device_id(configured.trim()).then_some(configured.trim()))
            .or(legacy.as_deref())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("{{{}}}", uuid::Uuid::new_v4()))
    } else {
        format!("{{{}}}", uuid::Uuid::new_v4())
    };

    if keyring.as_deref().map(str::trim) != Some(device_id.as_str()) {
        super::secret_store::store_device_id(&device_id)?;
    }
    if configured.trim() != device_id {
        crate::config::settings::update(|config| {
            config.bedrock_auth.device_id = device_id.clone();
        })
        .map_err(|error| format!("保存 Bedrock Auth 配置失败：{error}"))?;
        crate::config::settings::flush_now();
    }

    if legacy_path.is_file() {
        if let Err(error) = std::fs::remove_file(&legacy_path) {
            tracing::debug!(%error, path = %legacy_path.display(), "无法清理旧 Bedrock Auth 设备 ID");
        } else if let Some(parent) = legacy_path.parent()
            && let Err(error) = std::fs::remove_dir(parent)
            && error.kind() != std::io::ErrorKind::NotFound
            && error.kind() != std::io::ErrorKind::DirectoryNotEmpty
        {
            tracing::debug!(%error, path = %parent.display(), "无法清理旧 Bedrock Auth 状态目录");
        }
    }

    Ok(device_id)
}

fn valid_device_id(value: &str) -> bool {
    value
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .and_then(|value| uuid::Uuid::parse_str(value).ok())
        .is_some()
}

fn proof_key(signing_key: &SigningKey) -> Result<Value, AuthError> {
    let encoded = signing_key.verifying_key().to_encoded_point(false);
    let x = encoded
        .x()
        .ok_or(AuthError::InvalidResponse("P-256 公钥缺少 X 坐标"))?;
    let y = encoded
        .y()
        .ok_or(AuthError::InvalidResponse("P-256 公钥缺少 Y 坐标"))?;
    let engine = base64::engine::general_purpose::STANDARD;
    Ok(json!({
        "alg": "ES256",
        "crv": "P-256",
        "kty": "EC",
        "use": "sig",
        "x": engine.encode(x),
        "y": engine.encode(y),
    }))
}

async fn acquire_title_scoped_xsts(
    client: &reqwest::Client,
    signing_key: &SigningKey,
    proof_key: &Value,
    user: &Token,
) -> Result<(TokenWithClaims, TitleRefreshTokens), AuthError> {
    const MINECRAFT_TITLE_ID: u64 = 896928775;
    let device_ticket = super::device_ticket::acquire_device_rps_ticket(client).await?;
    let rps_device_response: TokenResponse = post_signed_json(
        client,
        signing_key,
        DEVICE_AUTH_ENDPOINT,
        "",
        &json!({
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
            "Properties": {
                "AuthMethod": "RPS",
                "RpsTicket": device_ticket,
                "SiteName": "user.auth.xboxlive.com",
                "Version": "10.0.22631",
                "ProofKey": proof_key,
            }
        }),
        "device-auth-rps",
    )
    .await?;
    let rps_device = token_from_response(rps_device_response)?;

    let title_response: TokenResponse = post_signed_json(
        client,
        signing_key,
        TITLE_AUTH_ENDPOINT,
        "",
        &json!({
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
            "Properties": {
                "DeviceToken": rps_device.value.expose_secret(),
                "ProofKey": proof_key,
                "TitleId": MINECRAFT_TITLE_ID,
            }
        }),
        "title-auth",
    )
    .await?;
    let title_id = title_response
        .display_claims
        .xti
        .get("tid")
        .and_then(|id| id.as_u64().or_else(|| id.as_str()?.parse().ok()));
    if title_id != Some(MINECRAFT_TITLE_ID) {
        return Err(AuthError::InvalidResponse(
            "Xbox TitleToken 不属于 Minecraft title",
        ));
    }
    let title = token_from_response(title_response)?;
    let token = xsts(
        client,
        signing_key,
        user,
        Some((&rps_device, &title)),
        "xsts-title-profile",
    )
    .await?;
    if token.claims.user_hash.is_none() {
        return Err(AuthError::InvalidResponse("Xbox XSTS 缺少用户哈希"));
    }
    expiry_epoch(&token.token.not_after)?;
    expiry_epoch(&rps_device.not_after)?;
    expiry_epoch(&title.not_after)?;
    Ok((token, TitleRefreshTokens { rps_device, title }))
}

async fn xsts(
    client: &reqwest::Client,
    signing_key: &SigningKey,
    user: &Token,
    device_title: Option<(&Token, &Token)>,
    stage: &'static str,
) -> Result<TokenWithClaims, AuthError> {
    let mut properties = json!({
        "SandboxId": "RETAIL",
        "UserTokens": [user.value.expose_secret()],
    });
    if let Some((device, title)) = device_title {
        properties["DeviceToken"] = Value::String(device.value.expose_secret().to_string());
        properties["TitleToken"] = Value::String(title.value.expose_secret().to_string());
    }
    let response: TokenResponse = post_signed_json(
        client,
        signing_key,
        XSTS_ENDPOINT,
        "",
        &json!({
            "RelyingParty": PROFILE_RELYING_PARTY,
            "TokenType": "JWT",
            "Properties": properties,
        }),
        stage,
    )
    .await?;
    token_with_claims(response)
}

async fn sisu(
    client: &reqwest::Client,
    signing_key: &SigningKey,
    msa_access_token: &SecretString,
    device: &Token,
    proof_key: &Value,
    relying_party: &str,
    stage: &'static str,
) -> Result<TokenWithClaims, AuthError> {
    let response: SisuResponse = post_signed_json(
        client,
        signing_key,
        SISU_ENDPOINT,
        "",
        &json!({
            "AccessToken": format!("t={}", msa_access_token.expose_secret()),
            "AppId": SISU_APP_ID,
            "deviceToken": device.value.expose_secret(),
            "Sandbox": "RETAIL",
            "UseModernGamertag": true,
            "SiteName": "user.auth.xboxlive.com",
            "RelyingParty": relying_party,
            "OfferTermsAcceptance": true,
            "AcceptOffers": true,
            "ProofKey": proof_key,
        }),
        stage,
    )
    .await?;
    token_with_claims(response.authorization_token)
}

async fn fetch_profile(
    client: &reqwest::Client,
    signing_key: &SigningKey,
    xuid: &str,
    token: &TokenWithClaims,
) -> Result<XboxProfile, AuthError> {
    let user_hash = token
        .claims
        .user_hash
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or(AuthError::InvalidResponse(
            "Xbox profile token 缺少 user hash",
        ))?;
    let authorization = format!("XBL3.0 x={user_hash};{}", token.token.value.expose_secret());
    let response: ProfileResponse = post_signed_json(
        client,
        signing_key,
        PROFILE_ENDPOINT,
        &authorization,
        &ProfileRequest {
            user_ids: [xuid],
            settings: [
                "GameDisplayName",
                "GameDisplayPicRaw",
                "Gamerscore",
                "Gamertag",
            ],
        },
        "xbox-profile",
    )
    .await?;
    let user = response
        .profile_users
        .into_iter()
        .find(|user| user.id == xuid)
        .ok_or(AuthError::InvalidResponse(
            "Xbox Profile API 未返回当前用户",
        ))?;
    let settings = user
        .settings
        .into_iter()
        .map(|setting| (setting.id, setting.value))
        .collect::<HashMap<_, _>>();
    let gamertag = settings
        .get("Gamertag")
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| token.claims.gamertag.clone())
        .ok_or(AuthError::InvalidResponse("Xbox Profile API 缺少 gamertag"))?;
    let display_name = settings
        .get("GameDisplayName")
        .filter(|value| !value.is_empty())
        .cloned()
        .unwrap_or_else(|| gamertag.clone());
    let avatar_url = settings
        .get("GameDisplayPicRaw")
        .filter(|value| value.starts_with("https://"))
        .map(|value| gamerpic_url(value));
    Ok(XboxProfile {
        xuid: xuid.to_string(),
        gamertag,
        display_name,
        gamerscore: settings.get("Gamerscore").cloned(),
        avatar_url,
    })
}

fn gamerpic_url(raw: &str) -> String {
    if raw.contains("&format=") {
        raw.to_string()
    } else {
        format!("{raw}&format=png&w=208&h=208")
    }
}

async fn post_signed_json<T, B>(
    client: &reqwest::Client,
    signing_key: &SigningKey,
    endpoint: &'static str,
    authorization: &str,
    body: &B,
    stage: &'static str,
) -> Result<T, AuthError>
where
    T: DeserializeOwned,
    B: Serialize + ?Sized,
{
    let body = serde_json::to_vec(body)
        .map_err(|error| AuthError::Protocol(format!("{stage}: JSON 编码失败：{error}")))?;
    let url = reqwest::Url::parse(endpoint)
        .map_err(|error| AuthError::Protocol(format!("{stage}: URL 无效：{error}")))?;
    let path_and_query = url.query().map_or_else(
        || url.path().to_string(),
        |query| format!("{}?{query}", url.path()),
    );
    let signature = signature_header(signing_key, "POST", &path_and_query, authorization, &body)?;
    let mut request = client
        .post(url)
        .header(
            reqwest::header::USER_AGENT,
            "XAL Xbox Live Game (Windows; SDK; 1.0.0.0)",
        )
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            "x-xbl-contract-version",
            if stage == "xbox-profile" { "2" } else { "1" },
        )
        .header("Signature", signature)
        .body(body);
    if !authorization.is_empty() {
        request = request.header(reqwest::header::AUTHORIZATION, authorization);
    }
    let response = request.send().await.map_err(AuthError::Http)?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(AuthError::Http)?;
    if !status.is_success() {
        let error_code = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|payload| error_code(&payload));
        return Err(AuthError::XboxService {
            stage,
            status: status.as_u16(),
            error_code,
        });
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| AuthError::InvalidResponse("Xbox 服务返回了无效 JSON"))
}

fn error_code(payload: &Value) -> Option<u64> {
    payload
        .get("XErr")
        .or_else(|| payload.get("xerr"))
        .or_else(|| payload.get("XErrCode"))
        .and_then(|value| {
            value.as_u64().or_else(|| {
                value.as_str().and_then(|value| {
                    value.strip_prefix("0x").map_or_else(
                        || value.parse().ok(),
                        |value| u64::from_str_radix(value, 16).ok(),
                    )
                })
            })
        })
}

fn signature_header(
    signing_key: &SigningKey,
    method: &str,
    path_and_query: &str,
    authorization: &str,
    body: &[u8],
) -> Result<String, AuthError> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AuthError::Protocol("系统时间早于 Unix epoch".to_string()))?
        .as_secs()
        .saturating_add(WINDOWS_FILE_TIME_EPOCH_OFFSET_SECONDS)
        .saturating_mul(10_000_000);
    let version = 1_u32.to_be_bytes();
    let timestamp = timestamp.to_be_bytes();
    let mut signed = Vec::with_capacity(
        version.len()
            + timestamp.len()
            + method.len()
            + path_and_query.len()
            + authorization.len()
            + body.len()
            + 6,
    );
    for field in [
        version.as_slice(),
        timestamp.as_slice(),
        method.as_bytes(),
        path_and_query.as_bytes(),
        authorization.as_bytes(),
        body,
    ] {
        signed.extend_from_slice(field);
        signed.push(0);
    }
    let signature: Signature = signing_key.sign(&signed);
    let mut header = Vec::with_capacity(76);
    header.extend_from_slice(&version);
    header.extend_from_slice(&timestamp);
    header.extend_from_slice(signature.to_bytes().as_ref());
    Ok(base64::engine::general_purpose::STANDARD.encode(header))
}

fn token_from_response(response: TokenResponse) -> Result<Token, AuthError> {
    if response.token.is_empty() {
        return Err(AuthError::InvalidResponse("Xbox 服务响应缺少 token"));
    }
    if response.not_after.is_empty() {
        return Err(AuthError::InvalidResponse("Xbox 服务响应缺少过期时间"));
    }
    Ok(Token {
        value: SecretString::from(response.token),
        not_after: response.not_after,
    })
}

fn token_with_claims(response: TokenResponse) -> Result<TokenWithClaims, AuthError> {
    let TokenResponse {
        token,
        not_after,
        display_claims,
    } = response;
    let claims = claims_from_display(display_claims);
    Ok(TokenWithClaims {
        token: token_from_response(TokenResponse {
            token,
            not_after,
            display_claims: DisplayClaims::default(),
        })?,
        claims,
    })
}

fn claims_from_display(display: DisplayClaims) -> XboxClaims {
    let Some(values) = display.xui.first() else {
        return XboxClaims::default();
    };
    let string = |name: &str| {
        values
            .get(name)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };
    XboxClaims {
        xuid: string("xid"),
        gamertag: string("gtg"),
        user_hash: string("uhs"),
        age_group: string("agg"),
        modern_gamertag: string("mgt"),
        modern_gamertag_suffix: string("mgs"),
        unique_modern_gamertag: string("umg"),
        privileges: normalize_privileges(values.get("prv")),
    }
}

fn normalize_privileges(value: Option<&Value>) -> Option<String> {
    let mut privileges = value?
        .as_str()?
        .split(|character: char| character.is_ascii_whitespace() || character == ',')
        .filter_map(|value| value.parse::<u32>().ok())
        .collect::<Vec<_>>();
    privileges.sort_unstable();
    privileges.dedup();
    (!privileges.is_empty()).then(|| {
        privileges
            .into_iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    })
}

fn bcrypt_private_blob(signing_key: &SigningKey) -> Result<Vec<u8>, AuthError> {
    let encoded = signing_key.verifying_key().to_encoded_point(false);
    let x = encoded
        .x()
        .ok_or(AuthError::InvalidResponse("P-256 公钥缺少 X 坐标"))?;
    let y = encoded
        .y()
        .ok_or(AuthError::InvalidResponse("P-256 公钥缺少 Y 坐标"))?;
    let private = signing_key.to_bytes();
    let mut blob = Vec::with_capacity(104);
    blob.extend_from_slice(&0x3253_4345_u32.to_le_bytes());
    blob.extend_from_slice(&32_u32.to_le_bytes());
    blob.extend_from_slice(x);
    blob.extend_from_slice(y);
    blob.extend_from_slice(&private);
    Ok(blob)
}

impl XboxPreauth {
    pub(super) fn winegdk_json(&self) -> Result<Vec<u8>, AuthError> {
        let claims = &self.profile_token.claims;
        #[cfg(target_os = "windows")]
        let xbl = self.title_xsts.as_ref().ok_or(AuthError::InvalidResponse(
            "未能获取 Minecraft 专用 Xbox 令牌，请检查网络后重试启动",
        ))?;
        #[cfg(not(target_os = "windows"))]
        let xbl = self.title_xsts.as_ref().unwrap_or(&self.profile_token);
        let mut value = json!({
            "device_id": self.device_id,
            "ecc_private_blob_b64": base64::engine::general_purpose::STANDARD
                .encode(self.private_key_blob.expose_secret()),
            "device_token": self.device.value.expose_secret(),
            "device_token_expiry": self.device.not_after,
            "user_token": self.user.value.expose_secret(),
            "user_token_expiry": self.user.not_after,
            "user_token_expiry_epoch": expiry_epoch(&self.user.not_after)?,
            "xbl_token": xbl.token.value.expose_secret(),
            "xbl_token_expiry": xbl.token.not_after,
            "xbl_token_expiry_epoch": expiry_epoch(&xbl.token.not_after)?,
            "xbl_xuid": claims.xuid,
            "xbl_gamertag": claims.gamertag,
            "xbl_age_group": claims.age_group,
            "xbl_uhs": xbl.claims.user_hash,
            "xbl_modern_gamertag": claims.modern_gamertag,
            "xbl_modern_gamertag_suffix": claims.modern_gamertag_suffix,
            "xbl_unique_modern_gamertag": claims.unique_modern_gamertag,
            "xbl_privileges": claims.privileges,
            "sisu_rp": PLAYFAB_RELYING_PARTY,
            "sisu_token": self.playfab.token.value.expose_secret(),
            "sisu_uhs": self.playfab.claims.user_hash,
            "sisu_expiry": self.playfab.token.not_after,
            "sisu_expiry_epoch": expiry_epoch(&self.playfab.token.not_after)?,
            "mp_rp": MULTIPLAYER_RELYING_PARTY,
            "mp_token": self.multiplayer.token.value.expose_secret(),
            "mp_uhs": self.multiplayer.claims.user_hash,
            "mp_expiry": self.multiplayer.token.not_after,
            "mp_expiry_epoch": expiry_epoch(&self.multiplayer.token.not_after)?,
            "realms_rp": REALMS_RELYING_PARTY,
            "realms_token": self.realms.token.value.expose_secret(),
            "realms_uhs": self.realms.claims.user_hash,
            "realms_expiry": self.realms.token.not_after,
            "realms_expiry_epoch": expiry_epoch(&self.realms.token.not_after)?,
            "obtained": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| AuthError::Protocol("系统时间早于 Unix epoch".to_string()))?
                .as_secs(),
        });
        if let Some(refresh) = &self.title_refresh {
            value["rps_device_token"] =
                Value::String(refresh.rps_device.value.expose_secret().to_string());
            value["title_token"] = Value::String(refresh.title.value.expose_secret().to_string());
        }
        if let Some(achievements) = self.title_xsts.as_ref().or(self.achievements.as_ref()) {
            value["achievements_token"] =
                Value::String(achievements.token.value.expose_secret().to_string());
            value["achievements_uhs"] =
                Value::String(achievements.claims.user_hash.clone().unwrap_or_default());
            value["achievements_expiry"] = Value::String(achievements.token.not_after.clone());
            value["achievements_expiry_epoch"] =
                Value::String(expiry_epoch(&achievements.token.not_after)?);
        }
        if let Some(licensing) = &self.licensing {
            value["lic_rp"] = Value::String(LICENSING_RELYING_PARTY.to_string());
            value["lic_token"] = Value::String(licensing.token.value.expose_secret().to_string());
            value["lic_uhs"] =
                Value::String(licensing.claims.user_hash.clone().unwrap_or_default());
            value["lic_expiry"] = Value::String(licensing.token.not_after.clone());
            value["lic_expiry_epoch"] = Value::String(expiry_epoch(&licensing.token.not_after)?);
        }
        let encode = |value: &Value| {
            serde_json::to_vec(value)
                .map_err(|error| AuthError::Protocol(format!("编码 WineGDK 预认证失败：{error}")))
        };
        if let Some(path) = crate::core::xbox_avatar_cache::cached_avatar_path(&self.profile)
            && let Ok(bytes) = std::fs::read(path)
            && bytes.len() <= 96 * 1024
            && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            value["gamer_picture_b64"] =
                Value::String(base64::engine::general_purpose::STANDARD.encode(bytes));
            let payload = encode(&value)?;
            if payload.len() <= 256 * 1024 {
                return Ok(payload);
            }
            if let Some(fields) = value.as_object_mut() {
                fields.remove("gamer_picture_b64");
            }
        }
        encode(&value)
    }
}

fn expiry_epoch(value: &str) -> Result<String, AuthError> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|value| value.timestamp().to_string())
        .map_err(|_| AuthError::InvalidResponse("Xbox token 过期时间无效"))
}

#[cfg(test)]
mod tests {
    use super::{gamerpic_url, normalize_privileges, valid_device_id};
    use serde_json::json;

    #[test]
    fn device_id_requires_braced_uuid() {
        assert!(valid_device_id("{f1db3f85-8ff3-49ce-bb72-bab2fbe00ac8}"));
        assert!(!valid_device_id("f1db3f85-8ff3-49ce-bb72-bab2fbe00ac8"));
    }

    #[test]
    fn gamerpic_url_requests_supported_size() {
        assert_eq!(
            gamerpic_url("https://images.example/image?url=avatar"),
            "https://images.example/image?url=avatar&format=png&w=208&h=208"
        );
    }

    #[test]
    fn privileges_are_sorted_and_deduplicated() {
        assert_eq!(
            normalize_privileges(Some(&json!("254 185 254"))),
            Some("185 254".to_string())
        );
    }
}
