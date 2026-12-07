//! Plans read-only inputs for a future Android game host. No APK install,
//! native code load or ownership/entitlement decision is made here.
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

use anyhow::{Context, Result, ensure};
use zip::ZipArchive;

use super::{Abi, Instance, MAX_PACKAGE_BYTES, PackageKind, ensure_plain_directory, is_link};

const MAX_INNER_ENTRIES: usize = 250_000;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Inputs {
    pub abi: Abi,
    pub parts: usize,
    pub resource_parts: usize,
    pub engine_part: String,
}

#[derive(Default)]
struct Inventory {
    engine_part: Option<String>,
    resource_parts: usize,
}

pub(crate) fn inspect(instance: &Instance, abi: Abi) -> Result<Inputs> {
    let archive = instance
        .archived_package()
        .context("instance has no game archive")?;
    ensure_plain_directory(&instance.root)?;
    for directory in instance.directories() {
        ensure_plain_directory(&directory)?;
    }
    let path = instance.root.join(archive.kind.file_name());
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_file() && !is_link(&metadata),
        "archive is not a regular file"
    );
    ensure!(metadata.len() == archive.bytes, "archive size changed");
    let file = File::open(path)?;
    let mut inventory = Inventory::default();
    match archive.kind {
        PackageKind::Apk => inventory.add(file, "base.apk", abi)?,
        PackageKind::Apks => {
            let mut package = ZipArchive::new(file).context("read APKS")?;
            ensure!(
                package.len() == archive.parts as usize,
                "archive part count changed"
            );
            let mut names = BTreeSet::new();
            let mut total = 0_u64;
            for index in 0..package.len() {
                let mut part = package.by_index(index)?;
                let name = part.name()?.into_owned();
                ensure!(
                    part.is_file()
                        && name.len() <= 160
                        && name.ends_with(".apk")
                        && name
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                        && names.insert(name.clone()),
                    "invalid or duplicate APKS entry"
                );
                let size = part.size();
                ensure!(
                    size > 0 && size <= MAX_PACKAGE_BYTES - total,
                    "APKS input too large"
                );
                total += size;
                // Compressed entries cannot be passed to ZipArchive as a seekable
                // stream. Keep at most one private, non-published part on disk.
                let mut staged = tempfile::tempfile_in(&instance.root)?;
                let copied = io::copy(&mut (&mut part).take(size + 1), &mut staged)?;
                ensure!(copied == size, "truncated or oversized APK");
                staged.seek(SeekFrom::Start(0))?;
                inventory
                    .add(staged, &name, abi)
                    .with_context(|| format!("inspect {name}"))?;
            }
            ensure!(names.contains("base.apk"), "missing base APK");
        }
    }
    let engine_part = inventory
        .engine_part
        .context("no Minecraft engine for process ABI")?;
    ensure!(inventory.resource_parts > 0, "no packaged game resources");
    Ok(Inputs {
        abi,
        parts: archive.parts as usize,
        resource_parts: inventory.resource_parts,
        engine_part,
    })
}

impl Inventory {
    fn add(&mut self, file: impl Read + Seek, name: &str, abi: Abi) -> Result<()> {
        let mut apk = ZipArchive::new(file).context("read APK container")?;
        ensure!(
            apk.len() <= MAX_INNER_ENTRIES,
            "APK contains too many entries"
        );
        let mut has_manifest = false;
        let mut has_dex = false;
        let mut has_resources = false;
        let engine_path = format!("lib/{}/libminecraftpe.so", abi.name());
        for index in 0..apk.len() {
            let mut entry = apk.by_index(index)?;
            if !entry.is_file() || entry.size() == 0 {
                continue;
            }
            match entry.name()?.as_ref() {
                "AndroidManifest.xml" => has_manifest = true,
                "classes.dex" => has_dex = true,
                path if path.starts_with("assets/") && entry.enclosed_name().is_some() => {
                    has_resources = true;
                }
                path if path == engine_path => {
                    ensure!(
                        self.engine_part.is_none(),
                        "multiple engines for selected ABI"
                    );
                    let mut header = [0; 20];
                    entry
                        .read_exact(&mut header)
                        .context("read native engine header")?;
                    let (class, machine) = match abi {
                        Abi::Arm64V8a => (2, 183_u16),
                        Abi::ArmeabiV7a => (1, 40_u16),
                        Abi::X86_64 => (2, 62_u16),
                        Abi::X86 => (1, 3_u16),
                    };
                    ensure!(
                        &header[..4] == b"\x7fELF"
                            && header[4] == class
                            && header[5] == 1
                            && u16::from_le_bytes([header[16], header[17]]) == 3
                            && u16::from_le_bytes([header[18], header[19]]) == machine,
                        "engine ELF does not match process ABI"
                    );
                    self.engine_part = Some(name.to_owned());
                }
                _ => {}
            }
        }
        ensure!(has_manifest, "missing Android manifest");
        ensure!(name != "base.apk" || has_dex, "base APK has no DEX");
        self.resource_parts += usize::from(has_resources);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            zip.start_file(*name, SimpleFileOptions::default())?;
            zip.write_all(data)?;
        }
        Ok(zip.finish()?.into_inner())
    }

    fn engine() -> [u8; 20] {
        let mut bytes = [0; 20];
        bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
        bytes[16] = 3;
        bytes[18] = 183;
        bytes
    }

    fn archive(duplicate: bool) -> Result<Vec<u8>> {
        let base = zip(&[("AndroidManifest.xml", b"m"), ("classes.dex", b"c")])?;
        let abi = zip(&[
            ("AndroidManifest.xml", b"m"),
            ("lib/arm64-v8a/libminecraftpe.so", &engine()),
        ])?;
        let pack = zip(&[("AndroidManifest.xml", b"m"), ("assets/test.txt", b"p")])?;
        let resource = if duplicate { &abi } else { &pack };
        zip(&[
            ("base.apk", &base),
            ("arm64.apk", &abi),
            ("install.apk", resource),
        ])
    }

    fn run(bytes: &[u8], abi: Abi) -> Result<Inputs> {
        use super::super::{ArchiveSigner, GameVersion, Store};
        let temporary = tempfile::tempdir()?;
        let game = temporary.path().join("fixture.apks");
        std::fs::write(&game, bytes)?;
        let store = Store::open(temporary.path())?;
        let instance = store.archive_package(
            GameVersion {
                version_name: "fixture".into(),
                version_code: 1,
                abis: vec![],
            },
            PackageKind::Apks,
            "fixture.apks".into(),
            3,
            &game,
            ArchiveSigner::Unverified,
        )?;
        inspect(&instance, abi)
    }

    #[test]
    fn scans_separate_engine_and_resource_parts_without_execution() -> Result<()> {
        let report = run(&archive(false)?, Abi::Arm64V8a)?;
        assert_eq!(report.parts, 3);
        assert_eq!(report.resource_parts, 1);
        assert_eq!(report.engine_part, "arm64.apk");
        Ok(())
    }

    #[test]
    fn rejects_duplicate_engine_and_nonmatching_process_abi() -> Result<()> {
        assert!(
            run(&archive(true)?, Abi::Arm64V8a)
                .unwrap_err()
                .to_string()
                .contains("inspect install.apk")
        );
        assert!(
            run(&archive(false)?, Abi::X86_64)
                .unwrap_err()
                .to_string()
                .contains("no Minecraft engine")
        );
        Ok(())
    }
}
