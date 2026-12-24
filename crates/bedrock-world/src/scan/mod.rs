//! Structured parsers layered above raw Bedrock LevelDB records.
//!
//! The parser family in this module is designed for inspection and tooling:
//! callers can choose summary-only scans, structured parsed entries, or raw
//! retention for offline debugging. Parse failures are accumulated in
//! [`ScanReport`] where possible so a single unknown record does not stop
//! a full-world scan.

use crate::chunk::{
    ActorUid, BedrockDbKey, ChunkPos, ChunkRecord, ChunkRecordTag, ChunkVersion, GlobalRecordKind,
    LegacyTerrain, SubChunk, SubChunkDecodeMode, SubChunkFormat,
};
use crate::error::{BedrockWorldError, Result as WorldResult};
use crate::global::{self, Record};
use crate::level::LevelDatDocument;
use crate::map_item::{KnownFields, MapItemId, Pixels, SavedData};
use crate::nbt::{NbtTag, parse_consecutive_roots, parse_root};
use crate::storage::{StorageReadOptions, StorageVisitorControl, WorldStorage};
use crate::village::{Entry, VillageKey};
use bytes::Bytes;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const MAX_BIOME_PALETTE_LEN: usize = 4096;

#[derive(Debug, Clone, PartialEq)]
/// Parsed view of a world scan.
pub struct WorldScan {
    /// Parsed `level.dat` document read before scanning storage.
    pub level_dat: LevelDatDocument,
    /// Parsed database entries retained according to [`RetentionMode`].
    pub entries: Vec<ScanEntry>,
    /// Aggregate counters, warnings, and parse errors.
    pub report: ScanReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Options controlling scan breadth and retained output.
pub struct ScanOptions {
    /// Database record categories to parse.
    pub categories: ScanCategories,
    /// Raw/structured retention strategy.
    pub retention: RetentionMode,
    /// Subchunk decode strategy.
    pub subchunk_decode_mode: SubChunkDecodeMode,
    /// Actor lookup strategy for `digp` records.
    pub actor_resolution: ActorResolution,
}

impl ScanOptions {
    #[must_use]
    /// Returns summary-oriented parse options for large scans.
    pub const fn summary() -> Self {
        Self {
            categories: ScanCategories::all(),
            retention: RetentionMode::Summary,
            subchunk_decode_mode: SubChunkDecodeMode::CountsOnly,
            actor_resolution: ActorResolution::ResolveReferenced,
        }
    }

    #[must_use]
    /// Returns options that retain structured parsed entries without raw values.
    pub const fn structured() -> Self {
        Self {
            categories: ScanCategories::all(),
            retention: RetentionMode::Structured,
            subchunk_decode_mode: SubChunkDecodeMode::CountsOnly,
            actor_resolution: ActorResolution::ResolveReferenced,
        }
    }

    #[must_use]
    /// Returns options that retain structured entries, raw values, and full subchunk indices.
    pub const fn full_raw() -> Self {
        Self {
            categories: ScanCategories::all(),
            retention: RetentionMode::FullRaw,
            subchunk_decode_mode: SubChunkDecodeMode::FullIndices,
            actor_resolution: ActorResolution::ResolveAll,
        }
    }

    #[must_use]
    /// Returns the full raw parse options.
    pub const fn full() -> Self {
        Self::full_raw()
    }
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self::summary()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Category toggles for world-level parsing.
pub struct ScanCategories {
    /// Parse chunk records.
    pub chunks: bool,
    /// Parse player records.
    pub players: bool,
    /// Parse actor and actor digest records.
    pub actors: bool,
    /// Decode Bedrock map items.
    pub maps: bool,
    /// Parse village records.
    pub villages: bool,
    /// Parse known global records.
    pub globals: bool,
}

impl ScanCategories {
    #[must_use]
    /// Enables parsing for every supported record category.
    pub const fn all() -> Self {
        Self {
            chunks: true,
            players: true,
            actors: true,
            maps: true,
            villages: true,
            globals: true,
        }
    }

    #[must_use]
    /// Disables value parsing so scans retain only key classification and counters.
    pub const fn keys_only() -> Self {
        Self {
            chunks: false,
            players: false,
            actors: false,
            maps: false,
            villages: false,
            globals: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Controls how much raw data is kept in parse output.
pub enum RetentionMode {
    /// Keep counts and high-level summaries only.
    Summary,
    /// Keep structured parsed entries without raw values.
    Structured,
    /// Keep structured entries and raw values.
    FullRaw,
}

impl RetentionMode {
    #[must_use]
    /// Returns whether parsed entries are retained in output.
    pub const fn retains_entries(self) -> bool {
        matches!(self, Self::Structured | Self::FullRaw)
    }

    #[must_use]
    /// Returns whether raw value bytes are retained in output.
    pub const fn retains_raw(self) -> bool {
        matches!(self, Self::FullRaw)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Actor resolution strategy for `digp` actor digest records.
pub enum ActorResolution {
    /// Do not follow actor references.
    None,
    /// Keep actor digest ids without resolving actorprefix values.
    DigestOnly,
    /// Resolve actors referenced by digest records.
    ResolveReferenced,
    /// Resolve all actorprefix records encountered by a scan.
    ResolveAll,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
/// Aggregate counters and non-fatal diagnostics produced by parsers.
pub struct ScanReport {
    /// Number of storage entries visited during the scan.
    pub entry_count: usize,
    /// Number of chunks represented by these bounds.
    pub chunk_count: usize,
    /// Number of modern subchunk records parsed.
    pub subchunk_count: usize,
    /// Number of legacy subchunk records parsed.
    pub legacy_subchunk_count: usize,
    /// Number of legacy terrain records parsed.
    pub legacy_terrain_count: usize,
    /// Number of subchunk storage layers decoded.
    pub subchunk_storage_count: usize,
    /// Number of block palette states decoded from subchunks.
    pub palette_state_count: usize,
    /// Number of entity records parsed.
    pub entity_count: usize,
    /// Number of block entity records parsed.
    pub block_entity_count: usize,
    /// Number of item stacks found inside parsed NBT payloads.
    pub item_count: usize,
    /// Number of player records parsed.
    pub player_count: usize,
    /// Number of parsed NBT roots not classified as a known record family.
    pub other_nbt_root_count: usize,
    /// Number of entries whose raw bytes were retained.
    pub raw_entry_count: usize,
    /// Number of actor digest records parsed.
    pub actor_digest_count: usize,
    /// Number of actor digest references resolved to actor records.
    pub actor_digest_hit_count: usize,
    /// Number of actor digest references missing a matching actor record.
    pub actor_digest_missing_count: usize,
    /// Number of biome records parsed.
    pub biome_record_count: usize,
    /// Number of biome storage layers decoded.
    pub biome_layer_count: usize,
    /// Number of hardcoded spawn area records parsed.
    pub hardcoded_spawn_area_count: usize,
    /// Number of village records parsed.
    pub village_record_count: usize,
    /// Number of Bedrock map items decoded.
    pub map_item_count: usize,
    /// Number of global records parsed.
    pub global_record_count: usize,
    /// Counts grouped by decoded key kind.
    pub key_kinds: BTreeMap<String, usize>,
    /// Non-fatal warnings collected while parsing.
    pub warnings: Vec<String>,
    /// Non-fatal parse errors collected while scanning.
    pub parse_errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed storage entry retained by a world parse.
pub struct ScanEntry {
    /// Decoded storage key for this record.
    pub key: BedrockDbKey,
    /// Original storage key bytes.
    pub raw_key: Bytes,
    /// Length of the original storage value in bytes.
    pub raw_value_len: usize,
    /// Parsed value or retained raw bytes for this record.
    pub value: ScanValue,
}

#[derive(Debug, Clone, PartialEq)]
/// Structured snapshot of one chunk and its inspection report.
pub struct Chunk {
    /// Chunk position represented by this parsed result.
    pub pos: ChunkPos,
    /// Records included in this result.
    pub records: Vec<ChunkEntry>,
    /// Counters and non-fatal diagnostics collected while parsing.
    pub report: ScanReport,
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed high-level value for a classified storage entry.
pub enum ScanValue {
    /// Chunk-scoped storage record.
    Chunk(ChunkEntry),
    /// Player record value.
    Player(PlayerEntry),
    /// Actor entities decoded from the value.
    ActorEntities(Vec<Actor>),
    /// Modern actor digest record.
    ActorDigest(ActorDigest),
    /// Bedrock map item value.
    MapData(SavedData),
    /// Entry record value.
    VillageData(Entry),
    /// Global record value.
    GlobalData(Record),
    /// Consecutive NBT roots decoded from the value.
    NbtRoots(Vec<NbtTag>),
    /// Raw bytes preserved because the payload was not decoded.
    Raw(Bytes),
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed chunk record value paired with its decoded key.
pub struct ChunkEntry {
    /// Decoded storage key for this record.
    pub key: crate::ChunkKey,
    /// Parsed payload or retained raw bytes for this record.
    pub value: ChunkValue,
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed payload stored under a chunk record tag.
pub enum ChunkValue {
    /// Data sourced from decoded subchunks.
    SubChunk(SubChunk),
    /// Old `LevelDB`-era terrain record.
    LegacyTerrain(LegacyTerrain),
    /// Consecutive entity NBT roots decoded from a chunk entity record.
    Entities(Vec<Actor>),
    /// Consecutive block-entity NBT roots decoded from a chunk record.
    BlockEntities(Vec<BlockEntity>),
    /// Pending tick NBT record.
    PendingTicks(Vec<NbtTag>),
    /// Random tick NBT record.
    RandomTicks(Vec<NbtTag>),
    /// Current chunk version record.
    Version(u8),
    /// Finalized state record.
    FinalizedState(i32),
    /// Biome metadata record.
    BiomeData(BiomeData),
    /// Hardcoded spawn areas decoded from chunk storage.
    HardcodedSpawnAreas(Vec<HardcodedSpawnArea>),
    /// Raw bytes preserved because the payload was not decoded.
    Raw(Bytes),
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed modern actor digest and resolved actor payloads.
pub struct ActorDigest {
    /// Chunk position whose digest referenced these actor ids.
    pub pos: crate::ChunkPos,
    /// Actor ids referenced by a digest record.
    pub actor_ids: Vec<i64>,
    /// Parsed entity records included in this value.
    pub entities: Vec<Actor>,
    /// Number of actor ids whose actorprefix record was missing.
    pub missing_actor_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
/// Source record used to load an actor.
pub enum ActorSource {
    /// Legacy inline `Entity` chunk record.
    InlineChunk(crate::ChunkKey),
    /// Modern `actorprefix<uid>` record referenced by a `digp` digest.
    ActorPrefix(ActorUid),
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed actor plus the storage record that produced it.
pub struct ActorRecord {
    /// Actor UID when one is available from the key or entity NBT.
    pub uid: Option<ActorUid>,
    /// Storage source for the actor payload.
    pub source: ActorSource,
    /// Parsed entity view.
    pub entity: Actor,
    /// Raw actor payload bytes for roundtrip preservation.
    pub raw: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Parsed biome payload with height map and storage layers.
pub struct BiomeData {
    /// Bedrock format or payload version.
    pub version: ChunkVersion,
    /// Height-map values in Bedrock `z * 16 + x` column order.
    pub height_map: Vec<i16>,
    /// Biome or block storages decoded from the record.
    pub storages: Vec<BiomeStorage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Parsed biome palette storage layer.
pub struct BiomeStorage {
    /// First block Y covered by this 16-block 3D biome storage, or `None` for 2D biome data.
    pub y: Option<i32>,
    /// Palette values referenced by packed indices.
    pub palette: Vec<u32>,
    /// Optional unpacked palette indices in Bedrock storage order.
    pub indices: Option<Vec<u16>>,
    /// Per-palette-entry usage counts collected while decoding.
    pub counts: Vec<u16>,
}

impl BiomeStorage {
    #[must_use]
    /// Returns a palette index at local subchunk coordinates.
    ///
    /// For 3D biome storage the index order is Bedrock's X-major
    /// `x * 256 + z * 16 + y` order. For old 2D storage the index is the
    /// horizontal `z * 16 + x` column order.
    pub fn palette_index_at(&self, local_x: u8, local_y: u8, local_z: u8) -> Option<u16> {
        if local_x >= 16 || local_y >= 16 || local_z >= 16 {
            return None;
        }
        let index = if self.y.is_some() {
            crate::block_storage_index(local_x, local_y, local_z)
        } else {
            usize::from(local_z) * 16 + usize::from(local_x)
        };
        self.indices.as_ref()?.get(index).copied()
    }

    #[must_use]
    /// Returns the biome id at local subchunk coordinates.
    pub fn biome_id_at(&self, local_x: u8, local_y: u8, local_z: u8) -> Option<u32> {
        let palette_index = usize::from(self.palette_index_at(local_x, local_y, local_z)?);
        self.palette.get(palette_index).copied()
    }
}

impl HeightMap2d {
    /// Creates a 16x16 column height map.
    ///
    /// # Errors
    ///
    /// Returns [`BedrockWorldError::Validation`] when `values` does not contain
    /// exactly 256 entries.
    pub fn new(values: Vec<i16>) -> WorldResult<Self> {
        if values.len() != 256 {
            return Err(BedrockWorldError::Validation(format!(
                "height map must contain 256 values, got {}",
                values.len()
            )));
        }
        Ok(Self { values })
    }

    /// Parses the 512-byte little-endian height map prefix used by Data2D/Data3D.
    ///
    /// # Errors
    ///
    /// Returns validation errors for truncated input.
    pub fn from_bytes(bytes: &[u8]) -> WorldResult<Self> {
        read_height_map(bytes)
            .map(|values| Self { values })
            .map_err(BedrockWorldError::Validation)
    }

    #[must_use]
    /// Serializes this height map as 256 little-endian `i16` values.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(512);
        for value in &self.values {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    #[must_use]
    /// Returns a height at local chunk coordinates.
    pub fn get(&self, local_x: u8, local_z: u8) -> Option<i16> {
        if local_x >= 16 || local_z >= 16 {
            return None;
        }
        self.values
            .get(usize::from(local_z) * 16 + usize::from(local_x))
            .copied()
    }
}

impl Biome2d {
    /// Creates a legacy `Data2D` record model.
    ///
    /// # Errors
    ///
    /// Returns validation errors unless both the height map and biome map have
    /// exactly 256 entries.
    pub fn new(height_map: Vec<i16>, biomes: Vec<u8>) -> WorldResult<Self> {
        HeightMap2d::new(height_map.clone())?;
        if biomes.len() != 256 {
            return Err(BedrockWorldError::Validation(format!(
                "2D biome map must contain 256 values, got {}",
                biomes.len()
            )));
        }
        Ok(Self { height_map, biomes })
    }

    /// Parses the `Data2D` payload layout: 512 height-map bytes plus 256 biome ids.
    ///
    /// # Errors
    ///
    /// Returns validation errors for truncated or malformed input.
    pub fn parse(bytes: &[u8]) -> WorldResult<Self> {
        if bytes.len() < 768 {
            return Err(BedrockWorldError::Validation(format!(
                "Data2D is too short: {}",
                bytes.len()
            )));
        }
        Self::new(
            read_height_map(&bytes[..512]).map_err(BedrockWorldError::Validation)?,
            bytes[512..768].to_vec(),
        )
    }

    /// Serializes this model to the `Data2D` payload layout.
    ///
    /// # Errors
    ///
    /// Returns validation errors if the in-memory vectors have invalid lengths.
    pub fn encode(&self) -> WorldResult<Vec<u8>> {
        Self::new(self.height_map.clone(), self.biomes.clone())?;
        let mut bytes = HeightMap2d {
            values: self.height_map.clone(),
        }
        .to_bytes();
        bytes.extend_from_slice(&self.biomes);
        Ok(bytes)
    }
}

impl Biome3d {
    /// Creates a `Data3D` model from a height map and biome storages.
    ///
    /// # Errors
    ///
    /// Returns validation errors unless the height map has exactly 256 entries.
    pub fn new(height_map: Vec<i16>, storages: Vec<BiomeStorage>) -> WorldResult<Self> {
        HeightMap2d::new(height_map.clone())?;
        Ok(Self {
            height_map,
            storages,
        })
    }

    /// Parses a `Data3D` payload with a height map followed by biome storages.
    ///
    /// # Errors
    ///
    /// Returns validation errors for truncated or malformed biome storage data.
    pub fn parse(bytes: &[u8]) -> WorldResult<Self> {
        let parsed = parse_data3d(bytes).map_err(BedrockWorldError::Validation)?;
        Self::new(parsed.height_map, parsed.storages)
    }

    /// Serializes this model to a `Data3D` payload.
    ///
    /// # Errors
    ///
    /// Returns validation errors if height map or biome storage data is invalid.
    pub fn encode(&self) -> WorldResult<Vec<u8>> {
        if self.height_map.len() != 256 {
            return Err(BedrockWorldError::Validation(format!(
                "height map must contain 256 values, got {}",
                self.height_map.len()
            )));
        }
        let mut bytes = Vec::with_capacity(512 + self.storages.len() * 5);
        for height in &self.height_map {
            bytes.extend_from_slice(&height.to_le_bytes());
        }
        for storage in &self.storages {
            bytes.extend_from_slice(&encode_biome_storage(storage)?);
        }
        Ok(bytes)
    }
}

impl HardcodedSpawnAreaKind {
    #[must_use]
    /// Returns the raw chunk record tag byte.
    pub const fn byte(self) -> u8 {
        match self {
            Self::NetherFortress => 1,
            Self::SwampHut => 2,
            Self::OceanMonument => 3,
            Self::PillagerOutpost => 5,
            Self::Unknown(value) => value,
        }
    }

    #[must_use]
    /// Decodes a raw chunk record tag byte.
    pub const fn from_byte(value: u8) -> Self {
        match value {
            1 => Self::NetherFortress,
            2 => Self::SwampHut,
            3 => Self::OceanMonument,
            5 => Self::PillagerOutpost,
            other => Self::Unknown(other),
        }
    }
}

impl HardcodedSpawnArea {
    /// Validates this value and returns a typed error on failure.
    pub fn validate(&self) -> WorldResult<()> {
        for axis in 0..3 {
            if self.min[axis] > self.max[axis] {
                return Err(BedrockWorldError::Validation(format!(
                    "HSA min axis {axis} exceeds max"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Hardcoded spawn area record decoded from chunk tag `0x39`.
pub struct HardcodedSpawnArea {
    /// Spawn area structure kind.
    pub kind: HardcodedSpawnAreaKind,
    /// Inclusive minimum `[x, y, z]` bounds.
    pub min: [i32; 3],
    /// Inclusive maximum `[x, y, z]` bounds.
    pub max: [i32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Known hardcoded spawn area kind, preserving unknown tag values.
pub enum HardcodedSpawnAreaKind {
    /// Nether fortress spawn area.
    NetherFortress,
    /// Swamp hut spawn area.
    SwampHut,
    /// Ocean monument spawn area.
    OceanMonument,
    /// Pillager outpost spawn area.
    PillagerOutpost,
    /// Unknown byte value preserved for roundtrip.
    Unknown(u8),
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed block entity with its chunk and order in the consecutive NBT payload.
pub struct BlockEntityRecord {
    /// Chunk containing the block entity.
    pub chunk: ChunkPos,
    /// Zero-based index in the chunk's `BlockEntity` payload.
    pub index: usize,
    /// Parsed block entity.
    pub entity: BlockEntity,
}

#[derive(Debug, Clone, PartialEq)]
/// Bedrock 16x16 height map decoded from Data2D/Data3D.
pub struct HeightMap2d {
    /// Heights in `z * 16 + x` column order.
    pub values: Vec<i16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Legacy `Data2D` height map plus 2D biome ids.
pub struct Biome2d {
    /// Heights in `z * 16 + x` column order.
    pub height_map: Vec<i16>,
    /// Biome ids in `z * 16 + x` column order.
    pub biomes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// `Data3D` height map plus one or more biome storages.
pub struct Biome3d {
    /// Heights in `z * 16 + x` column order.
    pub height_map: Vec<i16>,
    /// 3D biome storages preserving palette/index/count decode mode output.
    pub storages: Vec<BiomeStorage>,
}

#[derive(Debug, Clone, PartialEq)]
/// Raw chunk records grouped by tag for format-complete tooling.
pub struct ChunkRecordSet {
    /// Chunk represented by this record set.
    pub pos: ChunkPos,
    /// Records keyed by Bedrock chunk tag; repeated tags are preserved in order.
    pub records: BTreeMap<ChunkRecordTag, Vec<ChunkRecord>>,
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed chunk model retaining both structured and unknown/raw records.
pub struct ChunkModel {
    /// Chunk represented by this model.
    pub pos: ChunkPos,
    /// Structured records decoded by this crate.
    pub records: Vec<ChunkEntry>,
    /// Records not decoded by the selected parser mode.
    pub unknown_records: Vec<ChunkRecord>,
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed player record with decoded NBT roots.
pub struct PlayerEntry {
    /// Decoded storage key for this record.
    pub key: BedrockDbKey,
    /// Player unique id decoded from NBT, when present.
    pub unique_id: Option<i64>,
    /// World position `[x, y, z]` decoded from player NBT, when present.
    pub position: Option<[f64; 3]>,
    /// Dimension id decoded from player NBT, when present.
    pub dimension_id: Option<i32>,
    /// Item stacks decoded from this payload.
    pub items: Vec<ItemStack>,
    /// Original or parsed Bedrock NBT payload.
    pub nbt: NbtTag,
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed entity summary and NBT payload.
pub struct Actor {
    /// Entity identifier decoded from NBT, when present.
    pub identifier: Option<String>,
    /// Entity definition identifiers decoded from NBT.
    pub definitions: Vec<String>,
    /// Entity unique id decoded from NBT, when present.
    pub unique_id: Option<i64>,
    /// World position `[x, y, z]` decoded from NBT, when present.
    pub position: Option<[f64; 3]>,
    /// Entity rotation `[yaw, pitch]` decoded from NBT, when present.
    pub rotation: Option<[f32; 2]>,
    /// Entity velocity `[x, y, z]` decoded from NBT, when present.
    pub motion: Option<[f32; 3]>,
    /// Item stacks decoded from this payload.
    pub items: Vec<ItemStack>,
    /// Original or parsed Bedrock NBT payload.
    pub nbt: NbtTag,
}

#[derive(Debug, Clone, PartialEq)]
/// Parsed block entity summary and NBT payload.
pub struct BlockEntity {
    /// Identifier value decoded from storage or NBT.
    pub id: Option<String>,
    /// World block position `[x, y, z]` decoded from NBT, when present.
    pub position: Option<[i32; 3]>,
    /// Whether the block entity reports itself as movable.
    pub is_movable: Option<bool>,
    /// Custom display name decoded from NBT, when present.
    pub custom_name: Option<String>,
    /// Item stacks decoded from this payload.
    pub items: Vec<ItemStack>,
    /// Original or parsed Bedrock NBT payload.
    pub nbt: NbtTag,
}

#[derive(Debug, Clone, PartialEq)]
/// Item stack extracted from entity, block entity, or player NBT.
pub struct ItemStack {
    /// Named Bedrock value or identifier.
    pub name: Option<String>,
    /// Stack count decoded from NBT, when present.
    pub count: Option<i32>,
    /// Item damage value decoded from NBT, when present.
    pub damage: Option<i32>,
    /// Whether the item stack was marked as picked up.
    pub was_picked_up: Option<bool>,
    /// Whether this item stack contains a nested block payload.
    pub has_block: bool,
    /// Whether this item stack contains a nested tag payload.
    pub has_tag: bool,
    /// Original or parsed Bedrock NBT payload.
    pub nbt: NbtTag,
}

/// Parses world storage using the selected options and accumulates non-fatal diagnostics.
pub fn parse_world(
    level_dat: LevelDatDocument,
    storage: &dyn WorldStorage,
    options: ScanOptions,
) -> WorldResult<WorldScan> {
    let actor_records = options
        .retention
        .retains_entries()
        .then(|| load_actor_records(storage, options))
        .transpose()?
        .unwrap_or_default();

    let mut report = ScanReport::default();
    let mut chunk_positions = BTreeSet::new();
    let mut parsed_entries = Vec::new();

    if options.retention.retains_entries() {
        storage.for_each_entry(StorageReadOptions::default(), &mut |raw_key, raw_value| {
            let key = record_world_key(raw_key, &mut report, &mut chunk_positions);
            if should_parse_key(&key, options.categories) {
                let value =
                    parse_entry_value(&key, raw_value, &actor_records, &mut report, options);
                parsed_entries.push(ScanEntry {
                    key,
                    raw_key: Bytes::copy_from_slice(raw_key),
                    raw_value_len: raw_value.len(),
                    value,
                });
            }
            Ok(StorageVisitorControl::Continue)
        })?;
    } else {
        storage.for_each_key(StorageReadOptions::default(), &mut |raw_key| {
            record_world_key(raw_key, &mut report, &mut chunk_positions);
            Ok(StorageVisitorControl::Continue)
        })?;
    }

    report.chunk_count = chunk_positions.len();
    Ok(WorldScan {
        level_dat,
        entries: parsed_entries,
        report,
    })
}

fn record_world_key(
    raw_key: &[u8],
    report: &mut ScanReport,
    chunk_positions: &mut BTreeSet<String>,
) -> BedrockDbKey {
    report.entry_count = report.entry_count.saturating_add(1);
    let key = BedrockDbKey::decode(raw_key);
    *report.key_kinds.entry(key.summary_kind()).or_default() += 1;
    if let BedrockDbKey::Chunk(chunk_key) = &key {
        chunk_positions.insert(format!(
            "{}:{}:{}",
            chunk_key.pos.x,
            chunk_key.pos.z,
            chunk_key.pos.dimension.id()
        ));
    }
    key
}

impl Chunk {
    #[must_use]
    /// Creates a structured snapshot from one chunk's Bedrock LevelDB values.
    pub fn new(pos: ChunkPos, records: &[ChunkRecord], options: ScanOptions) -> Self {
        let mut report = ScanReport::default();
        let parsed_records = records
            .iter()
            .map(|record| {
                *report
                    .key_kinds
                    .entry(format!("Chunk::{:?}", record.key.tag))
                    .or_default() += 1;
                ChunkEntry {
                    key: record.key.clone(),
                    value: parse_chunk_record_value(
                        &record.key,
                        &record.value,
                        &mut report,
                        options,
                    ),
                }
            })
            .collect::<Vec<_>>();
        report.entry_count = parsed_records.len();
        report.chunk_count = usize::from(!parsed_records.is_empty());
        Self {
            pos,
            records: parsed_records,
            report,
        }
    }
}

fn load_actor_records(
    storage: &dyn WorldStorage,
    options: ScanOptions,
) -> WorldResult<HashMap<i64, Bytes>> {
    match options.actor_resolution {
        ActorResolution::None | ActorResolution::DigestOnly => Ok(HashMap::new()),
        ActorResolution::ResolveAll => {
            let mut actor_records = HashMap::new();
            storage.for_each_entry(StorageReadOptions::default(), &mut |key, value| {
                if let BedrockDbKey::ActorPrefix { actor_id } = BedrockDbKey::decode(key) {
                    actor_records.insert(actor_id, value.clone());
                }
                Ok(StorageVisitorControl::Continue)
            })?;
            Ok(actor_records)
        }
        ActorResolution::ResolveReferenced => {
            let mut actor_ids = BTreeSet::new();
            storage.for_each_entry(StorageReadOptions::default(), &mut |key, value| {
                if matches!(BedrockDbKey::decode(key), BedrockDbKey::ActorDigest { .. }) {
                    for actor_id_bytes in value.chunks_exact(8) {
                        let mut actor_id_array = [0_u8; 8];
                        actor_id_array.copy_from_slice(actor_id_bytes);
                        actor_ids.insert(i64::from_le_bytes(actor_id_array));
                    }
                }
                Ok(StorageVisitorControl::Continue)
            })?;
            let mut actor_records = HashMap::new();
            for actor_id in actor_ids {
                if let Some(value) = storage.get(&actor_prefix_key(actor_id))? {
                    actor_records.insert(actor_id, value);
                }
            }
            Ok(actor_records)
        }
    }
}

fn actor_prefix_key(actor_id: i64) -> Vec<u8> {
    let mut key = Vec::with_capacity("actorprefix".len() + 8);
    key.extend_from_slice(b"actorprefix");
    key.extend_from_slice(&actor_id.to_le_bytes());
    key
}

fn should_parse_key(key: &BedrockDbKey, categories: ScanCategories) -> bool {
    match key {
        BedrockDbKey::Chunk(_) => categories.chunks,
        BedrockDbKey::LocalPlayer | BedrockDbKey::RemotePlayer(_) => categories.players,
        BedrockDbKey::ActorPrefix { .. } | BedrockDbKey::ActorDigest { .. } => categories.actors,
        BedrockDbKey::Map(_) => categories.maps,
        BedrockDbKey::Village(_) => categories.villages,
        BedrockDbKey::Global(_)
        | BedrockDbKey::Portals
        | BedrockDbKey::SchedulerWt
        | BedrockDbKey::StructureTemplate(_)
        | BedrockDbKey::TickingArea(_) => categories.globals,
        BedrockDbKey::PlainString(name) if should_try_nbt_plain_key(name) => categories.globals,
        _ => false,
    }
}

fn parse_entry_value(
    key: &BedrockDbKey,
    value: &Bytes,
    actor_records: &HashMap<i64, Bytes>,
    report: &mut ScanReport,
    options: ScanOptions,
) -> ScanValue {
    match key {
        BedrockDbKey::Chunk(chunk_key) => ScanValue::Chunk(ChunkEntry {
            key: chunk_key.clone(),
            value: parse_chunk_record_value(chunk_key, value, report, options),
        }),
        BedrockDbKey::LocalPlayer | BedrockDbKey::RemotePlayer(_) => {
            parse_player_value(key.clone(), value, report)
        }
        BedrockDbKey::ActorPrefix { .. } => parse_actor_value(value, report),
        BedrockDbKey::ActorDigest { pos } => {
            parse_actor_digest_value(*pos, value, actor_records, report, options)
        }
        BedrockDbKey::Map(id) => parse_map_value(id, value, report),
        BedrockDbKey::Village(village) => parse_village_value(village, value, report),
        BedrockDbKey::Global(kind) => parse_global_value(&kind.name(), value, report),
        BedrockDbKey::Portals => parse_global_value("portals", value, report),
        BedrockDbKey::SchedulerWt => parse_global_value("schedulerWT", value, report),
        BedrockDbKey::StructureTemplate(suffix) => {
            let name = format!("structuretemplate{suffix}");
            parse_global_value(&name, value, report)
        }
        BedrockDbKey::TickingArea(suffix) => {
            let name = format!("tickingarea{suffix}");
            parse_global_value(&name, value, report)
        }
        BedrockDbKey::PlainString(name) if should_try_nbt_plain_key(name) => {
            parse_global_value(name, value, report)
        }
        BedrockDbKey::GameFlatWorldLayers
        | BedrockDbKey::PlainString(_)
        | BedrockDbKey::Unknown(_) => {
            report.raw_entry_count += 1;
            raw_db_value(value, options)
        }
    }
}

fn parse_chunk_record_value(
    chunk_key: &crate::ChunkKey,
    value: &Bytes,
    report: &mut ScanReport,
    options: ScanOptions,
) -> ChunkValue {
    match chunk_key.tag {
        ChunkRecordTag::SubChunkPrefix => {
            match SubChunk::read(
                chunk_key.subchunk_y.unwrap_or_default(),
                value.clone(),
                options.subchunk_decode_mode,
            ) {
                Ok(subchunk) => {
                    report.subchunk_count += 1;
                    match &subchunk.format {
                        SubChunkFormat::Paletted { storages, .. } => {
                            report.subchunk_storage_count += storages.len();
                            report.palette_state_count += storages
                                .iter()
                                .map(|storage| storage.states.len())
                                .sum::<usize>();
                        }
                        SubChunkFormat::LegacySubChunk(_) => {
                            report.legacy_subchunk_count += 1;
                            report.subchunk_storage_count += 1;
                        }
                        SubChunkFormat::LegacyTerrain
                        | SubChunkFormat::FixedArrayV1
                        | SubChunkFormat::Raw { .. } => {}
                    }
                    ChunkValue::SubChunk(subchunk)
                }
                Err(error) => {
                    report.parse_errors.push(format!(
                        "subchunk {:?} kept raw: {error}",
                        chunk_key.subchunk_y
                    ));
                    report.raw_entry_count += 1;
                    ChunkValue::Raw(value.clone())
                }
            }
        }
        ChunkRecordTag::BlockEntity => parse_block_entities(value, report),
        ChunkRecordTag::Entity => parse_entities_chunk_record(value, report),
        ChunkRecordTag::PendingTicks => parse_tick_records(value, "pending ticks", report),
        ChunkRecordTag::RandomTicks => parse_tick_records(value, "random ticks", report),
        ChunkRecordTag::Version | ChunkRecordTag::VersionOld => value.first().copied().map_or_else(
            || {
                report
                    .parse_errors
                    .push(format!("{:?} version record is empty", chunk_key.tag));
                report.raw_entry_count += 1;
                ChunkValue::Raw(value.clone())
            },
            ChunkValue::Version,
        ),
        ChunkRecordTag::FinalizedState => read_i32(value).map_or_else(
            || {
                report.parse_errors.push(format!(
                    "FinalizedState record must contain a little-endian i32, got {} bytes",
                    value.len()
                ));
                report.raw_entry_count += 1;
                ChunkValue::Raw(value.clone())
            },
            ChunkValue::FinalizedState,
        ),
        ChunkRecordTag::Data3D | ChunkRecordTag::Data2D | ChunkRecordTag::Data2DLegacy => {
            parse_biome_data(value, chunk_key.pos, chunk_key.tag, report)
        }
        ChunkRecordTag::HardcodedSpawners => parse_hardcoded_spawn_areas(value, report),
        ChunkRecordTag::LegacyTerrain => parse_legacy_terrain(value, report),
        ChunkRecordTag::BlockExtraData
        | ChunkRecordTag::BiomeState
        | ChunkRecordTag::ConversionData
        | ChunkRecordTag::BorderBlocks
        | ChunkRecordTag::AabbVolumes
        | ChunkRecordTag::Checksums
        | ChunkRecordTag::GenerationSeed
        | ChunkRecordTag::MetaDataHash
        | ChunkRecordTag::GeneratedPreCavesAndCliffsBlending
        | ChunkRecordTag::BlendingBiomeHeight
        | ChunkRecordTag::BlendingData
        | ChunkRecordTag::ActorDigestVersion
        | ChunkRecordTag::Unknown(_) => {
            report.raw_entry_count += 1;
            raw_chunk_value(value, options)
        }
    }
}

fn parse_legacy_terrain(value: &Bytes, report: &mut ScanReport) -> ChunkValue {
    match LegacyTerrain::parse(value.clone()) {
        Ok(terrain) => {
            report.legacy_terrain_count += 1;
            ChunkValue::LegacyTerrain(terrain)
        }
        Err(error) => {
            report
                .parse_errors
                .push(format!("LegacyTerrain kept raw: {error}"));
            report.raw_entry_count += 1;
            ChunkValue::Raw(value.clone())
        }
    }
}

fn parse_actor_digest_value(
    pos: crate::ChunkPos,
    value: &Bytes,
    actor_records: &HashMap<i64, Bytes>,
    report: &mut ScanReport,
    options: ScanOptions,
) -> ScanValue {
    report.actor_digest_count += 1;
    if !value.len().is_multiple_of(8) {
        report
            .warnings
            .push(format!("actor digest for {pos:?} kept raw: invalid length"));
        report.raw_entry_count += 1;
        return raw_db_value(value, options);
    }
    let mut actor_ids = Vec::with_capacity(value.len() / 8);
    let mut entities = Vec::new();
    let mut missing_actor_count = 0;
    for actor_id_bytes in value.chunks_exact(8) {
        let mut actor_id_array = [0_u8; 8];
        actor_id_array.copy_from_slice(actor_id_bytes);
        let actor_id = i64::from_le_bytes(actor_id_array);
        actor_ids.push(actor_id);
        let Some(actor_value) = actor_records.get(&actor_id) else {
            missing_actor_count += 1;
            continue;
        };
        report.actor_digest_hit_count += 1;
        match parse_actor_value(actor_value, report) {
            ScanValue::ActorEntities(mut parsed_entities) => {
                entities.append(&mut parsed_entities);
            }
            ScanValue::Raw(_)
            | ScanValue::Chunk(_)
            | ScanValue::Player(_)
            | ScanValue::ActorDigest(_)
            | ScanValue::MapData(_)
            | ScanValue::VillageData(_)
            | ScanValue::GlobalData(_)
            | ScanValue::NbtRoots(_) => {}
        }
    }
    report.actor_digest_missing_count += missing_actor_count;
    ScanValue::ActorDigest(ActorDigest {
        pos,
        actor_ids,
        entities,
        missing_actor_count,
    })
}

fn raw_db_value(value: &Bytes, options: ScanOptions) -> ScanValue {
    if options.retention.retains_raw() {
        ScanValue::Raw(value.clone())
    } else {
        ScanValue::Raw(Bytes::new())
    }
}

fn raw_chunk_value(value: &Bytes, options: ScanOptions) -> ChunkValue {
    if options.retention.retains_raw() {
        ChunkValue::Raw(value.clone())
    } else {
        ChunkValue::Raw(Bytes::new())
    }
}

fn parse_map_value(id: &str, value: &Bytes, report: &mut ScanReport) -> ScanValue {
    let roots = match parse_consecutive_roots(value) {
        Ok(roots) => roots,
        Err(error) => {
            report
                .parse_errors
                .push(format!("map_{id} kept raw: {error}"));
            report.raw_entry_count += 1;
            return ScanValue::Raw(value.clone());
        }
    };
    report.map_item_count += 1;
    let known_fields = map_known_fields(&roots);
    let pixels = map_pixels(&roots);
    ScanValue::MapData(SavedData {
        id: MapItemId::unchecked(id.to_string()),
        roots,
        known_fields,
        pixels,
        raw: value.clone(),
    })
}

fn parse_village_value(key: &VillageKey, value: &Bytes, report: &mut ScanReport) -> ScanValue {
    let roots = match parse_consecutive_roots(value) {
        Ok(roots) => roots,
        Err(error) => {
            report
                .parse_errors
                .push(format!("{} kept raw: {error}", key.raw));
            report.raw_entry_count += 1;
            return ScanValue::Raw(value.clone());
        }
    };
    report.village_record_count += 1;
    ScanValue::VillageData(Entry {
        key: key.clone(),
        roots,
        raw: value.clone(),
    })
}

fn parse_global_value(name: &str, value: &Bytes, report: &mut ScanReport) -> ScanValue {
    report.global_record_count += 1;
    let kind = GlobalRecordKind::from_key(name.as_bytes())
        .unwrap_or_else(|| GlobalRecordKind::Other(name.to_string()));
    match global::parse(kind, value.clone()) {
        Ok(record) => {
            report.other_nbt_root_count += record.roots().len();
            ScanValue::GlobalData(record)
        }
        Err(error) => {
            report
                .parse_errors
                .push(format!("{name} kept raw: {error}"));
            report.raw_entry_count += 1;
            ScanValue::Raw(value.clone())
        }
    }
}

/// Decodes a Bedrock `map_<id>` item value.
pub fn decode_map_item(id: MapItemId, value: Bytes) -> WorldResult<SavedData> {
    let roots = parse_consecutive_roots(&value)?;
    Ok(SavedData {
        id,
        known_fields: map_known_fields(&roots),
        pixels: map_pixels(&roots),
        roots,
        raw: value,
    })
}

/// Encodes a Bedrock `map_<id>` item value.
pub fn encode_map_item(item: &SavedData) -> WorldResult<Bytes> {
    encode_consecutive_roots(&item.roots)
}

/// Decodes actor UIDs stored in a `digp` value.
pub fn decode_actor_ids(value: &[u8]) -> WorldResult<Vec<ActorUid>> {
    if !value.len().is_multiple_of(8) {
        return Err(BedrockWorldError::CorruptWorld(format!(
            "actor digest value length {} is not a multiple of 8",
            value.len()
        )));
    }
    let mut actor_ids = Vec::with_capacity(value.len() / 8);
    for actor_id_bytes in value.chunks_exact(8) {
        let mut actor_id_array = [0_u8; 8];
        actor_id_array.copy_from_slice(actor_id_bytes);
        actor_ids.push(ActorUid(i64::from_le_bytes(actor_id_array)));
    }
    Ok(actor_ids)
}

/// Encodes actor UIDs for a `digp` value.
pub fn encode_actor_ids(actor_ids: &[ActorUid]) -> Bytes {
    let mut bytes = Vec::with_capacity(actor_ids.len() * 8);
    for actor_id in actor_ids {
        bytes.extend_from_slice(&actor_id.0.to_le_bytes());
    }
    Bytes::from(bytes)
}

/// Decodes a HardcodedSpawnAreas chunk value.
pub fn decode_hardcoded_spawn_areas(value: &[u8]) -> WorldResult<Vec<HardcodedSpawnArea>> {
    read_hardcoded_spawn_areas(value).map_err(BedrockWorldError::Validation)
}

/// Encodes a HardcodedSpawnAreas chunk value.
pub fn encode_hardcoded_spawn_areas(areas: &[HardcodedSpawnArea]) -> WorldResult<Bytes> {
    let count = i32::try_from(areas.len())
        .map_err(|_| BedrockWorldError::Validation("too many hardcoded spawn areas".to_string()))?;
    let mut bytes = Vec::with_capacity(4 + areas.len() * 25);
    bytes.extend_from_slice(&count.to_le_bytes());
    for area in areas {
        area.validate()?;
        for value in area.min {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        for value in area.max {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.push(area.kind.byte());
    }
    Ok(Bytes::from(bytes))
}

/// Encode consecutive roots.
pub fn encode_consecutive_roots(roots: &[NbtTag]) -> WorldResult<Bytes> {
    if roots.is_empty() {
        return Err(BedrockWorldError::Validation(
            "record must contain at least one root NBT compound".to_string(),
        ));
    }
    Ok(Bytes::from(crate::nbt::serialize_consecutive_roots(roots)?))
}

fn parse_player_value(key: BedrockDbKey, value: &Bytes, report: &mut ScanReport) -> ScanValue {
    match parse_root(value) {
        Ok(nbt) => {
            let items = collect_item_stacks(&nbt);
            report.player_count += 1;
            report.item_count += items.len();
            let root = compound(&nbt);
            ScanValue::Player(PlayerEntry {
                key,
                unique_id: root.and_then(|root| long_field(root, "UniqueID")),
                position: root.and_then(|root| vec3_f64_field(root, "Pos")),
                dimension_id: root.and_then(|root| int_field(root, "DimensionId")),
                items,
                nbt,
            })
        }
        Err(error) => {
            report
                .parse_errors
                .push(format!("player NBT parse failed: {error}"));
            report.raw_entry_count += 1;
            ScanValue::Raw(value.clone())
        }
    }
}

fn map_known_fields(roots: &[NbtTag]) -> KnownFields {
    let Some(root) = roots.first().and_then(compound) else {
        return KnownFields::default();
    };
    KnownFields {
        dimension: int_field_any(
            root,
            &["dimension", "dimensionId", "Dimension", "DimensionId"],
        ),
        center_x: int_field_any(root, &["xCenter", "centerX", "CenterX"]),
        center_z: int_field_any(root, &["zCenter", "centerZ", "CenterZ"]),
        scale: int_field_any(root, &["scale", "Scale"]),
        width: int_field_any(root, &["width", "Width"]),
        height: int_field_any(root, &["height", "Height"]),
        locked: bool_field_any(root, &["mapLocked", "locked", "Locked"]),
    }
}

fn map_pixels(roots: &[NbtTag]) -> Option<Pixels> {
    let root = roots.first().and_then(compound)?;
    let colors = byte_array_field_any(root, &["colors", "Colors", "pixels", "Pixels"])?;
    let width = int_field_any(root, &["width", "Width"])
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(128);
    let height = int_field_any(root, &["height", "Height"])
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or_else(|| {
            u32::try_from(colors.len() / 4)
                .ok()
                .and_then(|len| len.checked_div(width))
                .unwrap_or(128)
        });
    if width == 0 || height == 0 {
        return None;
    }
    let expected_len = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    (colors.len() == expected_len).then_some(Pixels {
        width,
        height,
        rgba: colors.iter().map(|value| *value as u8).collect(),
    })
}

fn int_field_any(root: &IndexMap<String, NbtTag>, names: &[&str]) -> Option<i32> {
    names.iter().find_map(|name| int_field(root, name))
}

fn bool_field_any(root: &IndexMap<String, NbtTag>, names: &[&str]) -> Option<bool> {
    names.iter().find_map(|name| bool_field(root, name))
}

fn byte_array_field_any<'a>(
    root: &'a IndexMap<String, NbtTag>,
    names: &[&str],
) -> Option<&'a [i8]> {
    for name in names {
        if let Some(NbtTag::ByteArray(values)) = root.get(*name) {
            return Some(values);
        }
    }
    None
}

pub(crate) fn parse_actor_value(value: &Bytes, report: &mut ScanReport) -> ScanValue {
    match parse_consecutive_roots(value) {
        Ok(tags) => {
            let entities = tags
                .into_iter()
                .map(|tag| parse_entity_from_nbt(tag, report))
                .collect::<Vec<_>>();
            report.entity_count += entities.len();
            ScanValue::ActorEntities(entities)
        }
        Err(error) => {
            report
                .parse_errors
                .push(format!("actorprefix kept raw: {error}"));
            report.raw_entry_count += 1;
            ScanValue::Raw(value.clone())
        }
    }
}

fn parse_biome_data(
    value: &Bytes,
    pos: ChunkPos,
    tag: ChunkRecordTag,
    report: &mut ScanReport,
) -> ChunkValue {
    let result = match tag {
        ChunkRecordTag::Data3D => parse_data3d_with_min_y(value, pos.y_range(ChunkVersion::New).0),
        ChunkRecordTag::Data2D => parse_legacy_data2d(value),
        ChunkRecordTag::Data2DLegacy => parse_data2d_legacy(value),
        _ => unreachable!("biome parser called with a non-biome tag"),
    };
    match result {
        Ok(data) => {
            report.biome_record_count += 1;
            report.biome_layer_count += data.storages.len();
            ChunkValue::BiomeData(data)
        }
        Err(error) => {
            report
                .parse_errors
                .push(format!("{tag:?} biome data kept raw: {error}"));
            report.raw_entry_count += 1;
            ChunkValue::Raw(value.clone())
        }
    }
}

pub(crate) fn parse_legacy_data2d(value: &[u8]) -> Result<BiomeData, String> {
    if value.len() < 768 {
        return Err(format!("Data2D is too short: {}", value.len()));
    }
    let height_map = read_height_map(&value[..512])?;
    let indices = value[512..768]
        .iter()
        .map(|value| u16::from(*value))
        .collect::<Vec<_>>();
    let palette = (0..=255).collect::<Vec<_>>();
    let mut counts = vec![0_u16; palette.len()];
    for index in &indices {
        if let Some(count) = counts.get_mut(usize::from(*index)) {
            *count = count.saturating_add(1);
        }
    }
    Ok(BiomeData {
        version: ChunkVersion::Old,
        height_map,
        storages: vec![BiomeStorage {
            y: None,
            palette,
            indices: Some(indices),
            counts,
        }],
    })
}

pub(crate) fn parse_data2d_legacy(value: &[u8]) -> Result<BiomeData, String> {
    let legacy = crate::biome::Biome2dLegacy::parse(value).map_err(|error| error.to_string())?;
    let indices = legacy
        .biomes
        .iter()
        .map(|sample| u16::from(sample.biome_id))
        .collect::<Vec<_>>();
    let palette = (0..=255).collect::<Vec<_>>();
    let mut counts = vec![0_u16; palette.len()];
    for index in &indices {
        if let Some(count) = counts.get_mut(usize::from(*index)) {
            *count = count.saturating_add(1);
        }
    }
    Ok(BiomeData {
        version: ChunkVersion::Old,
        height_map: legacy.height_map,
        storages: vec![BiomeStorage {
            y: None,
            palette,
            indices: Some(indices),
            counts,
        }],
    })
}

pub(crate) fn parse_data3d(value: &[u8]) -> Result<BiomeData, String> {
    let mut data = parse_data3d_with_min_y(value, 0)?;
    if data.storages.len() == 24 {
        for (index, storage) in data.storages.iter_mut().enumerate() {
            let index = i32::try_from(index)
                .map_err(|_| "Data3D biome storage count exceeds i32".to_string())?;
            storage.y = Some(-64 + index * 16);
        }
    }
    Ok(data)
}

/// Parses a `Data3D` biome payload whose minimum section Y is `min_y`.
pub fn parse_data3d_with_min_y(value: &[u8], min_y: i32) -> Result<BiomeData, String> {
    let Data3dView { height_map, layers } = Data3dView::parse(value)?;
    let storages = layers
        .into_iter()
        .enumerate()
        .map(|(i, layer)| {
            let y = i32::try_from(i)
                .ok()
                .and_then(|index| index.checked_mul(16))
                .and_then(|offset| min_y.checked_add(offset))
                .ok_or_else(|| "Data3D biome storage Y exceeds i32".to_string())?;
            Ok(layer.decode(y))
        })
        .collect::<Result<_, String>>()?;
    Ok(BiomeData {
        version: ChunkVersion::New,
        height_map,
        storages,
    })
}

/// Validated views of the persisted palette and index words. Surface rendering usually
/// needs only one or two y samples per column; it must not expand 4096 cells per layer.
pub(crate) struct Data3dView<'a> {
    pub(crate) height_map: Vec<i16>,
    pub(crate) layers: Vec<Data3dBiomeLayer<'a>>,
}

impl<'a> Data3dView<'a> {
    pub(crate) fn parse(value: &'a [u8]) -> Result<Self, String> {
        let (heights, mut source) = value
            .split_at_checked(512)
            .ok_or_else(|| format!("Data3D is too short: {}", value.len()))?;
        let height_map = read_height_map(heights)?;
        let mut layers = Vec::new();
        while let Some((&header, rest)) = source.split_first() {
            source = rest;
            let bits = header >> 1;
            layers.push(match header {
                0xff => Data3dBiomeLayer::Missing,
                _ if bits == 0 => {
                    let id = read_i32_le(source, 0)?;
                    source = &source[4..];
                    Data3dBiomeLayer::Uniform(biome_id(id))
                }
                _ => {
                    if !matches!(bits, 1 | 2 | 3 | 4 | 5 | 6 | 8 | 16) {
                        return Err(format!("unsupported biome bits-per-value: {bits}"));
                    }
                    let (words, rest) = source.split_at_checked(packed_word_count(bits) * 4)
                        .ok_or_else(|| "biome palette words are truncated".to_string())?;
                    let len = read_i32_le(rest, 0)?;
                    let palette_len = usize::try_from(len)
                        .map_err(|_| format!("invalid biome palette length: {len}"))?;
                    if palette_len > MAX_BIOME_PALETTE_LEN {
                        return Err(format!("biome palette length {palette_len} exceeds maximum {MAX_BIOME_PALETTE_LEN}"));
                    }
                    let (palette, rest) = rest[4..].split_at_checked(palette_len * 4)
                        .ok_or_else(|| "i32 field is truncated".to_string())?;
                    source = rest;
                    Data3dBiomeLayer::Packed { bits, words, palette }
                }
            });
        }
        Ok(Self { height_map, layers })
    }
}

pub(crate) enum Data3dBiomeLayer<'a> {
    // Keep the existing distinction between the on-disk 0xff marker and a uniform palette.
    Missing,
    Uniform(u32),
    Packed {
        bits: u8,
        words: &'a [u8],
        palette: &'a [u8],
    },
}

impl Data3dBiomeLayer<'_> {
    pub(crate) fn id_at(&self, x: u8, y: u8, z: u8) -> Option<u32> {
        if x >= 16 || y >= 16 || z >= 16 {
            return None;
        }
        match *self {
            Self::Missing => None,
            Self::Uniform(id) => Some(id),
            Self::Packed {
                bits,
                words,
                palette,
            } => {
                let per_word = usize::from(32 / bits);
                let index = crate::block_storage_index(x, y, z);
                let word = read_biome_word(words, index / per_word * 4)?;
                let palette_index = ((word >> ((index % per_word) * usize::from(bits)))
                    & biome_mask(bits)) as usize;
                read_biome_word(palette, palette_index * 4).map(|word| biome_id(word as i32))
            }
        }
    }

    fn decode(self, y: i32) -> BiomeStorage {
        let (palette, indices, counts) = match self {
            Self::Missing => (vec![u32::MAX], None, vec![4096]),
            Self::Uniform(id) => (vec![id], Some(vec![0; 4096]), vec![4096]),
            Self::Packed {
                bits,
                words,
                palette,
            } => {
                let palette = palette
                    .chunks_exact(4)
                    .map(|bytes| {
                        biome_id(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
                    })
                    .collect::<Vec<_>>();
                let mut counts = vec![0_u16; palette.len()];
                let mut indices = Vec::with_capacity(4096);
                let per_word = usize::from(32 / bits);
                let mask = biome_mask(bits);
                for bytes in words.chunks_exact(4) {
                    let mut word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                    for _ in 0..per_word.min(4096 - indices.len()) {
                        let index = (word & mask) as u16;
                        if let Some(count) = counts.get_mut(usize::from(index)) {
                            *count += 1;
                        }
                        indices.push(index);
                        word >>= bits;
                    }
                }
                (palette, Some(indices), counts)
            }
        };
        BiomeStorage {
            y: Some(y),
            palette,
            indices,
            counts,
        }
    }
}

fn read_biome_word(bytes: &[u8], offset: usize) -> Option<u32> {
    let bytes = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn biome_mask(bits: u8) -> u32 {
    (1_u32 << bits) - 1
}

fn biome_id(raw: i32) -> u32 {
    u32::try_from(raw).unwrap_or(u32::MAX)
}

fn read_height_map(value: &[u8]) -> Result<Vec<i16>, String> {
    if value.len() != 512 {
        return Err(format!("height map must be 512 bytes, got {}", value.len()));
    }
    Ok(value
        .chunks_exact(2)
        .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
        .collect())
}

fn encode_biome_storage(storage: &BiomeStorage) -> WorldResult<Vec<u8>> {
    if storage.palette.is_empty() {
        return Err(BedrockWorldError::Validation(
            "biome storage palette cannot be empty".to_string(),
        ));
    }
    if storage.palette.as_slice() == [u32::MAX] && storage.indices.is_none() {
        return Ok(vec![0xff]);
    }
    if storage.palette.len() == 1
        && storage
            .indices
            .as_ref()
            .is_none_or(|indices| indices.len() == 4096 && indices.iter().all(|index| *index == 0))
    {
        let mut bytes = Vec::with_capacity(5);
        bytes.push(0);
        let id = i32::try_from(storage.palette[0])
            .map_err(|_| BedrockWorldError::Validation("biome id does not fit i32".to_string()))?;
        bytes.extend_from_slice(&id.to_le_bytes());
        return Ok(bytes);
    }
    let indices = storage.indices.as_ref().ok_or_else(|| {
        BedrockWorldError::Validation("non-uniform biome storage requires indices".to_string())
    })?;
    if indices.len() != 4096 {
        return Err(BedrockWorldError::Validation(format!(
            "biome storage requires 4096 indices, got {}",
            indices.len()
        )));
    }
    let bits = bits_per_palette_index(storage.palette.len())?;
    let mut bytes = Vec::new();
    bytes.push(bits << 1);
    bytes.extend_from_slice(&pack_indices(indices, bits)?);
    let palette_len = i32::try_from(storage.palette.len()).map_err(|_| {
        BedrockWorldError::Validation("biome palette length does not fit i32".to_string())
    })?;
    bytes.extend_from_slice(&palette_len.to_le_bytes());
    for id in &storage.palette {
        let id = i32::try_from(*id)
            .map_err(|_| BedrockWorldError::Validation("biome id does not fit i32".to_string()))?;
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    Ok(bytes)
}

fn packed_word_count(bits_per_value: u8) -> usize {
    if bits_per_value == 0 {
        return 0;
    }
    let values_per_word = usize::from(32 / bits_per_value);
    4096_usize.div_ceil(values_per_word)
}

fn bits_per_palette_index(palette_len: usize) -> WorldResult<u8> {
    let max_index = palette_len.saturating_sub(1);
    for bits in [1_u8, 2, 3, 4, 5, 6, 8, 16] {
        if max_index < (1_usize << bits) {
            return Ok(bits);
        }
    }
    Err(BedrockWorldError::Validation(format!(
        "biome palette length {palette_len} exceeds encodable range"
    )))
}

fn pack_indices(indices: &[u16], bits_per_value: u8) -> WorldResult<Vec<u8>> {
    if !matches!(bits_per_value, 1 | 2 | 3 | 4 | 5 | 6 | 8 | 16) {
        return Err(BedrockWorldError::Validation(format!(
            "unsupported biome bits-per-value: {bits_per_value}"
        )));
    }
    let values_per_word = usize::from(32 / bits_per_value);
    let mask = (1_u32 << bits_per_value) - 1;
    let mut bytes = Vec::with_capacity(packed_word_count(bits_per_value) * 4);
    for chunk in indices.chunks(values_per_word) {
        let mut word = 0_u32;
        for (offset, value) in chunk.iter().enumerate() {
            let value = u32::from(*value);
            if value > mask {
                return Err(BedrockWorldError::Validation(format!(
                    "biome index {value} exceeds {bits_per_value}-bit palette"
                )));
            }
            word |= value << (offset * usize::from(bits_per_value));
        }
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    Ok(bytes)
}

fn read_i32_le(value: &[u8], offset: usize) -> Result<i32, String> {
    let bytes = value
        .get(offset..offset + 4)
        .ok_or_else(|| "i32 field is truncated".to_string())?;
    Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn parse_hardcoded_spawn_areas(value: &Bytes, report: &mut ScanReport) -> ChunkValue {
    match read_hardcoded_spawn_areas(value) {
        Ok(areas) => {
            report.hardcoded_spawn_area_count += areas.len();
            ChunkValue::HardcodedSpawnAreas(areas)
        }
        Err(error) => {
            report
                .parse_errors
                .push(format!("hardcoded spawn areas kept raw: {error}"));
            report.raw_entry_count += 1;
            ChunkValue::Raw(value.clone())
        }
    }
}

fn read_hardcoded_spawn_areas(value: &[u8]) -> Result<Vec<HardcodedSpawnArea>, String> {
    let count = usize::try_from(read_i32_le(value, 0)?)
        .map_err(|_| "hardcoded spawn area count cannot be negative".to_string())?;
    let expected_len = 4 + count * 25;
    if value.len() != expected_len {
        return Err(format!(
            "expected {expected_len} bytes, got {}",
            value.len()
        ));
    }
    let mut areas = Vec::with_capacity(count);
    for index in 0..count {
        let offset = 4 + index * 25;
        areas.push(HardcodedSpawnArea {
            kind: match value[offset + 24] {
                1 => HardcodedSpawnAreaKind::NetherFortress,
                2 => HardcodedSpawnAreaKind::SwampHut,
                3 => HardcodedSpawnAreaKind::OceanMonument,
                5 => HardcodedSpawnAreaKind::PillagerOutpost,
                value => HardcodedSpawnAreaKind::Unknown(value),
            },
            min: [
                read_i32_le(value, offset)?,
                read_i32_le(value, offset + 4)?,
                read_i32_le(value, offset + 8)?,
            ],
            max: [
                read_i32_le(value, offset + 12)?,
                read_i32_le(value, offset + 16)?,
                read_i32_le(value, offset + 20)?,
            ],
        });
    }
    Ok(areas)
}

pub(crate) fn parse_block_entities(value: &Bytes, report: &mut ScanReport) -> ChunkValue {
    match parse_consecutive_roots(value) {
        Ok(tags) => {
            let block_entities = tags
                .into_iter()
                .map(|tag| parse_block_entity_from_nbt(tag, report))
                .collect::<Vec<_>>();
            report.block_entity_count += block_entities.len();
            ChunkValue::BlockEntities(block_entities)
        }
        Err(error) => {
            report
                .parse_errors
                .push(format!("block entities kept raw: {error}"));
            report.raw_entry_count += 1;
            ChunkValue::Raw(value.clone())
        }
    }
}

fn parse_entities_chunk_record(value: &Bytes, report: &mut ScanReport) -> ChunkValue {
    match parse_consecutive_roots(value) {
        Ok(tags) => {
            let entities = tags
                .into_iter()
                .map(|tag| parse_entity_from_nbt(tag, report))
                .collect::<Vec<_>>();
            report.entity_count += entities.len();
            ChunkValue::Entities(entities)
        }
        Err(error) => {
            report
                .parse_errors
                .push(format!("entities kept raw: {error}"));
            report.raw_entry_count += 1;
            ChunkValue::Raw(value.clone())
        }
    }
}

pub(crate) fn parse_entities_from_value(value: &Bytes, report: &mut ScanReport) -> Vec<Actor> {
    match parse_actor_value(value, report) {
        ScanValue::ActorEntities(entities) => entities,
        _ => Vec::new(),
    }
}

pub(crate) fn parse_block_entities_from_value(
    value: &Bytes,
    report: &mut ScanReport,
) -> Vec<BlockEntity> {
    match parse_block_entities(value, report) {
        ChunkValue::BlockEntities(block_entities) => block_entities,
        _ => Vec::new(),
    }
}

fn parse_tick_records(value: &Bytes, name: &str, report: &mut ScanReport) -> ChunkValue {
    match parse_consecutive_roots(value) {
        Ok(tags) if tags.iter().all(|tag| matches!(tag, NbtTag::Compound(_))) => {
            if name == "pending ticks" {
                ChunkValue::PendingTicks(tags)
            } else {
                ChunkValue::RandomTicks(tags)
            }
        }
        Ok(_) => {
            report
                .parse_errors
                .push(format!("{name} contain a non-compound NBT root"));
            report.raw_entry_count += 1;
            ChunkValue::Raw(value.clone())
        }
        Err(error) => {
            report
                .parse_errors
                .push(format!("{name} kept raw: {error}"));
            report.raw_entry_count += 1;
            ChunkValue::Raw(value.clone())
        }
    }
}

fn parse_entity_from_nbt(nbt: NbtTag, report: &mut ScanReport) -> Actor {
    let items = collect_item_stacks(&nbt);
    report.item_count += items.len();
    let root = compound(&nbt);
    Actor {
        identifier: root.and_then(entity_identifier),
        definitions: root.map_or_else(Vec::new, entity_definitions),
        unique_id: root.and_then(|root| long_field(root, "UniqueID")),
        position: root.and_then(|root| vec3_f64_field(root, "Pos")),
        rotation: root.and_then(|root| vec2_f32_field(root, "Rotation")),
        motion: root.and_then(|root| vec3_f32_field(root, "Motion")),
        items,
        nbt,
    }
}

pub(crate) fn parse_block_entity_from_nbt(nbt: NbtTag, report: &mut ScanReport) -> BlockEntity {
    let items = collect_item_stacks(&nbt);
    report.item_count += items.len();
    let root = compound(&nbt);
    BlockEntity {
        id: root
            .and_then(|root| string_field(root, "id"))
            .map(ToString::to_string),
        position: root.and_then(|root| {
            Some([
                int_field(root, "x")?,
                int_field(root, "y")?,
                int_field(root, "z")?,
            ])
        }),
        is_movable: root.and_then(|root| bool_field(root, "isMovable")),
        custom_name: root
            .and_then(|root| string_field(root, "CustomName"))
            .map(ToString::to_string),
        items,
        nbt,
    }
}

pub(crate) fn collect_item_stacks(tag: &NbtTag) -> Vec<ItemStack> {
    let mut items = Vec::new();
    collect_item_stacks_into(tag, &mut items);
    items
}

fn collect_item_stacks_into(tag: &NbtTag, items: &mut Vec<ItemStack>) {
    match tag {
        NbtTag::Compound(root) => {
            if looks_like_item_stack(root) {
                items.push(ItemStack {
                    name: string_field(root, "Name")
                        .or_else(|| string_field(root, "name"))
                        .map(ToString::to_string),
                    count: int_field(root, "Count"),
                    damage: int_field(root, "Damage").or_else(|| int_field(root, "Aux")),
                    was_picked_up: bool_field(root, "WasPickedUp"),
                    has_block: root.contains_key("Block"),
                    has_tag: root.contains_key("tag"),
                    nbt: tag.clone(),
                });
            }
            for value in root.values() {
                collect_item_stacks_into(value, items);
            }
        }
        NbtTag::List(values) => {
            for value in values {
                collect_item_stacks_into(value, items);
            }
        }
        _ => {}
    }
}

fn looks_like_item_stack(root: &IndexMap<String, NbtTag>) -> bool {
    (root.contains_key("Name") || root.contains_key("name")) && root.contains_key("Count")
}

fn should_try_nbt_plain_key(name: &str) -> bool {
    matches!(
        name,
        "AutonomousEntities"
            | "autonomousentities"
            | "BiomeData"
            | "LevelChunkMetaDataDictionary"
            | "LocalPlayer"
            | "Nether"
            | "Overworld"
            | "TheEnd"
            | "WorldClocks"
            | "mobevents"
            | "scoreboard"
    )
}

fn entity_identifier(root: &IndexMap<String, NbtTag>) -> Option<String> {
    string_field(root, "identifier")
        .or_else(|| string_field(root, "Identifier"))
        .or_else(|| string_field(root, "id"))
        .map(ToString::to_string)
}

fn entity_definitions(root: &IndexMap<String, NbtTag>) -> Vec<String> {
    match root.get("definitions").or_else(|| root.get("Definitions")) {
        Some(NbtTag::List(values)) => values
            .iter()
            .filter_map(|value| match value {
                NbtTag::String(value) => Some(value.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn compound(tag: &NbtTag) -> Option<&IndexMap<String, NbtTag>> {
    match tag {
        NbtTag::Compound(root) => Some(root),
        _ => None,
    }
}

fn string_field<'a>(root: &'a IndexMap<String, NbtTag>, key: &str) -> Option<&'a str> {
    match root.get(key) {
        Some(NbtTag::String(value)) => Some(value.as_str()),
        _ => None,
    }
}

fn bool_field(root: &IndexMap<String, NbtTag>, key: &str) -> Option<bool> {
    match root.get(key) {
        Some(NbtTag::Byte(value)) => Some(*value != 0),
        Some(NbtTag::Short(value)) => Some(*value != 0),
        Some(NbtTag::Int(value)) => Some(*value != 0),
        _ => None,
    }
}

fn int_field(root: &IndexMap<String, NbtTag>, key: &str) -> Option<i32> {
    match root.get(key) {
        Some(NbtTag::Byte(value)) => Some(i32::from(*value)),
        Some(NbtTag::Short(value)) => Some(i32::from(*value)),
        Some(NbtTag::Int(value)) => Some(*value),
        Some(NbtTag::Long(value)) => i32::try_from(*value).ok(),
        _ => None,
    }
}

fn long_field(root: &IndexMap<String, NbtTag>, key: &str) -> Option<i64> {
    match root.get(key) {
        Some(NbtTag::Byte(value)) => Some(i64::from(*value)),
        Some(NbtTag::Short(value)) => Some(i64::from(*value)),
        Some(NbtTag::Int(value)) => Some(i64::from(*value)),
        Some(NbtTag::Long(value)) => Some(*value),
        _ => None,
    }
}

fn f64_value(tag: &NbtTag) -> Option<f64> {
    match tag {
        NbtTag::Float(value) => Some(f64::from(*value)),
        NbtTag::Double(value) => Some(*value),
        NbtTag::Int(value) => Some(f64::from(*value)),
        NbtTag::Long(value) => Some(*value as f64),
        _ => None,
    }
}

fn f32_value(tag: &NbtTag) -> Option<f32> {
    match tag {
        NbtTag::Float(value) => Some(*value),
        NbtTag::Double(value) => Some(*value as f32),
        NbtTag::Int(value) => Some(*value as f32),
        _ => None,
    }
}

fn vec3_f64_field(root: &IndexMap<String, NbtTag>, key: &str) -> Option<[f64; 3]> {
    let Some(NbtTag::List(values)) = root.get(key) else {
        return None;
    };
    Some([
        f64_value(values.first()?)?,
        f64_value(values.get(1)?)?,
        f64_value(values.get(2)?)?,
    ])
}

fn vec3_f32_field(root: &IndexMap<String, NbtTag>, key: &str) -> Option<[f32; 3]> {
    let Some(NbtTag::List(values)) = root.get(key) else {
        return None;
    };
    Some([
        f32_value(values.first()?)?,
        f32_value(values.get(1)?)?,
        f32_value(values.get(2)?)?,
    ])
}

fn vec2_f32_field(root: &IndexMap<String, NbtTag>, key: &str) -> Option<[f32; 2]> {
    let Some(NbtTag::List(values)) = root.get(key) else {
        return None;
    };
    Some([f32_value(values.first()?)?, f32_value(values.get(1)?)?])
}

fn read_i32(value: &[u8]) -> Option<i32> {
    let bytes: [u8; 4] = value.get(..4)?.try_into().ok()?;
    Some(i32::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nbt::serialize_root;
    use crate::storage::{
        MemoryStorage, StorageBatch, StorageReadOptions, StorageScanOutcome, WorldStorage,
    };

    struct KeyOnlySummaryStorage {
        key: Bytes,
    }

    impl WorldStorage for KeyOnlySummaryStorage {
        fn get(&self, _key: &[u8]) -> WorldResult<Option<Bytes>> {
            Ok(None)
        }

        fn put(&self, _key: &[u8], _value: &[u8]) -> WorldResult<()> {
            Err(BedrockWorldError::ReadOnly)
        }

        fn delete(&self, _key: &[u8]) -> WorldResult<()> {
            Err(BedrockWorldError::ReadOnly)
        }

        fn for_each_key(
            &self,
            _options: StorageReadOptions,
            visitor: &mut (dyn FnMut(&[u8]) -> WorldResult<StorageVisitorControl> + Send),
        ) -> WorldResult<StorageScanOutcome> {
            let _ = visitor(&self.key)?;
            Ok(StorageScanOutcome::empty())
        }

        fn for_each_prefix(
            &self,
            _prefix: &[u8],
            _options: StorageReadOptions,
            _visitor: &mut (dyn FnMut(&[u8], &Bytes) -> WorldResult<StorageVisitorControl> + Send),
        ) -> WorldResult<StorageScanOutcome> {
            Err(BedrockWorldError::Validation(
                "summary parsing requested values".to_string(),
            ))
        }

        fn write_batch(&self, _batch: &StorageBatch) -> WorldResult<()> {
            Err(BedrockWorldError::ReadOnly)
        }

        fn flush(&self) -> WorldResult<()> {
            Ok(())
        }
    }

    #[test]
    fn item_stack_extracts_common_fields() {
        let item = NbtTag::Compound(IndexMap::from([
            (
                "Name".to_string(),
                NbtTag::String("minecraft:stone".to_string()),
            ),
            ("Count".to_string(), NbtTag::Byte(5)),
            ("Damage".to_string(), NbtTag::Short(1)),
            ("WasPickedUp".to_string(), NbtTag::Byte(1)),
        ]));

        let items = collect_item_stacks(&item);

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name.as_deref(), Some("minecraft:stone"));
        assert_eq!(items[0].count, Some(5));
        assert_eq!(items[0].damage, Some(1));
        assert_eq!(items[0].was_picked_up, Some(true));
    }

    #[test]
    fn entity_extracts_identifier_position_and_items() {
        let entity = NbtTag::Compound(IndexMap::from([
            (
                "identifier".to_string(),
                NbtTag::String("minecraft:pig".to_string()),
            ),
            (
                "Pos".to_string(),
                NbtTag::List(vec![
                    NbtTag::Float(1.0),
                    NbtTag::Float(2.0),
                    NbtTag::Float(3.0),
                ]),
            ),
            (
                "Inventory".to_string(),
                NbtTag::List(vec![NbtTag::Compound(IndexMap::from([
                    (
                        "Name".to_string(),
                        NbtTag::String("minecraft:dirt".to_string()),
                    ),
                    ("Count".to_string(), NbtTag::Byte(1)),
                ]))]),
            ),
        ]));
        let bytes = Bytes::from(serialize_root(&entity).expect("serialize"));
        let mut report = ScanReport::default();

        let value = parse_actor_value(&bytes, &mut report);

        let ScanValue::ActorEntities(entities) = value else {
            panic!("expected entity value");
        };
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].identifier.as_deref(), Some("minecraft:pig"));
        assert_eq!(entities[0].position, Some([1.0, 2.0, 3.0]));
        assert_eq!(entities[0].items.len(), 1);
    }

    #[test]
    fn block_entity_extracts_container_items() {
        let block_entity = NbtTag::Compound(IndexMap::from([
            ("id".to_string(), NbtTag::String("Chest".to_string())),
            ("x".to_string(), NbtTag::Int(1)),
            ("y".to_string(), NbtTag::Int(2)),
            ("z".to_string(), NbtTag::Int(3)),
            ("isMovable".to_string(), NbtTag::Byte(1)),
            (
                "Items".to_string(),
                NbtTag::List(vec![NbtTag::Compound(IndexMap::from([
                    (
                        "Name".to_string(),
                        NbtTag::String("minecraft:apple".to_string()),
                    ),
                    ("Count".to_string(), NbtTag::Byte(2)),
                ]))]),
            ),
        ]));
        let bytes = Bytes::from(serialize_root(&block_entity).expect("serialize"));
        let mut report = ScanReport::default();

        let value = parse_block_entities(&bytes, &mut report);

        let ChunkValue::BlockEntities(block_entities) = value else {
            panic!("expected block entities");
        };
        assert_eq!(block_entities.len(), 1);
        assert_eq!(block_entities[0].id.as_deref(), Some("Chest"));
        assert_eq!(block_entities[0].position, Some([1, 2, 3]));
        assert_eq!(block_entities[0].items.len(), 1);
    }

    #[test]
    fn biome_lookup_uses_xz_plane_storage_order() {
        let mut indices = vec![0_u16; 4096];
        indices[crate::block_storage_index(1, 2, 3)] = 2;
        let storage = BiomeStorage {
            y: Some(0),
            palette: vec![10, 20, 30],
            indices: Some(indices),
            counts: vec![4095, 0, 1],
        };

        assert_eq!(storage.biome_id_at(1, 2, 3), Some(30));
        assert_eq!(storage.biome_id_at(1, 3, 3), Some(10));
    }

    #[test]
    fn hsa_records_roundtrip_reference_binary_layout() {
        let areas = vec![HardcodedSpawnArea {
            kind: HardcodedSpawnAreaKind::PillagerOutpost,
            min: [1, 2, 3],
            max: [4, 5, 6],
        }];

        let bytes = encode_hardcoded_spawn_areas(&areas).expect("encode hsa");
        let decoded = decode_hardcoded_spawn_areas(&bytes).expect("decode hsa");

        assert_eq!(bytes.len(), 29);
        assert_eq!(decoded, areas);
    }

    #[test]
    fn biome2d_and_biome3d_codecs_roundtrip() {
        let height_map = (0..256).map(|value| value as i16).collect::<Vec<_>>();
        let biomes = (0..256).map(|value| value as u8).collect::<Vec<_>>();
        let data2d = Biome2d::new(height_map.clone(), biomes.clone()).expect("2d");
        assert_eq!(
            Biome2d::parse(&data2d.encode().expect("encode")).expect("parse"),
            data2d
        );

        let storage = BiomeStorage {
            y: Some(0),
            palette: vec![1, 2],
            indices: Some(vec![0; 4096]),
            counts: vec![4096, 0],
        };
        let data3d = Biome3d::new(height_map, vec![storage]).expect("3d");
        assert_eq!(
            Biome3d::parse(&data3d.encode().expect("encode")).expect("parse"),
            data3d
        );

        let inherited = Biome3d::new(
            vec![0; 256],
            vec![BiomeStorage {
                y: Some(0),
                palette: vec![u32::MAX],
                indices: None,
                counts: vec![4096],
            }],
        )
        .expect("inherited biome storage");
        assert_eq!(
            Biome3d::parse(&inherited.encode().expect("encode inherited"))
                .expect("parse inherited"),
            inherited
        );
    }

    #[test]
    fn scanned_data3d_storages_use_dimension_min_y_independent_of_layer_count() {
        let mut payload = vec![0_u8; 512];
        payload.extend(std::iter::repeat_n(0xff, 25));
        let pos = ChunkPos {
            x: 0,
            z: 0,
            dimension: crate::Dimension::Overworld,
        };
        let records = [ChunkRecord {
            key: crate::ChunkKey::new(pos, ChunkRecordTag::Data3D),
            value: Bytes::from(payload),
        }];

        let parsed = Chunk::new(pos, &records, ScanOptions::structured());
        let ChunkValue::BiomeData(data) = &parsed.records[0].value else {
            panic!("expected parsed biome data");
        };
        assert_eq!(
            data.storages.first().and_then(|storage| storage.y),
            Some(-64)
        );
        assert_eq!(
            data.storages.last().and_then(|storage| storage.y),
            Some(320)
        );
    }

    #[test]
    fn map_and_global_records_extract_typed_fields() {
        let map_root = NbtTag::Compound(IndexMap::from([
            ("dimension".to_string(), NbtTag::Int(0)),
            ("xCenter".to_string(), NbtTag::Int(10)),
            ("zCenter".to_string(), NbtTag::Int(-20)),
            ("scale".to_string(), NbtTag::Byte(2)),
            ("width".to_string(), NbtTag::Short(2)),
            ("height".to_string(), NbtTag::Short(2)),
            ("mapLocked".to_string(), NbtTag::Byte(1)),
            (
                "colors".to_string(),
                NbtTag::ByteArray(vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
            ),
        ]));
        let map_bytes = Bytes::from(serialize_root(&map_root).expect("serialize"));
        let map = decode_map_item(MapItemId::unchecked("5"), map_bytes).expect("map");

        assert_eq!(map.known_fields.center_x, Some(10));
        assert_eq!(map.known_fields.width, Some(2));
        assert_eq!(map.known_fields.height, Some(2));
        assert_eq!(map.known_fields.locked, Some(true));
        assert_eq!(
            map.pixels.as_ref().map(|pixels| pixels.rgba.as_slice()),
            Some(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16][..])
        );

        let global = global::parse(
            GlobalRecordKind::Scoreboard,
            encode_consecutive_roots(&[NbtTag::Compound(IndexMap::new())]).expect("encode"),
        )
        .expect("global");
        assert_eq!(global.kind(), &GlobalRecordKind::Scoreboard);
    }

    #[test]
    fn chunk_record_parser_preserves_legacy_terrain_structure() {
        let records = vec![ChunkRecord {
            key: crate::ChunkKey::new(
                ChunkPos {
                    x: 0,
                    z: 0,
                    dimension: crate::Dimension::Overworld,
                },
                ChunkRecordTag::LegacyTerrain,
            ),
            value: Bytes::from(vec![0; crate::chunk::LEGACY_TERRAIN_VALUE_LEN]),
        }];

        let parsed = Chunk::new(
            ChunkPos {
                x: 0,
                z: 0,
                dimension: crate::Dimension::Overworld,
            },
            &records,
            ScanOptions::full(),
        );

        assert_eq!(parsed.report.legacy_terrain_count, 1);
        assert!(matches!(
            parsed.records[0].value,
            ChunkValue::LegacyTerrain(_)
        ));
    }

    #[test]
    fn chunk_record_parser_counts_legacy_subchunks() {
        let mut value = vec![0; crate::chunk::LEGACY_SUBCHUNK_MIN_VALUE_LEN];
        value[0] = 2;
        let records = vec![ChunkRecord {
            key: crate::ChunkKey::subchunk(
                ChunkPos {
                    x: 0,
                    z: 0,
                    dimension: crate::Dimension::Overworld,
                },
                0,
            ),
            value: Bytes::from(value),
        }];

        let parsed = Chunk::new(
            ChunkPos {
                x: 0,
                z: 0,
                dimension: crate::Dimension::Overworld,
            },
            &records,
            ScanOptions::full(),
        );

        assert_eq!(parsed.report.subchunk_count, 1);
        assert_eq!(parsed.report.legacy_subchunk_count, 1);
        assert!(matches!(
            parsed.records[0].value,
            ChunkValue::SubChunk(SubChunk {
                format: SubChunkFormat::LegacySubChunk(_),
                ..
            })
        ));
    }

    #[test]
    fn malformed_known_chunk_records_are_reported_as_parse_errors() {
        let pos = ChunkPos {
            x: 0,
            z: 0,
            dimension: crate::Dimension::Overworld,
        };
        let records = vec![
            ChunkRecord {
                key: crate::ChunkKey::subchunk(pos, 0),
                value: Bytes::from_static(&[8]),
            },
            ChunkRecord {
                key: crate::ChunkKey::new(pos, ChunkRecordTag::Version),
                value: Bytes::new(),
            },
            ChunkRecord {
                key: crate::ChunkKey::new(pos, ChunkRecordTag::FinalizedState),
                value: Bytes::from_static(&[1, 2, 3]),
            },
            ChunkRecord {
                key: crate::ChunkKey::new(pos, ChunkRecordTag::Data3D),
                value: Bytes::from_static(&[0]),
            },
        ];

        let parsed = Chunk::new(pos, &records, ScanOptions::full());
        assert_eq!(parsed.report.parse_errors.len(), 4);
        assert_eq!(parsed.report.raw_entry_count, 4);
        assert!(
            parsed
                .records
                .iter()
                .all(|record| matches!(record.value, ChunkValue::Raw(_)))
        );
    }

    #[test]
    fn malformed_map_nbt_is_raw_instead_of_an_empty_typed_map() {
        let mut report = ScanReport::default();
        let parsed = parse_map_value("7", &Bytes::from_static(&[10, 0]), &mut report);

        assert!(matches!(parsed, ScanValue::Raw(_)));
        assert_eq!(report.map_item_count, 0);
        assert_eq!(report.raw_entry_count, 1);
        assert_eq!(report.parse_errors.len(), 1);
    }

    #[test]
    fn borrowed_chunk_record_parser_leaves_source_records_available() {
        let pos = ChunkPos {
            x: 4,
            z: -7,
            dimension: crate::Dimension::Overworld,
        };
        let records = vec![ChunkRecord {
            key: crate::ChunkKey::new(pos, ChunkRecordTag::Version),
            value: Bytes::from_static(&[42]),
        }];

        let parsed = Chunk::new(pos, &records, ScanOptions::summary());

        assert_eq!((records[0].value[0], parsed.report.entry_count), (42, 1));
    }

    #[test]
    fn summary_parse_does_not_retain_raw_entries() {
        let storage = MemoryStorage::new();
        let chunk_key = crate::ChunkKey::new(
            ChunkPos {
                x: 0,
                z: 0,
                dimension: crate::Dimension::Overworld,
            },
            ChunkRecordTag::Version,
        );
        storage
            .put(&chunk_key.encode(), &[1])
            .expect("insert chunk version");
        storage
            .put(
                b"~local_player",
                &serialize_root(&NbtTag::Compound(IndexMap::new())).expect("serialize"),
            )
            .expect("insert player");

        let parsed = parse_world(
            LevelDatDocument {
                header: crate::LevelDatHeader {
                    version: 10,
                    declared_len: 0,
                    actual_payload_len: 0,
                },
                root: NbtTag::Compound(IndexMap::new()),
                warnings: Vec::new(),
            },
            &storage,
            ScanOptions::summary(),
        )
        .expect("parse summary");

        assert_eq!(parsed.report.entry_count, 2);
        assert_eq!(parsed.report.chunk_count, 1);
        assert!(parsed.entries.is_empty());
    }

    #[test]
    fn summary_parse_uses_key_scan_without_actor_resolution() {
        let chunk_key = crate::ChunkKey::new(
            ChunkPos {
                x: 3,
                z: -4,
                dimension: crate::Dimension::Overworld,
            },
            ChunkRecordTag::Version,
        );
        let storage = KeyOnlySummaryStorage {
            key: chunk_key.encode(),
        };

        let parsed = parse_world(
            LevelDatDocument::new(10, NbtTag::Compound(IndexMap::new())),
            &storage,
            ScanOptions::summary(),
        )
        .expect("parse summary");

        assert_eq!(parsed.report.entry_count, 1);
        assert_eq!(parsed.report.chunk_count, 1);
        assert!(parsed.entries.is_empty());
    }
}
