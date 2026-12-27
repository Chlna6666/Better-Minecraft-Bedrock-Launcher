//! Store only authenticated ciphertext and a separate per-profile key in the OS vault.
//! The launcher and BLoader bind the record to the same game storage namespace.
use super::{Connection, Credentials, Destination, Failure, Result, profiles::Profile};
use keyring::{Entry, Error};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use secrecy::zeroize::Zeroizing;

struct Vault {
    key: Entry,
    record: Entry,
    aad: Vec<u8>,
}

impl Vault {
    fn new(profile: &Profile) -> Result<Self> {
        let id = profile.credential_id()?;
        let aad = match &profile.destination {
            Destination::WebDav(url) => serde_json::to_vec(&("webdav", &id, url, "bloader")),
            Destination::S3(s) => serde_json::to_vec(&(
                "s3",
                &id,
                &s.endpoint,
                &s.bucket,
                &s.region,
                s.game_prefix(),
                s.path_style,
            )),
            Destination::Folder(_) => return Err(Failure::Profile),
        }
        .map_err(|_| Failure::Profile)?;
        let entry = |service| Entry::new(service, &id).map_err(|_| Failure::Authentication);
        Ok(Self {
            key: entry("com.bmcbl.app.cloud-saves.key")?,
            record: entry("com.bmcbl.app.cloud-saves")?,
            aad,
        })
    }

    fn remove(&self) -> Result<()> {
        for entry in [&self.record, &self.key] {
            match entry.delete_credential() {
                Ok(()) | Err(Error::NoEntry) => {}
                Err(_) => return Err(Failure::Authentication),
            }
        }
        Ok(())
    }
}

fn cipher(bytes: &[u8]) -> Result<LessSafeKey> {
    UnboundKey::new(&AES_256_GCM, bytes)
        .map(LessSafeKey::new)
        .map_err(|_| Failure::Authentication)
}

fn seal(key: &[u8], aad: &[u8], auth: &Credentials) -> Result<Vec<u8>> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Failure::Authentication)?;
    let mut data = Zeroizing::new(
        serde_json::to_vec(&(&auth.username, auth.password.as_str()))
            .map_err(|_| Failure::Authentication)?,
    );
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut *data,
        )
        .map_err(|_| Failure::Authentication)?;
    Ok([nonce.as_slice(), data.as_slice()].concat())
}

fn open(key: &[u8], aad: &[u8], sealed: &mut [u8]) -> Result<Credentials> {
    let (nonce, data) = sealed
        .split_at_mut_checked(12)
        .ok_or(Failure::Authentication)?;
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| Failure::Authentication)?;
    let data = cipher(key)?
        .open_in_place(nonce, Aad::from(aad), data)
        .map_err(|_| Failure::Authentication)?;
    let (username, password): (String, String) =
        serde_json::from_slice(data).map_err(|_| Failure::Authentication)?;
    Ok(Credentials {
        username,
        password: Zeroizing::new(password),
    })
}

pub(super) fn load(profile: &Profile) -> Result<Option<Connection>> {
    let vault = Vault::new(profile)?;
    let mut sealed = match vault.record.get_secret() {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(Error::NoEntry) => return Ok(None),
        Err(_) => return Err(Failure::Authentication),
    };
    let key = Zeroizing::new(
        vault
            .key
            .get_secret()
            .map_err(|_| Failure::Authentication)?,
    );
    let auth = open(&key, &vault.aad, &mut sealed)?;
    match &profile.destination {
        Destination::WebDav(url) => Connection::webdav(url, auth).map(Some),
        Destination::S3(config) => Connection::s3(config.clone(), auth).map(Some),
        Destination::Folder(_) => Err(Failure::Profile),
    }
}

/// Key and sealed record straight from the vault, without opening them, for a
/// loader that runs under a different OS keyring.
#[cfg(target_os = "linux")]
pub(super) fn sealed_material(profile: &Profile) -> Result<Option<super::SealedMaterial>> {
    let vault = Vault::new(profile)?;
    let record = match vault.record.get_secret() {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(Error::NoEntry) => return Ok(None),
        Err(_) => return Err(Failure::Authentication),
    };
    let key = Zeroizing::new(
        vault
            .key
            .get_secret()
            .map_err(|_| Failure::Authentication)?,
    );
    Ok(Some(super::SealedMaterial { key, record }))
}

impl Profile {
    pub(crate) fn remember(&self, connection: Option<&Connection>) -> Result<()> {
        if matches!(self.destination, Destination::Folder(_)) {
            return Ok(());
        }
        let vault = Vault::new(self)?;
        let Some(connection) = connection else {
            return vault.remove();
        };
        if self.destination != connection.destination {
            return Err(Failure::Profile);
        }
        let auth = connection.auth.as_ref().ok_or(Failure::Authentication)?;
        let key = match vault.key.get_secret() {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(Error::NoEntry) => {
                let mut key = Zeroizing::new(vec![0; 32]);
                SystemRandom::new()
                    .fill(&mut key)
                    .map_err(|_| Failure::Authentication)?;
                vault
                    .key
                    .set_secret(&key)
                    .map_err(|_| Failure::Authentication)?;
                key
            }
            Err(_) => return Err(Failure::Authentication),
        };
        vault
            .record
            .set_secret(&seal(&key, &vault.aad, auth)?)
            .map_err(|_| Failure::Authentication)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_bound_to_storage() {
        let auth = Credentials {
            username: "test-account".into(),
            password: Zeroizing::new("test-secret".into()),
        };
        let key = [7; 32];
        let bytes = seal(&key, b"storage", &auth).unwrap();
        assert_ne!(bytes, seal(&key, b"storage", &auth).unwrap());
        assert!(open(&key, b"other", &mut bytes.clone()).is_err());
        assert!(open(&key, b"storage", &mut bytes[..10].to_vec()).is_err());
        let result = open(&key, b"storage", &mut bytes.clone()).unwrap();
        assert_eq!(result.username, auth.username);
        assert_eq!(result.password.as_str(), auth.password.as_str());
    }
}
