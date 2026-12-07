//! Stages native mods as inert data. No dynamic loader is called here.
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use uuid::Uuid;

use super::{Abi, Instance, ensure_plain_directory, is_link};

const MAX_BYTES: u64 = 128 * 1024 * 1024;

pub(super) struct Library {
    pub(super) name: String,
    pub(super) abi: Abi,
    path: PathBuf,
}

pub(super) fn read(instance: &Instance, id: Uuid) -> Result<Library> {
    ensure_plain_directory(&instance.root)?;
    let parent = instance.mods();
    ensure_plain_directory(&parent)?;
    let root = parent.join(id.to_string());
    ensure_plain_directory(&root)?;
    let mut files = fs::read_dir(root)?;
    let entry = files.next().context("native mod archive is empty")??;
    ensure!(
        files.next().is_none(),
        "native mod archive must have exactly one file"
    );
    let name = entry
        .file_name()
        .into_string()
        .ok()
        .context("invalid native mod name")?;
    check_name(&name)?;
    let path = entry.path();
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        !is_link(&metadata) && metadata.is_file(),
        "native mod is not a plain file"
    );
    let abi = inspect(&mut File::open(&path)?)?;
    Ok(Library { name, abi, path })
}

pub(super) fn import(
    instance: &Instance,
    name: &str,
    mut reader: impl Read + Seek,
) -> Result<(Uuid, PathBuf)> {
    check_name(name)?;
    ensure_plain_directory(&instance.root)?;
    let parent = instance.mods();
    ensure_plain_directory(&parent)?;
    let size = reader.seek(io::SeekFrom::End(0))?;
    ensure!(size <= MAX_BYTES, "native mod exceeds size limit");
    reader.rewind()?;
    let staging = tempfile::Builder::new()
        .prefix(".native-mod-")
        .tempdir_in(&instance.root)?;
    let staged = staging.path().join(name);
    let mut out = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(staged)?;
    let copied = io::copy(&mut reader.take(size + 1), &mut out)?;
    ensure!(copied == size, "native mod changed during import");
    inspect(&mut out)?;
    out.sync_all()?;
    drop(out);
    let id = Uuid::new_v4();
    let directory = parent.join(id.to_string());
    fs::rename(staging.path(), &directory).context("publish native mod")?;
    let _ = staging.keep();
    Ok((id, directory))
}

pub(super) fn export(instance: &Instance, id: Uuid, mut out: impl Write) -> Result<()> {
    let library = read(instance, id)?;
    let source = File::open(library.path)?;
    let size = source.metadata()?.len();
    ensure!(size <= MAX_BYTES, "native mod exceeds size limit");
    ensure!(
        io::copy(&mut source.take(size + 1), &mut out)? == size,
        "native mod changed during export"
    );
    Ok(())
}

fn check_name(name: &str) -> Result<()> {
    let path = Path::new(name);
    ensure!(
        path.file_name().and_then(|part| part.to_str()) == Some(name)
            && path.file_stem().is_some_and(|stem| !stem.is_empty())
            && name.len() <= 180
            && !name
                .chars()
                .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("so")),
        "native mod must have a valid .so file name"
    );
    Ok(())
}

fn inspect(file: &mut File) -> Result<Abi> {
    let size = file.metadata()?.len();
    ensure!(size <= MAX_BYTES, "native mod exceeds size limit");
    file.rewind()?;
    let mut header = [0u8; 64];
    file.read_exact(&mut header[..52])
        .context("read native mod ELF header")?;
    ensure!(
        header[..4] == *b"\x7fELF"
            && header[5..7] == [1, 1]
            && word(&header, 16) == 3
            && header[20..24] == [1, 0, 0, 0],
        "native mod must be a little-endian ELF shared library"
    );
    let abi = match (header[4], word(&header, 18)) {
        (1, 3) => Abi::X86,
        (1, 40) => Abi::ArmeabiV7a,
        (2, 62) => Abi::X86_64,
        (2, 183) => Abi::Arm64V8a,
        _ => anyhow::bail!("unsupported native mod ELF architecture"),
    };
    let (header_size, ph_offset, ph_entry_size, ph_entries, expected_entry_size) = if header[4] == 2
    {
        file.read_exact(&mut header[52..])?;
        (
            64,
            u64::from_le_bytes(header[32..40].try_into()?),
            word(&header, 54),
            word(&header, 56),
            56,
        )
    } else {
        (
            52,
            u64::from(u32::from_le_bytes(header[28..32].try_into()?)),
            word(&header, 42),
            word(&header, 44),
            32,
        )
    };
    ensure!(
        word(&header, if header[4] == 2 { 52 } else { 40 }) == header_size
            && ph_offset >= u64::from(header_size)
            && ph_entries > 0
            && ph_entry_size == expected_entry_size
            && ph_offset
                .checked_add(u64::from(ph_entries) * u64::from(ph_entry_size))
                .is_some_and(|end| end <= size),
        "invalid native mod ELF program header table"
    );
    // These fields identify a candidate ABI, not whether the game can load it.
    Ok(abi)
}

fn word(header: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([header[offset], header[offset + 1]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn fixture() -> Vec<u8> {
        let mut elf = vec![0; 120];
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        elf[16] = 3;
        elf[18] = 183;
        elf[20] = 1;
        elf[32] = 64;
        elf[52] = 64;
        elf[54] = 56;
        elf[56] = 1;
        elf
    }

    fn game() -> super::super::GameVersion {
        super::super::GameVersion {
            version_name: "1.26.66".into(),
            version_code: 42,
            abis: vec![Abi::Arm64V8a],
        }
    }

    #[test]
    fn isolates_archives_and_exports_exact_bytes_after_reopen() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = super::super::Store::open(root.path())?;
        let first = store.create(game())?;
        let second = store.create(game())?;
        let elf = fixture();
        let (id, _) = import(&first, "libtest.so", Cursor::new(&elf))?;
        let first = store.load(first.id())?;
        assert_eq!(read(&first, id)?.abi, Abi::Arm64V8a);
        assert!(read(&second, id).is_err());
        let mut bytes = Vec::new();
        export(&first, id, &mut bytes)?;
        assert_eq!(bytes, elf);
        Ok(())
    }

    #[test]
    fn rejects_invalid_inputs_without_publishing() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = super::super::Store::open(root.path())?;
        let instance = store.create(game())?;
        let elf = fixture();
        assert!(import(&instance, "../libtest.so", Cursor::new(&elf)).is_err());
        assert!(import(&instance, "libtest.dll", Cursor::new(&elf)).is_err());
        assert!(import(&instance, "libtest.so", Cursor::new(&elf[..80])).is_err());
        let mut bad = elf;
        bad[18] = 3; // x86 cannot use a 64-bit class
        assert!(import(&instance, "libtest.so", Cursor::new(&bad)).is_err());
        assert_eq!(fs::read_dir(instance.mods())?.count(), 0);
        Ok(())
    }
}
