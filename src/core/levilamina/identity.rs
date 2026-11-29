//! Content identity collected from existing archive I/O, not a background scan.
use std::io::{self, Read};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct FileIdentity {
    pub size: u64,
    pub sha256: String,
}

pub(super) struct IdentityReader<R> {
    inner: R,
    digest: Sha256,
    size: u64,
}

impl<R: Read> IdentityReader<R> {
    pub fn new(inner: R) -> Self {
        Self { inner, digest: Sha256::new(), size: 0 }
    }

    pub fn finish(self) -> FileIdentity {
        FileIdentity { size: self.size, sha256: hex::encode(self.digest.finalize()) }
    }
}

impl<R: Read> Read for IdentityReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.digest.update(&buffer[..count]);
        self.size += count as u64;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_identity_tracks_exact_bytes() {
        let mut reader = IdentityReader::new(&b"abc"[..]);
        std::io::copy(&mut reader, &mut std::io::sink()).unwrap();
        let identity = reader.finish();
        assert_eq!(identity.size, 3);
        assert_eq!(identity.sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
