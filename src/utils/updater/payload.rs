//! Only release metadata from GitHub's API supplies the hashes. A mirror may
//! transport the bytes, but it cannot supply the digest used to accept them.
use super::{GitHubAsset, WindowsUpdate, WindowsUpdateArchitecture};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufRead, Read, Seek, Write};
use std::path::Path;
use tempfile::NamedTempFile;

const MAX_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const STAGE_PREFIX: &str = ".bmcbl-update-";

impl WindowsUpdateArchitecture {
    pub(super) const fn current() -> Option<Self> {
        // The launcher may itself be a translated x64 process on Windows ARM.
        // Use the compilation target, never the native CPU or game package.
        #[cfg(target_arch = "x86_64")]
        return Some(Self::X64);
        #[cfg(target_arch = "aarch64")]
        return Some(Self::Arm64);
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        return None;
    }

    const fn prefix(self) -> &'static str {
        match self {
            Self::X64 => "BMCBL-x86_64-",
            Self::Arm64 => "BMCBL-aarch64-",
        }
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::X64 => ".windows.x64.zst",
            Self::Arm64 => ".windows.arm64.zst",
        }
    }

    const fn machine(self) -> u16 {
        match self {
            Self::X64 => 0x8664,
            Self::Arm64 => 0xaa64,
        }
    }

    fn name(self, tag: &str) -> String {
        format!("{}{tag}{}", self.prefix(), self.suffix())
    }

    fn accepts_name(self, filename: &str) -> bool {
        if !canonical_name(filename) {
            return false;
        }
        let Some(name) = filename.strip_prefix(self.prefix()) else {
            return false;
        };
        name.strip_suffix(self.suffix())
            .or_else(|| {
                // The 0.3.0 migration name always describes x86_64.
                (self == Self::X64)
                    .then(|| name.strip_suffix(".windows.zst"))
                    .flatten()
            })
            .is_some_and(valid_tag)
    }
}

impl WindowsUpdate {
    fn from_asset(asset: &GitHubAsset, architecture: WindowsUpdateArchitecture) -> Option<Self> {
        let digest = asset.digest.as_ref()?.strip_prefix("sha256:")?;
        (architecture.accepts_name(&asset.name)
            && asset.size > 0
            && asset.size <= MAX_BYTES
            && digest.len() == 64
            && digest.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| Self {
            architecture,
            asset_name: asset.name.clone(),
            size: asset.size,
            sha256: digest.to_ascii_lowercase(),
        })
    }

    fn verify(&self, file: &mut File) -> Result<()> {
        ensure!(
            self.size > 0 && self.size <= MAX_BYTES && self.size == file.metadata()?.len(),
            "unexpected update length"
        );
        file.rewind()?;
        let mut hash = Sha256::new();
        let mut buf = [0u8; 32768];
        let mut reader = file.take(self.size + 1);
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        ensure!(
            hex::encode(hash.finalize()) == self.sha256,
            "update SHA-256 mismatch"
        );
        file.rewind()?;
        Ok(())
    }
}

fn canonical_name(name: &str) -> bool {
    name.bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"._-+".contains(&c))
}

fn valid_tag(tag: &str) -> bool {
    canonical_name(tag)
        && tag
            .strip_prefix('v')
            .is_some_and(|v| semver::Version::parse(v).is_ok())
}

pub(super) fn select<'a>(
    tag: &str,
    assets: &'a [GitHubAsset],
    architecture: WindowsUpdateArchitecture,
) -> Option<(&'a GitHubAsset, WindowsUpdate)> {
    if !valid_tag(tag) {
        return None;
    }
    let name = architecture.name(tag);
    let unique = |name: &str| {
        let mut matching = assets.iter().filter(|asset| asset.name == name);
        let first = matching.next();
        (first, matching.next().is_none())
    };
    let (canonical, unambiguous) = unique(&name);
    let asset = match (canonical, unambiguous) {
        (Some(asset), true) => asset,
        (None, true) if architecture == WindowsUpdateArchitecture::X64 => {
            let legacy = format!("BMCBL-x86_64-{tag}.windows.zst");
            let (legacy, unique) = unique(&legacy);
            legacy.filter(|_| unique)?
        }
        _ => return None,
    };
    // Never silently fall back from a malformed/duplicated new asset to the
    // legacy alias. An ARM64 updater cannot select that alias at all.
    Some((asset, WindowsUpdate::from_asset(asset, architecture)?))
}

impl WindowsUpdate {
    pub(super) fn accepts(&self, filename: &str) -> bool {
        WindowsUpdateArchitecture::current() == Some(self.architecture)
            && self.asset_name == filename
            && self.architecture.accepts_name(filename)
    }
    /// Stream directly to a same-directory staging file. Nothing touches the
    /// running image until transport, decoded bytes and PE/platform all pass.
    pub(super) fn stage(&self, source: &Path, destination: &Path) -> Result<NamedTempFile> {
        let architecture =
            WindowsUpdateArchitecture::current().context("unsupported launcher architecture")?;
        self.stage_for(source, destination, architecture)
    }

    fn stage_for(
        &self,
        source: &Path,
        destination: &Path,
        architecture: WindowsUpdateArchitecture,
    ) -> Result<NamedTempFile> {
        ensure!(
            self.architecture == architecture && architecture.accepts_name(&self.asset_name),
            "update package architecture does not match launcher"
        );
        verify_image(&mut File::open(destination)?, architecture)
            .context("installed executable architecture does not match launcher")?;
        let mut input = File::open(source)?;
        let mut stage = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .suffix(".tmp")
            .tempfile_in(
                destination
                    .parent()
                    .context("missing update target directory")?,
            )?;
        self.verify(&mut input)?;
        let mut header = [0; 18];
        input.read_exact(&mut header)?;
        let size = zstd::zstd_safe::get_frame_content_size(&header)
            .ok()
            .flatten()
            .context("missing zstd content size")?;
        ensure!(
            (1..=MAX_BYTES).contains(&size),
            "executable size out of bounds"
        );
        input.rewind()?;
        let mut decoder = zstd::stream::read::Decoder::new(input)?.single_frame();
        decoder.window_log_max(26)?;
        let count = io::copy(&mut (&mut decoder).take(size + 1), &mut stage)?;
        ensure!(count == size, "unexpected decoded executable length");
        decoder.finish_frame()?;
        ensure!(
            decoder.finish().fill_buf()?.is_empty(),
            "extra compressed data after executable"
        );
        stage.flush()?;
        stage.rewind()?;
        verify_image(stage.as_file_mut(), architecture)?;
        stage.as_file_mut().sync_all()?;
        Ok(stage)
    }
}

#[cfg(windows)]
pub(crate) fn verify_current_image(path: &Path) -> Result<()> {
    let architecture =
        WindowsUpdateArchitecture::current().context("unsupported launcher architecture")?;
    verify_image(&mut File::open(path)?, architecture)
}

fn verify_image(input: &mut File, architecture: WindowsUpdateArchitecture) -> Result<()> {
    let image = crate::utils::windows_pe::inspect(input)?;
    ensure!(
        image.machine == architecture.machine() && !image.dll && !image.hybrid,
        "payload is not a {:?} Windows executable",
        architecture
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use WindowsUpdateArchitecture::{Arm64, X64};
    use std::fs;
    fn asset(name: &str, bytes: &[u8]) -> GitHubAsset {
        GitHubAsset {
            browser_download_url: String::new(),
            name: name.to_owned(),
            size: bytes.len() as u64,
            digest: Some(format!("sha256:{}", hex::encode(Sha256::digest(bytes)))),
        }
    }
    fn pe(architecture: WindowsUpdateArchitecture) -> Vec<u8> {
        let mut image = vec![0; 512];
        image[..2].copy_from_slice(b"MZ");
        image[60] = 96;
        image[96..100].copy_from_slice(b"PE\0\0");
        image[100..102].copy_from_slice(&architecture.machine().to_le_bytes());
        image[102] = 1; // one section
        image[116] = 240; // PE32+ optional header
        image[118] = 2;
        image[120] = 0x0b;
        image[121] = 2;
        image
    }
    const RAW: &str = "BMCBL-windows-x86_64-v0.3.0.exe";
    const LEGACY: &str = "BMCBL-x86_64-v0.3.0.windows.zst";
    const X64_ZST: &str = "BMCBL-x86_64-v0.3.0.windows.x64.zst";
    const ARM64_ZST: &str = "BMCBL-aarch64-v0.3.0.windows.arm64.zst";

    #[test]
    fn selects_verified_windows_frame_for_each_architecture_and_channel() {
        let extras = [
            asset("setup.exe", b"X"),
            asset("portable.zip", b"Y"),
            asset(RAW, b"raw"),
        ];
        assert!(select("v0.3.0", &extras, X64).is_none());
        assert!(select("v0.3.0", &extras, Arm64).is_none());
        for tag in ["v0.3.0", "v0.3.0-nightly.20261231.216"] {
            let legacy = format!("BMCBL-x86_64-{tag}.windows.zst");
            let x64 = X64.name(tag);
            let arm64 = Arm64.name(tag);
            let mut assets = vec![
                asset(&arm64, b"arm64"),
                asset(&legacy, b"x64"),
                asset(&x64, b"x64"),
            ];
            for _ in 0..2 {
                assert_eq!(select(tag, &assets, X64).unwrap().0.name, x64);
                assert_eq!(select(tag, &assets, Arm64).unwrap().0.name, arm64);
                assets.reverse();
            }
            let x = assets.iter_mut().find(|a| a.name == x64).unwrap();
            x.digest = None;
            assert!(select(tag, &assets, X64).is_none());
            assert_eq!(select(tag, &assets, Arm64).unwrap().0.name, arm64);
            assets.retain(|asset| asset.name != x64);
            assert_eq!(select(tag, &assets, X64).unwrap().0.name, legacy);
            assets.retain(|asset| asset.name != arm64);
            assert!(select(tag, &assets, Arm64).is_none());
            assets.push(asset(&legacy, b"x64"));
            assert!(select(tag, &assets, X64).is_none());
        }
        assert!(select("windows-downloads-v0_3_0", &extras, X64).is_none());
    }

    #[test]
    fn rejects_malformed_or_cross_architecture_metadata_without_alias_downgrade() {
        let mut assets = vec![
            asset(LEGACY, b"x64"),
            asset(X64_ZST, b"x64"),
            asset(ARM64_ZST, b"arm64"),
        ];
        assets.push(asset(X64_ZST, b"x64"));
        assert!(select("v0.3.0", &assets, X64).is_none());
        assert!(WindowsUpdate::from_asset(&asset(LEGACY, b"x"), Arm64).is_none());
        assert!(WindowsUpdate::from_asset(&asset(ARM64_ZST, b"x"), X64).is_none());
        assert!(WindowsUpdate::from_asset(&asset(X64_ZST, b"x"), Arm64).is_none());

        let expected = WindowsUpdateArchitecture::current().unwrap();
        let name = expected.name("v0.3.0");
        let meta = WindowsUpdate::from_asset(&asset(&name, b"x"), expected).unwrap();
        assert!(meta.accepts(&name));
        assert!(!meta.accepts(&expected.name("v0.3.1")));
        assert!(!meta.accepts("setup.exe"));
        assert!(!meta.accepts("../setup.exe"));
        let opposite = if expected == X64 { Arm64 } else { X64 };
        let name = opposite.name("v0.3.0");
        let meta = WindowsUpdate::from_asset(&asset(&name, b"x"), opposite).unwrap();
        assert!(!meta.accepts(&name));
    }

    #[test]
    fn stages_only_a_complete_verified_single_frame_and_preserves_old_image() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("BMCBL.exe");
        let src = dir.path().join("update");
        let frame = |data: &[u8]| zstd::bulk::compress(data, 3).unwrap();
        for architecture in [X64, Arm64] {
            let mut old = pe(architecture);
            old[511] = 42;
            fs::write(&dest, &old).unwrap();
            let image = pe(architecture);
            let name = architecture.name("v0.3.0");
            let compressed = frame(&image);
            let test = |data: &[u8], digest_of: &[u8]| {
                fs::write(&src, data).unwrap();
                let meta =
                    WindowsUpdate::from_asset(&asset(&name, digest_of), architecture).unwrap();
                let result = meta.stage_for(&src, &dest, architecture);
                assert_eq!(fs::read(&dest).unwrap(), old);
                result.map(|temp| fs::read(temp.path()).unwrap())
            };
            assert_eq!(test(&compressed, &compressed).unwrap(), image);

            let other = if architecture == X64 { Arm64 } else { X64 };
            let wrong_arch = frame(&pe(other));
            let mut dll = image.clone();
            dll[119] = 0x20;
            for invalid in [
                &compressed[..compressed.len() - 1],
                &[compressed.clone(), compressed.clone()].concat(),
                &b"not-a-frame"[..],
                &wrong_arch,
                &frame(&dll),
                &frame(&image[..200]),
            ] {
                assert!(test(invalid, invalid).is_err());
            }
            assert!(test(&compressed, &wrong_arch).is_err());
            fs::write(&src, &compressed).unwrap();
            let mut invalid =
                WindowsUpdate::from_asset(&asset(&name, &compressed), architecture).unwrap();
            assert!(invalid.stage_for(&src, &dest, other).is_err());
            invalid.size = MAX_BYTES + 1;
            assert!(invalid.stage_for(&src, &dest, architecture).is_err());
            let meta = WindowsUpdate::from_asset(&asset(&name, &compressed), architecture).unwrap();
            fs::write(&dest, pe(other)).unwrap();
            assert!(meta.stage_for(&src, &dest, architecture).is_err());
            assert_eq!(fs::read(&dest).unwrap(), pe(other));
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        }
    }
}
