//! Launcher-wide named storage profiles. Per-instance and per-player save
//! namespaces are independent of which profile is currently selected.
use super::{Destination, Failure, Result, archive};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const FILE_LIMIT: u64 = 512 * 1024;
pub(crate) const MAX_PROFILES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    pub id: Uuid,
    pub name: String,
    pub destination: Destination,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Catalog {
    pub profiles: Vec<Profile>,
    pub active: Option<Uuid>,
}

fn catalog_path() -> PathBuf {
    crate::utils::file_ops::bmcbl_subdir("cloud-saves").join("connections.v2.json")
}

fn read<T: DeserializeOwned>(path: &Path, limit: u64) -> Result<Option<T>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let raw = archive::regular_file(path)?;
    if raw.metadata()?.len() > limit {
        return Err(Failure::Limit);
    }
    serde_json::from_reader(raw.take(limit + 1))
        .map(Some)
        .map_err(|_| Failure::Storage)
}

impl Catalog {
    pub fn load() -> Result<Self> {
        Self::read(&catalog_path())
    }

    fn read(path: &Path) -> Result<Self> {
        let catalog = match read(path, FILE_LIMIT)? {
            Some(value) => value,
            None => Self::previous(path.parent().ok_or(Failure::Storage)?)?,
        };
        catalog.validated()
    }

    fn previous(dir: &Path) -> Result<Self> {
        // Migrate only files owned by the old BMCBL experiment. Never probe
        // endpoints, remove legacy files, or make any imported profile active.
        let iter = match fs::read_dir(dir) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            other => other?,
        };
        archive::check_folder(dir)?;
        let mut paths = Vec::new();
        for path in iter.take(1024) {
            let entry = path?;
            let file = entry.file_name();
            let Some(text) = file.to_str().and_then(|s| s.strip_suffix(".json")) else {
                continue;
            };
            if text.len() == 24 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
                paths.push(entry.path());
            }
        }
        paths.sort_unstable();
        let mut profiles: Vec<Profile> = Vec::new();
        for p in paths {
            let Ok(Some(Some(destination))) = read::<Option<Destination>>(&p, 16384) else {
                continue;
            };
            let Ok(destination) = destination.normalized() else {
                continue;
            };
            if profiles
                .iter()
                .any(|record| record.destination == destination)
            {
                continue;
            }
            let desc = match &destination {
                Destination::Folder(_) => "Folder",
                Destination::WebDav(_) => "WebDAV",
                Destination::S3(_) => continue,
            };
            profiles.push(Profile {
                id: Uuid::new_v4(),
                name: format!("{desc} {}", profiles.len() + 1),
                destination,
            });
            if profiles.len() == MAX_PROFILES {
                break;
            }
        }
        Ok(Self {
            profiles,
            active: None,
        })
    }

    fn validated(mut self) -> Result<Self> {
        if self.profiles.len() > MAX_PROFILES {
            return Err(Failure::Limit);
        }
        let mut unique_names = HashSet::new();
        let mut unique_ids = HashSet::new();
        for profile in &mut self.profiles {
            profile.name = name(&profile.name)?;
            if profile.id.is_nil()
                || !unique_ids.insert(profile.id)
                || !unique_names.insert(profile.name.to_lowercase())
            {
                return Err(Failure::Profile);
            }
            profile.destination = profile.destination.clone().normalized()?;
        }
        if self.active.is_some_and(|id| !unique_ids.contains(&id)) {
            return Err(Failure::Profile);
        }
        Ok(self)
    }

    pub fn selected(&self) -> Option<&Profile> {
        self.profiles
            .iter()
            .find(|profile| Some(profile.id) == self.active)
    }

    pub fn edit(&mut self, id: Option<Uuid>, raw: &str, destination: Destination) -> Result<()> {
        let name = name(raw)?;
        let destination = destination.normalized()?;
        if self
            .profiles
            .iter()
            .any(|p| Some(p.id) != id && p.name.to_lowercase() == name.to_lowercase())
        {
            return Err(Failure::Profile);
        }
        if let Some(id) = id {
            let row = self
                .profiles
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or(Failure::Profile)?;
            row.name = name;
            row.destination = destination;
        } else {
            if self.profiles.len() >= MAX_PROFILES {
                return Err(Failure::Limit);
            }
            self.profiles.push(Profile {
                id: Uuid::new_v4(),
                name,
                destination,
            });
        }
        Ok(())
    }

    pub fn select(&mut self, id: Option<Uuid>) -> Result<()> {
        if id.is_some_and(|id| !self.profiles.iter().any(|p| p.id == id)) {
            return Err(Failure::Profile);
        }
        self.active = id;
        Ok(())
    }

    pub fn remove(&mut self, id: Uuid) {
        self.profiles.retain(|p| p.id != id);
        if self.active == Some(id) {
            self.active = None;
        }
    }

    /// Explicit local preferences only. Credentials never enter this type.
    pub fn save(&self) -> Result<()> {
        self.write(&catalog_path())
    }

    fn write(&self, path: &Path) -> Result<()> {
        let checked = self.clone().validated()?;
        if path.exists() {
            archive::check_file(path)?;
        }
        crate::core::version::game_info::write_json_atomically(path, &checked)
            .map_err(|_| Failure::Storage)
    }
}

fn name(raw: &str) -> Result<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().count() > 48 || raw.chars().any(char::is_control) {
        return Err(Failure::Profile);
    }
    Ok(raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::minecraft::cloud_saves::S3Config;

    #[test]
    fn old_profiles_migrate_without_activating_or_touching_storage() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..2 {
            fs::write(
                dir.path().join(format!("{index:024}.json")),
                br#"{"web_dav":"https://host.example.invalid/saves/"}"#,
            )
            .unwrap();
        }
        let file = dir.path().join("connections.v2.json");
        let loaded = Catalog::read(&file).unwrap();
        assert_eq!(loaded.profiles.len(), 1);
        assert!(loaded.active.is_none());
        assert!(!file.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn multiple_named_providers_persist_and_remove_without_touching_remote() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("connections.v2.json");
        let mut rows = Catalog::read(&file).unwrap();
        assert_eq!(rows, Catalog::default());
        rows.edit(
            None,
            "Server",
            Destination::WebDav("https://dav.example.invalid/saves/".into()),
        )
        .unwrap();
        rows.edit(
            None,
            "Home folder",
            Destination::Folder(dir.path().join("may-be-absent")),
        )
        .unwrap();
        rows.edit(
            None,
            "Lab S3",
            Destination::S3(S3Config {
                endpoint: "https://s3.example.invalid".into(),
                bucket: "cloud-snapshots".into(),
                region: "us-east-1".into(),
                prefix: "backups/friends".into(),
                path_style: true,
            }),
        )
        .unwrap();
        assert!(rows.selected().is_none());
        let current = rows.profiles[2].id;
        rows.select(Some(current)).unwrap();
        rows.write(&file).unwrap();
        assert_eq!(rows, Catalog::read(&file).unwrap());
        assert!(
            !String::from_utf8(fs::read(&file).unwrap())
                .unwrap()
                .contains("password")
        );
        assert_eq!(
            rows.edit(None, "SERVER", rows.profiles[1].destination.clone()),
            Err(Failure::Profile)
        );
        rows.remove(current);
        assert!(rows.selected().is_none());
        assert_eq!(rows.profiles.len(), 2);
    }
}
