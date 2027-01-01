//! Bounded, read-only PE inspection. This does not load the image or assert
//! that Windows can execute it. In particular, hybrid images must not be
//! treated as ordinary x64/ARM64 binaries solely from the COFF machine.
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

pub(crate) const X86: u16 = 0x014c;
pub(crate) const X64: u16 = 0x8664;
pub(crate) const ARM32: u16 = 0x01c4;
pub(crate) const ARM64: u16 = 0xaa64;

#[cfg(windows)]
pub(crate) const fn process_machine() -> u16 {
    match std::env::consts::ARCH.as_bytes() {
        b"x86" => X86,
        b"x86_64" => X64,
        b"arm" => ARM32,
        b"aarch64" => ARM64,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Image {
    pub(crate) machine: u16,
    pub(crate) dll: bool,
    pub(crate) hybrid: bool,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid or unrecognized PE image",
    )
}

fn word(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn dword(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

pub(crate) fn inspect_path(path: &Path) -> io::Result<Image> {
    inspect(&mut std::fs::File::open(path)?)
}

pub(crate) fn inspect_bytes(bytes: &[u8]) -> io::Result<Image> {
    inspect(&mut Cursor::new(bytes))
}

pub(crate) fn inspect(reader: &mut (impl Read + Seek)) -> io::Result<Image> {
    let length = reader.seek(SeekFrom::End(0))?;
    reader.rewind()?;
    let mut dos = [0u8; 64];
    reader.read_exact(&mut dos)?;
    let pe_offset = u64::from(dword(&dos, 60));
    if &dos[..2] != b"MZ" || pe_offset < 64 || pe_offset + 24 > length {
        return Err(invalid());
    }
    reader.seek(SeekFrom::Start(pe_offset))?;
    let mut coff = [0u8; 24];
    reader.read_exact(&mut coff)?;
    let machine = word(&coff, 4);
    let sections = usize::from(word(&coff, 6));
    let optional_size = usize::from(word(&coff, 20));
    let characteristics = word(&coff, 22);
    if &coff[..4] != b"PE\0\0"
        || sections == 0
        || sections > 96
        || !(96..=4096).contains(&optional_size)
        || characteristics & 2 == 0
        || pe_offset + 24 + optional_size as u64 + sections as u64 * 40 > length
    {
        return Err(invalid());
    }
    let mut optional = vec![0u8; optional_size];
    reader.read_exact(&mut optional)?;
    let magic = word(&optional, 0);
    let pe64 = magic == 0x20b;
    if (!pe64 && magic != 0x10b)
        || pe64 && optional_size < 112
        || matches!(machine, X64 | ARM64 | 0xa641 | 0xa64e) && !pe64
        || matches!(machine, X86 | ARM32) && pe64
    {
        return Err(invalid());
    }
    let mut hybrid = matches!(machine, 0xa641 | 0xa64e);
    // ARM64EC/ARM64X linked binaries can carry AMD64 or ARM64 machine
    // values. CHPEMetadataPointer is at offset 200 in the Windows SDK's
    // IMAGE_LOAD_CONFIG_DIRECTORY64. Only read it when both bounds allow
    // the full field. This is a conservative hybrid indicator, not an
    // exhaustive decoder of all ARM64X transformations.
    if pe64 && dword(&optional, 108) > 10 && optional_size >= 200 {
        let rva = u64::from(dword(&optional, 192));
        let directory_size = dword(&optional, 196);
        if rva != 0 && directory_size >= 208 {
            let mut offset = None;
            for _ in 0..sections {
                let mut section = [0u8; 40];
                reader.read_exact(&mut section)?;
                let address = u64::from(dword(&section, 12));
                let raw_size = u64::from(dword(&section, 16));
                let raw_start = u64::from(dword(&section, 20));
                if let Some(delta) = rva.checked_sub(address)
                    && delta + 208 <= raw_size
                    && raw_start + delta + 208 <= length
                {
                    offset = Some(raw_start + delta);
                }
            }
            let offset = offset.ok_or_else(invalid)?;
            reader.seek(SeekFrom::Start(offset))?;
            let mut config_size = [0; 4];
            reader.read_exact(&mut config_size)?;
            if u32::from_le_bytes(config_size) >= 208 {
                reader.seek(SeekFrom::Start(offset + 200))?;
                let mut chpe_pointer = [0; 8];
                reader.read_exact(&mut chpe_pointer)?;
                hybrid |= u64::from_le_bytes(chpe_pointer) != 0;
            }
        }
    }
    Ok(Image {
        machine,
        dll: characteristics & 0x2000 != 0,
        hybrid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pe(machine: u16, dll: bool, hybrid: bool) -> Vec<u8> {
        let mut bytes = vec![0u8; 1024];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 96;
        bytes[96..100].copy_from_slice(b"PE\0\0");
        bytes[100..102].copy_from_slice(&machine.to_le_bytes());
        bytes[102] = 1;
        bytes[116] = 240;
        bytes[118..120].copy_from_slice(&(if dll { 0x2002u16 } else { 2 }).to_le_bytes());
        bytes[120..122].copy_from_slice(&0x20bu16.to_le_bytes());
        if hybrid {
            bytes[228..232].copy_from_slice(&16u32.to_le_bytes());
            bytes[312..316].copy_from_slice(&0x1000u32.to_le_bytes());
            bytes[316..320].copy_from_slice(&208u32.to_le_bytes());
            bytes[372..376].copy_from_slice(&0x1000u32.to_le_bytes());
            bytes[376..380].copy_from_slice(&512u32.to_le_bytes());
            bytes[380..384].copy_from_slice(&512u32.to_le_bytes());
            bytes[512..516].copy_from_slice(&208u32.to_le_bytes());
            bytes[712..720].copy_from_slice(&0x1800_1000u64.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn distinguishes_machine_kind_and_chpe_metadata() {
        for machine in [X64, ARM64] {
            assert_eq!(
                inspect_bytes(&pe(machine, false, false)).unwrap(),
                Image {
                    machine,
                    dll: false,
                    hybrid: false
                }
            );
            let hybrid = inspect_bytes(&pe(machine, true, true)).unwrap();
            assert!(hybrid.dll && hybrid.hybrid);
        }
        assert!(inspect_bytes(&pe(0xa641, false, false)).unwrap().hybrid);
        assert!(inspect_bytes(&pe(0xa64e, true, false)).unwrap().hybrid);
        assert!(inspect_bytes(&pe(X64, false, true)[..700]).is_err());
        assert!(inspect_bytes(&pe(X64, false, false)[..300]).is_err());
    }
}
