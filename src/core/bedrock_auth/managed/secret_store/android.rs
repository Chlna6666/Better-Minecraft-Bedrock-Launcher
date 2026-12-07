//! Android credential operations delegated to the host's Android Keystore bridge.
use std::fmt;

pub(super) struct Entry(String);
#[derive(Debug)]
pub(super) enum KeyringError {
    NoEntry,
    Unavailable,
}

impl fmt::Display for KeyringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoEntry => "No Android credential",
            Self::Unavailable => "Android secure credential storage is unavailable",
        })
    }
}

impl Entry {
    pub(super) fn new(_: &str, name: &str) -> Result<Self, KeyringError> {
        Ok(Self(name.to_owned()))
    }

    pub(super) fn get_secret(&self) -> Result<Vec<u8>, KeyringError> {
        let store = crate::android::credentials().ok_or(KeyringError::Unavailable)?;
        store.read(&self.0).map_err(|_| KeyringError::Unavailable)?.ok_or(KeyringError::NoEntry)
    }

    pub(super) fn get_password(&self) -> Result<String, KeyringError> {
        String::from_utf8(self.get_secret()?).map_err(|_| KeyringError::Unavailable)
    }

    pub(super) fn delete_credential(&self) -> Result<(), KeyringError> {
        let store = crate::android::credentials().ok_or(KeyringError::Unavailable)?;
        store.delete(&self.0).map_err(|_| KeyringError::Unavailable)
    }

    pub(super) fn set_secret(&self, secret: &[u8]) -> Result<(), KeyringError> {
        let store = crate::android::credentials().ok_or(KeyringError::Unavailable)?;
        store.write(&self.0, secret).map_err(|_| KeyringError::Unavailable)
    }

    pub(super) fn set_password(&self, password: &str) -> Result<(), KeyringError> {
        self.set_secret(password.as_bytes())
    }
}
