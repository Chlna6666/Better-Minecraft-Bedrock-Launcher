use std::fmt;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

use bedrock_nbt::NbtTag;
use bedrock_world::version::{GameVersion, LevelVersion};
use serde_json::Value;
use zip::ZipArchive;

use super::{ImportTargetType, PackagePreview, entries};
use crate::core::minecraft::level;

// A preview only needs world settings. Keep reads bounded even when the archive is malformed.
const MAX_LEVEL_DAT_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WorldVersions {
    last_opened: Option<Version>,
    minimum_client: Option<Version>,
}

impl WorldVersions {
    pub(super) fn read(path: &Path) -> (Option<String>, Self) {
        Self::decode(File::open(path).ok())
    }

    pub(super) fn from_zip<R: Read + Seek>(
        archive: &mut ZipArchive<R>,
        root: &str,
    ) -> (Option<String>, Self) {
        let path = format!("{root}level.dat");
        let index = archive.index_for_name(&path).or_else(|| {
            (0..archive.len()).find(|&index| {
                entries::name_matches(archive, index, |name| entries::path_eq(name, &path))
            })
        });
        Self::decode(index.and_then(|index| archive.by_index(index).ok()))
    }

    fn decode(reader: Option<impl Read>) -> (Option<String>, Self) {
        let Some(reader) = reader else {
            return (None, Self::default());
        };
        let mut bytes = Vec::new();
        if !reader
            .take(MAX_LEVEL_DAT_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_ok_and(|length| length as u64 <= MAX_LEVEL_DAT_BYTES)
        {
            return (None, Self::default());
        }
        let Ok(document) = level::decode(&bytes) else {
            return (None, Self::default());
        };
        let name = match &document.root {
            NbtTag::Compound(root) => match root.get("LevelName") {
                Some(NbtTag::String(name)) => Some(name.clone()),
                _ => None,
            },
            _ => None,
        };
        let versions = LevelVersion::detect(&document)
            .ok()
            .map_or_else(Self::default, |version| Self {
                last_opened: version
                    .last_opened_with
                    .as_ref()
                    .and_then(Version::from_level),
                minimum_client: version
                    .minimum_compatible_client_version
                    .as_ref()
                    .and_then(Version::from_level),
            });
        (name, versions)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Version([u32; 4]);

impl Version {
    fn from_level(version: &GameVersion) -> Option<Self> {
        // The fifth NBT component has no equivalent in the installed product version.
        Self::from_components(
            version
                .components()
                .iter()
                .take(4)
                .map(|&part| u32::try_from(part).ok()),
        )
    }

    fn from_manifest(value: &Value) -> Option<Self> {
        if let Some(parts) = value.as_array() {
            return Self::from_components(
                parts.iter().map(|part| u32::try_from(part.as_u64()?).ok()),
            );
        }
        let raw = value.as_str()?;
        Self::parse(raw.split(['-', '+']).next()?)
    }

    pub(crate) fn installed(product: &str, package: &str) -> Option<Self> {
        if !package.is_empty()
            && product != package
            && let Some(version) = Self::parse(product)
        {
            return Some(version);
        }
        let mut version = Self::parse(if package.is_empty() { product } else { package })?;
        // Windows packages can encode patch and build together (1.26.4005.0).
        if let [1, minor, patch, 0] = version.0
            && (patch >= 1000 || (minor >= 26 && patch >= 100))
        {
            version.0[2] = patch / 100;
            version.0[3] = patch % 100;
        }
        Some(version)
    }

    fn parse(raw: &str) -> Option<Self> {
        Self::from_components(raw.trim().split('.').map(|part| part.parse().ok()))
    }

    pub(crate) fn matches_minimum(self, minimum: Self) -> bool {
        self >= minimum && self.0[..3] == minimum.0[..3]
    }

    pub(super) fn matches_release_without_build(self, version: Self) -> bool {
        self.0[3] == 0 && version.matches_minimum(self)
    }

    fn distance(self, other: Self) -> [u32; 4] {
        std::array::from_fn(|index| self.0[index].abs_diff(other.0[index]))
    }

    fn from_components(mut parts: impl Iterator<Item = Option<u32>>) -> Option<Self> {
        let major = parts.next()??;
        let minor = parts.next()??;
        let patch = parts.next().unwrap_or(Some(0))?;
        let build = parts.next();
        if parts.next().is_some() {
            return None;
        }
        match major {
            0..=1 if major > 0 || minor > 0 || patch > 0 => {
                Some(Self([major, minor, patch, build.unwrap_or(Some(0))?]))
            }
            // The release name omits the leading 1 from the engine version since 26.0.
            26.. if build.is_none() => Some(Self([1, major, minor, patch])),
            _ => None,
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch, build] = self.0;
        write!(f, "{major}.{minor}.{patch}")?;
        if build > 0 {
            write!(f, ".{build}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Requirements {
    pub(crate) last_opened: Option<Version>,
    pub(crate) minimum_client: Option<Version>,
    pub(crate) template_base: Option<Version>,
    pub(crate) minimum_engine: Option<Version>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Compatibility {
    SameWorldVersion,
    MeetsRequirements,
    NewerThanMinimum,
    NewerThanWorld,
    OlderThanWorld,
    Unknown,
    BelowMinimum,
}

impl Requirements {
    pub(crate) fn include(&mut self, preview: &PackagePreview) {
        self.last_opened = self.last_opened.max(preview.world_versions.last_opened);
        self.minimum_client = self
            .minimum_client
            .max(preview.world_versions.minimum_client);
        if let Some(header) = preview
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.header.as_ref())
        {
            if preview.kind == ImportTargetType::WorldTemplate.label_key() {
                self.template_base = self.template_base.max(
                    header
                        .base_game_version
                        .as_ref()
                        .and_then(Version::from_manifest),
                );
            }
            self.minimum_engine = self.minimum_engine.max(
                header
                    .min_engine_version
                    .as_ref()
                    .and_then(Version::from_manifest),
            );
        }
        if let Some(packs) = &preview.sub_packs {
            for pack in packs {
                self.include(pack);
            }
        }
    }

    fn minimum(self) -> Option<Version> {
        self.minimum_client
            .max(self.template_base)
            .max(self.minimum_engine)
    }

    pub(crate) fn assess(self, target: Option<Version>) -> Compatibility {
        let Some(target) = target else {
            return Compatibility::Unknown;
        };
        let minimum = self.minimum();
        if minimum.is_some_and(|minimum| target < minimum) {
            return Compatibility::BelowMinimum;
        }
        match self.last_opened.map(|world| target.cmp(&world)) {
            Some(std::cmp::Ordering::Equal) => Compatibility::SameWorldVersion,
            Some(std::cmp::Ordering::Greater) => Compatibility::NewerThanWorld,
            Some(std::cmp::Ordering::Less) => Compatibility::OlderThanWorld,
            None if minimum.is_some_and(|minimum| target > minimum) => {
                Compatibility::NewerThanMinimum
            }
            None if minimum.is_some() => Compatibility::MeetsRequirements,
            None => Compatibility::Unknown,
        }
    }

    pub(crate) fn target_version(self) -> Option<Version> {
        self.last_opened.max(self.minimum())
    }

    pub(crate) fn match_priority(self, version: Option<Version>) -> Option<u8> {
        let version = version?;
        if self.minimum().is_some_and(|minimum| version < minimum) {
            return None;
        }
        if self.last_opened == Some(version) {
            Some(0)
        } else if self
            .minimum_client
            .is_some_and(|minimum| version.matches_minimum(minimum))
        {
            Some(1)
        } else if self.last_opened.is_none()
            && self.minimum_client.is_none()
            && self.minimum().is_some()
        {
            Some(2)
        } else {
            None
        }
    }

    pub(crate) fn matches_preferred(self, version: Option<Version>) -> bool {
        let priority = self.match_priority(version);
        if self.last_opened.is_some() {
            priority == Some(0)
        } else {
            priority.is_some()
        }
    }

    pub(crate) fn order_key(
        self,
        version: Option<Version>,
        isolated: bool,
        preview: bool,
    ) -> impl Ord {
        let priority = self.match_priority(version).unwrap_or(3);
        let reference = if priority == 1 {
            self.minimum_client
        } else {
            self.target_version()
        };
        let distance = version
            .zip(reference)
            .map(|(version, target)| version.distance(target));
        (
            priority,
            isolated,
            version.is_none(),
            distance,
            version < reference,
            preview,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_engine_release_and_windows_package_versions() {
        let expected = Version::parse("1.26.40.5");
        assert_eq!(Version::installed("1.26.40.5", "1.26.4005.0"), expected);
        assert_eq!(Version::installed("1.26.4005.0", "1.26.4005.0"), expected);
        assert_eq!(Version::installed("1.26.4005.0", ""), expected);
        assert_eq!(Version::parse("26.40.5"), expected);
        assert!(Version::parse("0.16.0") < Version::parse("1.0.0"));
        assert_eq!(Version::parse("0.0.0"), None);
        assert_eq!(Version::from_manifest(&json!([1, 26, 40, 5])), expected);
        assert_eq!(
            Version::from_manifest(&json!("1.26.40+metadata")),
            Version::parse("26.40")
        );
        assert_eq!(Version::from_manifest(&json!("*")), None);
        assert_eq!(Version::from_manifest(&json!([1, -26, 40])), None);
    }

    #[test]
    fn prefers_last_opened_then_minimum_client_with_pack_floor() {
        let mut requirements = Requirements {
            last_opened: Version::parse("1.26.65.1"),
            minimum_client: Version::parse("1.26.60"),
            ..Requirements::default()
        };
        let instances = [
            (Version::parse("1.26.40.5"), false),
            (Version::parse("1.26.70.21"), true),
            (Version::parse("1.26.60.5"), false),
            (Version::parse("1.26.65.1"), false),
        ];
        assert_eq!(requirements.match_priority(instances[3].0), Some(0));
        assert_eq!(requirements.match_priority(instances[2].0), Some(1));
        assert_eq!(requirements.match_priority(instances[1].0), None);
        assert!(
            requirements.order_key(instances[3].0, true, false)
                < requirements.order_key(instances[2].0, false, false)
        );
        assert!(
            requirements.order_key(instances[2].0, true, false)
                < requirements.order_key(instances[0].0, false, false)
        );
        assert!(
            requirements.order_key(instances[0].0, false, false)
                < requirements.order_key(instances[1].0, true, true)
        );
        assert!(
            requirements.order_key(instances[1].0, false, true)
                < requirements.order_key(instances[0].0, false, false)
        );
        assert_eq!(
            requirements.assess(instances[2].0),
            Compatibility::OlderThanWorld
        );
        assert_eq!(
            requirements.assess(instances[0].0),
            Compatibility::BelowMinimum
        );
        requirements.minimum_engine = Version::parse("1.26.70");
        assert_eq!(requirements.match_priority(instances[3].0), None);
        assert_eq!(requirements.match_priority(instances[2].0), None);
    }
}
