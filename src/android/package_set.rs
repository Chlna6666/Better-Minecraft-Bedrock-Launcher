//! Policy for a locally selected Android package set. The OS/package verifier
//! must supply the identity and certificate digests for each immutable artifact.
//! This policy does not parse, verify, install, launch, or grant rights to an APK.

use std::collections::BTreeSet;

use super::instances::Abi;

pub const MINECRAFT_PACKAGE: &str = "com.mojang.minecraftpe";
pub type Certificate = [u8; 32];

#[derive(Clone, Debug)]
pub struct Artifact {
    pub kind: ArtifactKind,
    pub package: String,
    pub version_code: u64,
    pub version_name: Option<String>,
    pub current_signers: Vec<Certificate>,
    pub native_abis: Vec<Abi>,
}

#[derive(Clone, Debug)]
pub enum ArtifactKind {
    Base,
    Split(String),
}

#[derive(Debug, Eq, PartialEq)]
pub struct PackageSet {
    pub version_name: String,
    pub version_code: u64,
    pub selected_abi: Abi,
}

#[derive(Debug, Eq, PartialEq)]
pub enum InvalidPackageSet {
    TooManyArtifacts,
    MissingBase,
    DuplicateBase,
    InvalidSplit,
    WrongPackage,
    InvalidVersion,
    MixedVersions,
    UntrustedSigner,
    NoCompatibleAbi,
}

fn bounded_signers(certificates: &[Certificate]) -> Option<BTreeSet<Certificate>> {
    if !(1..=8).contains(&certificates.len()) {
        return None;
    }
    let set: BTreeSet<_> = certificates.iter().copied().collect();
    (set.len() == certificates.len()).then_some(set)
}

/// Requires the exact current signer set of an independently trusted build.
/// Rotation is deliberately not inferred from untrusted base/split metadata.
pub fn validate_package_set(
    artifacts: &[Artifact],
    trusted_signers: &[Certificate],
    device_abis: &[Abi],
) -> Result<PackageSet, InvalidPackageSet> {
    use InvalidPackageSet::*;
    if artifacts.len() > 64 {
        return Err(TooManyArtifacts);
    }
    let trusted = bounded_signers(trusted_signers).ok_or(UntrustedSigner)?;
    let mut bases = artifacts
        .iter()
        .filter(|artifact| matches!(artifact.kind, ArtifactKind::Base));
    let base = bases.next().ok_or(MissingBase)?;
    if bases.next().is_some() {
        return Err(DuplicateBase);
    }
    let version_name = base
        .version_name
        .as_ref()
        .filter(|name| {
            !name.trim().is_empty() && name.len() <= 128 && !name.contains(char::is_control)
        })
        .ok_or(InvalidVersion)?;
    if base.version_code == 0 {
        return Err(InvalidVersion);
    }

    let mut splits = BTreeSet::new();
    let mut abis = BTreeSet::new();
    for artifact in artifacts {
        if artifact.package != MINECRAFT_PACKAGE {
            return Err(WrongPackage);
        }
        if artifact.version_code != base.version_code {
            return Err(MixedVersions);
        }
        if bounded_signers(&artifact.current_signers).as_ref() != Some(&trusted) {
            return Err(UntrustedSigner);
        }
        if let ArtifactKind::Split(name) = &artifact.kind {
            if name.is_empty()
                || name.len() > 128
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'_')
                || !splits.insert(name)
            {
                return Err(InvalidSplit);
            }
        }
        abis.extend(artifact.native_abis.iter().copied());
    }
    let selected_abi = device_abis
        .iter()
        .copied()
        .find(|abi| abis.contains(abi))
        .ok_or(NoCompatibleAbi)?;
    Ok(PackageSet {
        version_name: version_name.to_owned(),
        version_code: base.version_code,
        selected_abi,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIGNER: Certificate = [7; 32];
    const OTHER: Certificate = [8; 32];

    fn package() -> [Artifact; 2] {
        [
            Artifact {
                kind: ArtifactKind::Base,
                package: MINECRAFT_PACKAGE.to_owned(),
                version_code: 42,
                version_name: Some("1.26.60".into()),
                current_signers: vec![SIGNER],
                native_abis: vec![Abi::Arm64V8a],
            },
            Artifact {
                kind: ArtifactKind::Split("config.x86_64".into()),
                package: MINECRAFT_PACKAGE.to_owned(),
                version_code: 42,
                version_name: None,
                current_signers: vec![SIGNER],
                native_abis: vec![Abi::X86_64],
            },
        ]
    }

    #[test]
    fn native_abi_priority_combines_base_and_splits() {
        let out =
            validate_package_set(&package(), &[SIGNER], &[Abi::X86_64, Abi::Arm64V8a]).unwrap();
        assert_eq!(out.selected_abi, Abi::X86_64);
        assert_eq!(out.version_code, 42);
    }

    #[test]
    fn rejects_absent_base_and_unsupported_abi() {
        let artifacts = package();
        assert_eq!(
            validate_package_set(&artifacts[1..], &[SIGNER], &[Abi::X86_64]),
            Err(InvalidPackageSet::MissingBase)
        );
        assert_eq!(
            validate_package_set(&artifacts, &[SIGNER], &[Abi::ArmeabiV7a]),
            Err(InvalidPackageSet::NoCompatibleAbi)
        );
    }

    #[test]
    fn rejects_substituted_or_mixed_version_splits() {
        let mut artifacts = package();
        artifacts[1].current_signers.push(OTHER);
        assert_eq!(
            validate_package_set(&artifacts, &[SIGNER], &[Abi::X86_64]),
            Err(InvalidPackageSet::UntrustedSigner)
        );
        artifacts[1].current_signers = vec![SIGNER];
        artifacts[1].version_code -= 1;
        assert_eq!(
            validate_package_set(&artifacts, &[SIGNER], &[Abi::X86_64]),
            Err(InvalidPackageSet::MixedVersions)
        );
    }

    #[test]
    fn rejects_mislabeled_package_and_duplicate_splits() {
        let mut artifacts = package().to_vec();
        artifacts.push(artifacts[1].clone());
        assert_eq!(
            validate_package_set(&artifacts, &[SIGNER], &[Abi::X86_64]),
            Err(InvalidPackageSet::InvalidSplit)
        );
        artifacts.truncate(2);
        artifacts[1].package = "org.example.clone".into();
        assert_eq!(
            validate_package_set(&artifacts, &[SIGNER], &[Abi::X86_64]),
            Err(InvalidPackageSet::WrongPackage)
        );
    }
}
