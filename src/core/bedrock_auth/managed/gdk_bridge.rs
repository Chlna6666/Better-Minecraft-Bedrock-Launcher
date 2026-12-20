use std::sync::Mutex;

pub(super) const MAX_LAUNCH_PREAUTH_SIZE: usize = 256 * 1024;
// Process-local metadata key used only between BMCBL modules. This key and its
// opaque value are consumed before CreateProcessW and are never added to the
// Minecraft child-process environment.
const INTERNAL_SESSION_KEY: &str = "BMCBL_XGAMERUNTIME_PREAUTH";

pub(crate) struct PreparedLaunchAuth {
    payload: Mutex<Option<Vec<u8>>>,
    pub(crate) gamertag: String,
    pub(in crate::core::bedrock_auth) xuid: String,
}

impl PreparedLaunchAuth {
    /// Moves the credential payload into BMCBL's process-local one-use
    /// registry and returns only an opaque handle for the launcher module.
    /// Neither the handle nor the credential payload is passed through the
    /// Minecraft environment, command line, registry, or a temporary file.
    pub(crate) fn take_secure_launch_metadata(&self) -> Vec<(String, String)> {
        let payload = self
            .payload
            .lock()
            .ok()
            .and_then(|mut payload| payload.take())
            .unwrap_or_default();
        if payload.is_empty() {
            return Vec::new();
        }
        let handle = crate::core::inject::runtime::register_xuser_launch_payload(payload);
        vec![(INTERNAL_SESSION_KEY.to_string(), handle)]
    }
}

impl Drop for PreparedLaunchAuth {
    fn drop(&mut self) {
        if let Ok(payload) = self.payload.get_mut()
            && let Some(payload) = payload.as_mut()
        {
            payload.fill(0);
        }
    }
}

pub(super) fn prepare(
    profile_id: &str,
    gamertag: &str,
    device_json: &[u8],
) -> Result<PreparedLaunchAuth, String> {
    if device_json.is_empty() {
        return Err("GDK 预认证数据为空".to_string());
    }
    if device_json.len() > MAX_LAUNCH_PREAUTH_SIZE {
        return Err("GDK 预认证数据超过安全传输上限".to_string());
    }

    if !session_is_current(device_json, profile_id) {
        return Err("Xbox 会话账号不匹配或令牌即将过期，请重试启动".into());
    }

    Ok(PreparedLaunchAuth {
        xuid: profile_id.to_owned(),
        payload: Mutex::new(Some(device_json.to_vec())),
        gamertag: gamertag.to_string(),
    })
}

// BLoader rejects the whole session when any supplied token is near expiry.
// Leave time for process creation and the one-shot pipe handshake as well.
pub(super) fn session_is_current(json: &[u8], xuid: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Session<'a> {
        xbl_xuid: &'a str,
        xbl_token_expiry_epoch: &'a str,
        sisu_expiry_epoch: &'a str,
        mp_expiry_epoch: &'a str,
        realms_expiry_epoch: &'a str,
        #[serde(borrow)]
        lic_expiry_epoch: Option<&'a str>,
    }
    let Ok(session) = serde_json::from_slice::<Session>(json) else {
        return false;
    };
    let deadline = chrono::Utc::now().timestamp() + 120;
    session.xbl_xuid == xuid
        && [
            session.xbl_token_expiry_epoch,
            session.sisu_expiry_epoch,
            session.mp_expiry_epoch,
            session.realms_expiry_epoch,
        ]
        .into_iter()
        .chain(session.lic_expiry_epoch)
        .all(|expiry| expiry.parse::<i64>().is_ok_and(|time| time > deadline))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_requires_matching_identity_and_fresh_tokens() {
        let mut data = serde_json::json!({
            "xbl_xuid": "123",
            "xbl_token_expiry_epoch": "4102444800",
            "sisu_expiry_epoch": "4102444800",
            "mp_expiry_epoch": "4102444800",
            "realms_expiry_epoch": "4102444800"
        });
        let valid = |value: &serde_json::Value, id| {
            session_is_current(&serde_json::to_vec(value).unwrap(), id)
        };
        assert!(valid(&data, "123"));
        assert!(!valid(&data, "456"));
        data["lic_expiry_epoch"] = "0".into();
        assert!(!valid(&data, "123"));
        data["lic_expiry_epoch"] = "4102444800".into();
        data["mp_expiry_epoch"] = "0".into();
        assert!(!valid(&data, "123"));
    }
}
