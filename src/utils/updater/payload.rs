//! Only release metadata from GitHub's API supplies the hashes. A mirror may
//! transport the bytes, but it cannot supply the digest used to accept them.
use super::{GitHubAsset, WindowsUpdate};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::path::Path;
use tempfile::NamedTempFile;

const MAX_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const STAGE_PREFIX: &str = ".bmcbl-update-";

impl WindowsUpdate {
    fn from_asset(asset: &GitHubAsset) -> Option<Self> {
        let digest = asset.digest.as_ref()?.strip_prefix("sha256:")?;
        (asset.size > 0
            && asset.size <= MAX_BYTES
            && digest.len() == 64
            && digest.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| Self {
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

pub(super) fn select<'a>(
    tag: &str,
    assets: &'a [GitHubAsset],
) -> Option<(&'a GitHubAsset, WindowsUpdate)> {
    if !canonical_name(tag) || semver::Version::parse(tag.strip_prefix('v')?).is_err() {
        return None;
    }
    let name = format!("BMCBL-x86_64-{tag}.windows.zst");
    let mut matches = assets.iter().filter(|a| a.name == name);
    let asset = matches.next()?;
    matches
        .next()
        .is_none()
        .then_some((asset, WindowsUpdate::from_asset(asset)?))
}

impl WindowsUpdate {
    pub(super) fn accepts(&self, filename: &str) -> bool {
        canonical_name(filename)
            && filename
                .strip_prefix("BMCBL-x86_64-v")
                .and_then(|s| s.strip_suffix(".windows.zst"))
                .is_some_and(|v| semver::Version::parse(v).is_ok())
    }
    /// Stream directly to a same-directory staging file. Nothing touches the
    /// running image until transport, decoded bytes and PE/platform all pass.
    pub(super) fn stage(&self, source: &Path, destination: &Path) -> Result<NamedTempFile> {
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
        verify_image(stage.as_file_mut())?;
        stage.as_file_mut().sync_all()?;
        Ok(stage)
    }
}

fn verify_image(input: &mut File) -> Result<()> {
    let mut dos = [0; 64];
    input.read_exact(&mut dos)?;
    ensure!(&dos[..2] == b"MZ", "payload is not an executable");
    let offset = u32::from_le_bytes(dos[60..].try_into()?);
    ensure!(offset >= 64, "invalid PE header offset");
    input.seek(SeekFrom::Start(offset.into()))?;
    let mut pe = [0; 26];
    input.read_exact(&mut pe)?;
    let characteristics = u16::from_le_bytes([pe[22], pe[23]]);
    ensure!(
        &pe[..6] == b"PE\0\0\x64\x86"
            && pe[24..26] == [0x0b, 2]
            && characteristics & 2 != 0
            && characteristics & 0x2000 == 0,
        "payload is not an x86_64 Windows executable"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn asset(name: &str, bytes: &[u8]) -> GitHubAsset {
        GitHubAsset {
            browser_download_url: String::new(),
            name: name.to_owned(),
            size: bytes.len() as u64,
            digest: Some(format!("sha256:{}", hex::encode(Sha256::digest(bytes)))),
        }
    }
    fn pe() -> Vec<u8> {
        let mut image = vec![0; 180];
        image[..2].copy_from_slice(b"MZ");
        image[60] = 96;
        image[96..102].copy_from_slice(b"PE\0\0\x64\x86");
        image[118] = 2;
        image[120] = 0x0b;
        image[121] = 2;
        image
    }
    const RAW: &str = "BMCBL-windows-x86_64-v0.3.0.exe";
    const ZST: &str = "BMCBL-x86_64-v0.3.0.windows.zst";
    #[test]
    fn selects_verified_windows_frame_only_for_both_channels() {
        let mut assets = vec![
            asset("setup.exe", b"X"),
            asset("portable.zip", b"Y"),
            asset(RAW, b"raw"),
        ];
        assert!(select("v0.3.0", &assets).is_none());
        for tag in ["v0.3.0", "v0.3.0-nightly.20261231.216"] {
            let name = format!("BMCBL-x86_64-{tag}.windows.zst");
            assets.insert(0, asset(&name, b"zst"));
            assert_eq!(select(tag, &assets).unwrap().0.name, name);
            assets.reverse();
            assert_eq!(select(tag, &assets).unwrap().0.name, name);
            assets.last_mut().unwrap().digest = None;
            assert!(select(tag, &assets).is_none());
        }
        assert!(select("windows-downloads-v0_3_0", &assets).is_none());
    }

    #[test]
    fn stages_only_a_complete_verified_single_frame_and_preserves_old_image() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("BMCBL.exe");
        let src = dir.path().join("update");
        fs::write(&dest, b"old").unwrap();
        let image = pe();
        let frame = |data: &[u8]| zstd::bulk::compress(data, 3).unwrap();
        let compressed = frame(&image);
        let test = |data: &[u8], digest_of: &[u8]| {
            fs::write(&src, data).unwrap();
            let meta = WindowsUpdate::from_asset(&asset(ZST, digest_of)).unwrap();
            let result = meta.stage(&src, &dest);
            assert_eq!(fs::read(&dest).unwrap(), b"old");
            result.map(|temp| fs::read(temp.path()).unwrap())
        };
        assert_eq!(test(&compressed, &compressed).unwrap(), image);
        let mut wrong_arch = image.clone();
        wrong_arch[100] ^= 0x80;
        for data in [
            &compressed[..compressed.len() - 1],
            &[compressed.clone(), compressed.clone()].concat(),
            &b"not-a-frame"[..],
            &frame(&wrong_arch),
        ] {
            assert!(test(data, data).is_err());
        }
        assert!(test(&compressed, &frame(&wrong_arch)).is_err());
        let mut invalid = WindowsUpdate::from_asset(&asset(ZST, &compressed)).unwrap();
        invalid.size = MAX_BYTES + 1;
        assert!(invalid.stage(&src, &dest).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
