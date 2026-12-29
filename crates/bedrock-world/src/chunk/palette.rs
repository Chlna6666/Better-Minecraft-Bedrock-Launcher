//! Bedrock block states, palettes and packed block-storage access.

use crate::nbt::NbtTag;
use bytes::Bytes;
use std::borrow::Cow;
use std::collections::BTreeMap;

#[must_use]
/// Returns the Bedrock X-major storage index for local 16x16x16 coordinates.
pub fn block_storage_index(local_x: u8, local_y: u8, local_z: u8) -> usize {
    usize::from(local_x) * 256 + usize::from(local_z) * 16 + usize::from(local_y)
}

#[derive(Debug, Clone, PartialEq)]
/// Block state decoded from a Bedrock palette entry.
pub struct BlockState {
    /// Named Bedrock value or identifier.
    pub name: String,
    /// Palette block states in storage order.
    pub states: BTreeMap<String, NbtTag>,
    /// Bedrock format or payload version.
    pub version: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
/// Block palette and optional unpacked indices for a subchunk storage.
pub struct BlockPalette {
    /// Palette block states in storage order.
    pub states: Vec<BlockState>,
    /// Optional unpacked palette indices in Bedrock storage order.
    pub indices: Option<Vec<u16>>,
    /// Packed palette indices retained when an unpacked 4096-entry array is unnecessary.
    pub(crate) packed_indices: Option<PackedPaletteIndices>,
    /// Per-palette-entry usage counts when the decode request needs them.
    pub counts: Option<Vec<u16>>,
}

#[derive(Debug, Clone, PartialEq)]
/// Packed Bedrock palette indices retained for random block lookup.
pub(crate) struct PackedPaletteIndices {
    /// Packed little-endian 32-bit palette words.
    pub(crate) bytes: Bytes,
    /// Number of bits used by one palette index.
    pub(crate) bits_per_block: u8,
    /// Number of entries in the associated block palette.
    pub(crate) palette_len: usize,
}

impl PackedPaletteIndices {
    #[inline]
    pub(crate) fn get(&self, index: usize) -> Option<u16> {
        if index >= 4096 {
            return None;
        }
        if self.bits_per_block == 0 {
            return Some(0);
        }
        let values_per_word = usize::from(32 / self.bits_per_block);
        let word_index = index / values_per_word;
        let item_index = index % values_per_word;
        let byte_offset = word_index.checked_mul(4)?;
        let word_bytes: [u8; 4] = self
            .bytes
            .get(byte_offset..byte_offset + 4)?
            .try_into()
            .ok()?;
        let word = u32::from_le_bytes(word_bytes);
        let mask = (1_u32 << self.bits_per_block) - 1;
        let value = ((word >> (item_index * usize::from(self.bits_per_block))) & mask) as u16;
        (usize::from(value) < self.palette_len).then_some(value)
    }
}

/// Short-lived lookup for a full subchunk pass. The stored palette stays compressed.
pub struct PaletteScan<'a> {
    source: &'a BlockPalette,
    indices: Option<Cow<'a, [u16]>>,
}

impl<'a> PaletteScan<'a> {
    /// Returns the original palette entries without copying their NBT data.
    #[must_use]
    pub fn states(&self) -> &'a [BlockState] {
        &self.source.states
    }

    /// Looks up a cell with the same missing-index semantics as the source palette.
    #[must_use]
    #[inline]
    pub fn index_at(&self, x: u8, y: u8, z: u8) -> Option<u16> {
        if x >= 16 || y >= 16 || z >= 16 {
            return None;
        }
        let index = block_storage_index(x, y, z);
        match &self.indices {
            Some(indices) => indices.get(index).copied(),
            None => self.source.index_by_storage_index(index),
        }
    }
}

impl BlockPalette {
    /// Prepares repeated lookups for a full pass. Uniform and unpacked layers borrow
    /// their indices. For sparse lookups use the palette directly.
    #[must_use]
    pub fn scan(&self) -> PaletteScan<'_> {
        let indices = self.surface_indices().or_else(|| {
            if self.indices.is_some() {
                // A partial override takes priority over packed cells where present.
                return None;
            }
            let packed = self.packed_indices.as_ref()?;
            if packed.bits_per_block == 0 {
                return Some(Cow::Borrowed(&[0_u16; 4096][..]));
            }
            // Invalid words must only obscure the affected cells. Fall back to
            // individual checked lookups instead of discarding the whole layer.
            if packed.palette_len == 0 {
                return None;
            }
            super::subchunk::indices::unpack(
                &packed.bytes,
                packed.bits_per_block,
                packed.palette_len,
            )
            .ok()
            .map(Cow::Owned)
        });
        PaletteScan {
            source: self,
            indices,
        }
    }

    #[must_use]
    /// Creates a palette backed by already unpacked block indices.
    pub fn with_unpacked_indices(
        states: Vec<BlockState>,
        indices: Vec<u16>,
        counts: Option<Vec<u16>>,
    ) -> Self {
        Self {
            states,
            indices: Some(indices),
            packed_indices: None,
            counts,
        }
    }

    #[must_use]
    /// Returns the decoded palette index at local subchunk coordinates.
    pub fn index_at(&self, local_x: u8, local_y: u8, local_z: u8) -> Option<u16> {
        if local_x >= 16 || local_y >= 16 || local_z >= 16 {
            return None;
        }
        self.index_by_storage_index(block_storage_index(local_x, local_y, local_z))
    }

    #[inline]
    pub(crate) fn index_by_storage_index(&self, index: usize) -> Option<u16> {
        if index >= 4096 {
            return None;
        }
        self.indices
            .as_ref()
            .and_then(|indices| indices.get(index).copied())
            .or_else(|| self.packed_indices.as_ref()?.get(index))
    }

    #[must_use]
    /// Returns the block state at local subchunk coordinates.
    pub fn block_state_at(&self, local_x: u8, local_y: u8, local_z: u8) -> Option<&BlockState> {
        let palette_index = usize::from(self.index_at(local_x, local_y, local_z)?);
        self.states.get(palette_index)
    }

    pub(crate) fn block_state_entry_at(
        &self,
        local_x: u8,
        local_y: u8,
        local_z: u8,
    ) -> Option<BlockStatePaletteEntry<'_>> {
        let palette_index = usize::from(self.index_at(local_x, local_y, local_z)?);
        let state = self.states.get(palette_index)?;
        Some(BlockStatePaletteEntry {
            state,
            storage_index: 0,
        })
    }

    /// Returns already-unpacked indices when they exist.
    ///
    /// Packed `SurfaceColumns`/`PackedIndices` storage deliberately returns `None` here so callers
    /// use [`Self::index_by_storage_index`] instead of materializing a temporary 4096-entry
    /// `Vec<u16>`. This keeps the exact surface path on the shared packed SubChunk backing buffer.
    pub(crate) fn surface_indices(&self) -> Option<Cow<'_, [u16]>> {
        self.indices
            .as_ref()
            .and_then(|indices| (indices.len() >= 4096).then(|| Cow::Borrowed(&indices[..4096])))
    }
}

#[derive(Debug, Clone, Copy)]
/// Visible block-state entry paired with its subchunk storage-layer index.
pub(crate) struct BlockStatePaletteEntry<'chunk> {
    /// Visible block state.
    pub(crate) state: &'chunk BlockState,
    /// Storage layer containing the block state.
    pub(crate) storage_index: usize,
}

#[cfg(test)]
mod scan_tests {
    use super::*;

    #[test]
    fn scan_matches_random_lookup_including_invalid_cells() {
        for (bits, len) in [(0, 1), (1, 2), (3, 7), (4, 16), (8, 0), (16, 500)] {
            let mut palette = BlockPalette {
                states: Vec::new(),
                indices: None,
                packed_indices: Some(PackedPaletteIndices {
                    bytes: Bytes::from(
                        (0..8192)
                            .map(|i| u8::try_from(i % 251).unwrap())
                            .collect::<Vec<_>>(),
                    ),
                    bits_per_block: bits,
                    palette_len: len,
                }),
                counts: None,
            };
            let scan = palette.scan();
            for x in 0..=16 {
                for y in 0..=16 {
                    for z in 0..=16 {
                        assert_eq!(scan.index_at(x, y, z), palette.index_at(x, y, z));
                    }
                }
            }
            palette.indices = Some(vec![42]);
            let scan = palette.scan();
            assert_eq!(scan.index_at(0, 0, 0), Some(42));
            assert_eq!(scan.index_at(0, 1, 0), palette.index_at(0, 1, 0));
        }
    }
}
