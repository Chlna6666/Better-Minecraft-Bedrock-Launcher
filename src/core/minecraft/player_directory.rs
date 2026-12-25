//! Identity of a Minecraft Bedrock GDK player directory. A directory ID is
//! a storage key, not the Xbox user ID which launchers use for authentication.
use std::collections::HashMap;
use std::fs;
use std::io::Read as _;
use std::path::Path;

use super::paths::GameTargetDir;

const OPTIONS_MAX_BYTES: u64 = 128 * 1024;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum RecordedXuid {
    #[default]
    Missing,
    Value(u64),
    Invalid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Identity {
    Shared,
    Unknown,
    Xbox(u64),
    Conflict,
}

impl Identity {
    pub(crate) fn xuid(self) -> Option<u64> {
        match self {
            Self::Xbox(xuid) => Some(xuid),
            Self::Shared | Self::Unknown | Self::Conflict => None,
        }
    }
}

pub(crate) fn is_shared(folder: &str) -> bool {
    folder.eq_ignore_ascii_case("shared")
}

/// Observed on Bedrock GDK release and preview: FNV-1 (multiply, then XOR)
/// over the decimal ASCII representation of the Xbox ID.
pub(crate) fn folder_id(xuid: u64) -> u64 {
    xuid.to_string()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            hash.wrapping_mul(0x0100_0000_01b3) ^ u64::from(byte)
        })
}

/// Directory evidence is hashed/validated once when its filesystem snapshot is read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Evidence {
    folder: Option<u64>,
    identity: Identity,
}

impl Evidence {
    pub(crate) fn new(folder: &str, recorded: RecordedXuid) -> Self {
        let numeric = folder.parse::<u64>().ok();
        let identity = if is_shared(folder) {
            Identity::Shared
        } else {
            match recorded {
                RecordedXuid::Invalid | RecordedXuid::Value(0) => Identity::Conflict,
                RecordedXuid::Value(xuid) if numeric.is_some_and(|id| folder_id(xuid) != id) => {
                    Identity::Conflict
                }
                RecordedXuid::Value(xuid) => Identity::Xbox(xuid),
                RecordedXuid::Missing => Identity::Unknown,
            }
        };
        Self {
            folder: numeric,
            identity,
        }
    }

    pub(crate) fn matches(self, xuid: u64) -> bool {
        match self.identity {
            Identity::Xbox(id) => id == xuid,
            Identity::Unknown => self.folder == Some(folder_id(xuid)),
            Identity::Shared | Identity::Conflict => false,
        }
    }

    pub(crate) fn identity(self) -> Identity {
        self.identity
    }
}

pub(crate) struct AccountIndex<Name> {
    // Some(None) records a collision; missing key is simply an unknown folder.
    by_folder: HashMap<u64, Option<u64>>,
    names: HashMap<u64, Name>,
}

impl<Name> Default for AccountIndex<Name> {
    fn default() -> Self {
        Self {
            by_folder: HashMap::new(),
            names: HashMap::new(),
        }
    }
}

impl<Name> AccountIndex<Name> {
    pub(crate) fn new(accounts: impl IntoIterator<Item = (u64, Name)>) -> Self {
        let mut index = Self::default();
        for (xuid, name) in accounts {
            if xuid == 0 || index.names.contains_key(&xuid) {
                continue;
            }
            index.names.insert(xuid, name);
            index
                .by_folder
                .entry(folder_id(xuid))
                .and_modify(|previous| {
                    if *previous != Some(xuid) {
                        *previous = None;
                    }
                })
                .or_insert(Some(xuid));
        }
        index
    }

    pub(crate) fn resolve(&self, evidence: Evidence) -> Identity {
        if matches!(evidence.identity, Identity::Shared | Identity::Conflict) {
            return evidence.identity;
        }
        match evidence.folder.and_then(|id| self.by_folder.get(&id)) {
            Some(Some(xuid)) => {
                if evidence
                    .identity
                    .xuid()
                    .is_some_and(|recorded| recorded != *xuid)
                {
                    Identity::Conflict
                } else {
                    Identity::Xbox(*xuid)
                }
            }
            Some(None) => Identity::Conflict,
            None => evidence.identity,
        }
    }

    pub(crate) fn known_accounts(&self) -> impl Iterator<Item = (u64, &Name)> {
        self.names.iter().filter_map(|(&xuid, name)| {
            (self.by_folder.get(&folder_id(xuid)) == Some(&Some(xuid))).then_some((xuid, name))
        })
    }

    pub(crate) fn name(&self, xuid: u64) -> Option<&Name> {
        self.names.get(&xuid)
    }
}

/// Read the account marker without following symlinks or reading other game data.
pub(crate) fn read_recorded_xuid(root: &Path) -> RecordedXuid {
    read_options_xuid(root).unwrap_or_default()
}

fn read_options_xuid(root: &Path) -> Option<RecordedXuid> {
    let mut path = root.to_path_buf();
    for component in [
        "",
        "games",
        "com.mojang",
        GameTargetDir::MinecraftPe.name(),
        "options.txt",
    ] {
        if !component.is_empty() {
            path.push(component);
        }
        let metadata = fs::symlink_metadata(&path).ok()?;
        if metadata.file_type().is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            if metadata.file_attributes() & 0x400 != 0 {
                return None;
            }
        }
        if component == "options.txt" {
            if !metadata.is_file() || metadata.len() > OPTIONS_MAX_BYTES {
                return None;
            }
        } else if !metadata.is_dir() {
            return None;
        }
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(OPTIONS_MAX_BYTES + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() as u64 > OPTIONS_MAX_BYTES {
        return None;
    }
    Some(parse_last_xuid(&data))
}

fn parse_last_xuid(data: &[u8]) -> RecordedXuid {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let mut recorded = None;
    for line in data.split(|&byte| byte == b'\n') {
        let Some(raw) = line.strip_prefix(b"last_xuid:") else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(raw) else {
            return RecordedXuid::Invalid;
        };
        let text = text.trim();
        // A blank/zero entry is how the game can represent a signed-out player.
        if text.is_empty() || text == "0" {
            continue;
        }
        if !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return RecordedXuid::Invalid;
        }
        let Ok(xuid) = text.parse::<u64>() else {
            return RecordedXuid::Invalid;
        };
        if xuid == 0 || recorded.is_some_and(|previous| previous != xuid) {
            return RecordedXuid::Invalid;
        }
        recorded = Some(xuid);
    }
    recorded.map_or(RecordedXuid::Missing, RecordedXuid::Value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const XUID: u64 = 2_535_400_000_000_001;
    const FOLDER: &str = "4056178331780759439";

    #[test]
    fn folder_identity_works_without_a_signed_in_account() {
        assert_eq!(folder_id(XUID), FOLDER.parse::<u64>().unwrap());
        let index = AccountIndex::<&str>::default();
        assert_eq!(
            index
                .resolve(Evidence::new(FOLDER, RecordedXuid::Value(XUID)))
                .xuid(),
            Some(XUID)
        );
        assert_eq!(
            index
                .resolve(Evidence::new(FOLDER, RecordedXuid::Missing))
                .xuid(),
            None
        );
    }

    #[test]
    fn preindexed_accounts_match_without_options_and_conflicts_never_guess() {
        let index = AccountIndex::new([(XUID, "first"), (XUID, "duplicate")]);
        assert_eq!(
            index.resolve(Evidence::new(FOLDER, RecordedXuid::Missing)),
            Identity::Xbox(XUID)
        );
        assert_eq!(index.name(XUID), Some(&"first"));
        assert_eq!(
            index.resolve(Evidence::new(FOLDER, RecordedXuid::Value(XUID + 1))),
            Identity::Conflict
        );
        assert_eq!(
            index.resolve(Evidence::new(FOLDER, RecordedXuid::Invalid)),
            Identity::Conflict
        );
        assert_eq!(
            index.resolve(Evidence::new("sHaReD", RecordedXuid::Value(XUID))),
            Identity::Shared
        );
        assert_eq!(
            index.resolve(Evidence::new("custom", RecordedXuid::Value(XUID))),
            Identity::Xbox(XUID)
        );
        assert_eq!(
            index.resolve(Evidence::new("custom", RecordedXuid::Missing)),
            Identity::Unknown
        );
        let mut ambiguous = index;
        ambiguous.by_folder.insert(folder_id(XUID), None);
        assert_eq!(
            ambiguous.resolve(Evidence::new(FOLDER, RecordedXuid::Missing)),
            Identity::Conflict
        );
    }
}
