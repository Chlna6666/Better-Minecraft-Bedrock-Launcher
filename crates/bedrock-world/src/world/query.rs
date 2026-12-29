//! Minecraft player discovery, chunk, SubChunk, biome, and surface queries.

use super::*;

const CHUNK_ANCHOR_TAGS: [ChunkRecordTag; 7] = [
    ChunkRecordTag::Version,
    ChunkRecordTag::VersionOld,
    ChunkRecordTag::Data3D,
    ChunkRecordTag::Data2D,
    ChunkRecordTag::Data2DLegacy,
    ChunkRecordTag::LegacyTerrain,
    ChunkRecordTag::FinalizedState,
];
const MAX_ENCODED_CHUNK_KEY_BYTES: usize = 14;
const SURFACE_READ_WINDOW_CHUNKS: usize = 96;
const SURFACE_READ_WINDOW_BYTES: usize = 8 * 1024 * 1024;

struct ExactRenderReads<'s> {
    storage: &'s dyn WorldStorage,
    window: Option<Box<dyn crate::storage::WorldExactReadWindow + 's>>,
}

impl ExactRenderReads<'_> {
    fn get(
        &mut self,
        keys: &[Bytes],
        options: StorageReadOptions,
    ) -> Result<Vec<Option<Bytes>>> {
        if let Some(window) = &mut self.window {
            window.get_many_ordered(keys, options)
        } else {
            self.storage.get_many_ordered(keys, options)
        }
    }
}

#[derive(Clone, Copy, Default)]
struct RequestedSurfaceBands([u64; 4]);

impl RequestedSurfaceBands {
    fn record(&mut self, y: i8) {
        let offset = usize::from(y.cast_unsigned());
        self.0[offset / 64] |= 1 << (offset % 64);
    }

    fn contains(self, y: i8) -> bool {
        let offset = usize::from(y.cast_unsigned());
        self.0[offset / 64] & (1 << (offset % 64)) != 0
    }
}

impl<S> World<S>
where
    S: StorageBackend,
{
    /// Checks whether one chunk has a canonical persisted Bedrock chunk record.
    pub fn check_chunk_saved(&self, pos: ChunkPos) -> Result<bool> {
        Ok(self.chunk_keys_exist([pos], false)?.pop().unwrap_or(false))
    }

    pub(crate) fn chunk_keys_exist(
        &self,
        positions: impl IntoIterator<Item = ChunkPos>,
        include_any_record: bool,
    ) -> Result<Vec<bool>> {
        let positions = positions.into_iter().collect::<Vec<_>>();
        if positions.is_empty() {
            return Ok(Vec::new());
        }

        let key_count = positions.len().saturating_mul(CHUNK_ANCHOR_TAGS.len());
        let mut keys = crate::storage::StorageKeyBatchBuilder::with_capacity(
            key_count.saturating_mul(MAX_ENCODED_CHUNK_KEY_BYTES),
            key_count,
        );
        for &pos in &positions {
            for tag in CHUNK_ANCHOR_TAGS {
                let encoded = ChunkKey::new(pos, tag).encode_inline();
                keys.push(encoded.as_bytes());
            }
        }
        let keys = keys.finish();
        let values = self.storage().get_many(keys.keys())?;

        let mut exists = positions
            .iter()
            .enumerate()
            .map(|(position_index, _)| {
                let base = position_index.saturating_mul(CHUNK_ANCHOR_TAGS.len());
                (0..CHUNK_ANCHOR_TAGS.len()).any(|tag_index| {
                    values
                        .get(base.saturating_add(tag_index))
                        .is_some_and(Option::is_some)
                })
            })
            .collect::<Vec<_>>();

        if include_any_record {
            for (&pos, exists) in positions.iter().zip(&mut exists) {
                if *exists {
                    continue;
                }
                let anchor_key = ChunkKey::new(pos, ChunkRecordTag::Version).encode_inline();
                let prefix = &anchor_key.as_bytes()[..anchor_key.len().saturating_sub(1)];
                self.storage().for_each_prefix_key(
                    prefix,
                    StorageReadOptions::default(),
                    &mut |key| {
                        if ChunkKey::decode(key).is_ok_and(|key| key.pos == pos) {
                            *exists = true;
                            return Ok(StorageVisitorControl::Stop);
                        }
                        Ok(StorageVisitorControl::Continue)
                    },
                )?;
            }
        }

        Ok(exists)
    }

    /// List players.
    pub fn players(&self) -> Result<Vec<PlayerId>> {
        let mut players = Vec::new();
        if self.storage().get(b"~local_player")?.is_some() {
            players.push(PlayerId::Local);
        }
        self.storage().for_each_prefix_key(
            b"player_",
            StorageReadOptions::default(),
            &mut |key| {
                if let Some(player) = PlayerId::from_storage_key(key) {
                    players.push(player);
                }
                Ok(StorageVisitorControl::Continue)
            },
        )?;
        Ok(players)
    }

    /// Classify keys.
    pub fn classify_keys(&self, options: WorldScanOptions) -> Result<BTreeMap<String, usize>> {
        let mut counts = BTreeMap::new();
        let mut allocation_free_counts = HashMap::<BedrockDbKeyKind, usize>::new();
        let mut entries_seen = 0usize;
        self.storage()
            .for_each_key(to_storage_read_options(&options), &mut |key| {
                check_cancelled(&options)?;
                entries_seen = entries_seen.saturating_add(1);
                if entries_seen.is_multiple_of(8192) {
                    emit_progress(&options, entries_seen);
                }
                let kind = BedrockDbKeyKind::classify(key);
                if matches!(
                    kind,
                    BedrockDbKeyKind::Other | BedrockDbKeyKind::Village | BedrockDbKeyKind::Global
                ) {
                    let key = BedrockDbKey::decode(key);
                    *counts.entry(key.summary_kind()).or_default() += 1;
                } else {
                    *allocation_free_counts.entry(kind).or_default() += 1;
                }
                Ok(StorageVisitorControl::Continue)
            })?;
        for (kind, count) in allocation_free_counts {
            *counts.entry(kind.summary_kind()).or_default() += count;
        }
        emit_progress(&options, entries_seen);
        Ok(counts)
    }

    /// List chunk positions.
    pub fn chunk_positions(&self, options: WorldScanOptions) -> Result<Vec<ChunkPos>> {
        let mut positions = BTreeSet::new();
        let mut entries_seen = 0usize;
        self.storage()
            .for_each_key(to_storage_read_options(&options), &mut |key| {
                check_cancelled(&options)?;
                entries_seen = entries_seen.saturating_add(1);
                if let BedrockDbKey::Chunk(chunk_key) = BedrockDbKey::decode(key) {
                    positions.insert(chunk_key.pos);
                }
                if entries_seen.is_multiple_of(8192) {
                    emit_progress(&options, entries_seen);
                }
                Ok(StorageVisitorControl::Continue)
            })?;
        Ok(positions.into_iter().collect())
    }

    /// List render chunk positions.
    pub fn render_chunk_positions(&self, options: WorldScanOptions) -> Result<Vec<ChunkPos>> {
        let started = Instant::now();
        log::debug!(
            "listing render chunk positions (threading={:?}, queue_depth={}, progress_interval={})",
            options.threading,
            options.pipeline.queue_depth,
            options.pipeline.progress_interval
        );
        let mut positions = BTreeSet::new();
        let mut entries_seen = 0usize;
        let outcome =
            self.storage()
                .for_each_key(to_storage_read_options(&options), &mut |key| {
                    check_cancelled(&options)?;
                    entries_seen = entries_seen.saturating_add(1);
                    if let BedrockDbKey::Chunk(chunk_key) = BedrockDbKey::decode(key) {
                        if chunk_key.tag.is_render_chunk_record() {
                            positions.insert(chunk_key.pos);
                        }
                    }
                    if entries_seen.is_multiple_of(8192) {
                        emit_progress(&options, entries_seen);
                    }
                    Ok(StorageVisitorControl::Continue)
                })?;
        let positions = positions.into_iter().collect::<Vec<_>>();
        log::debug!(
            "render chunk position listing complete (entries_seen={}, positions={}, visited={}, tables_scanned={}, worker_threads={}, queue_wait_ms={}, cancel_checks={}, elapsed_ms={})",
            entries_seen,
            positions.len(),
            outcome.visited,
            outcome.tables_scanned,
            outcome.worker_threads,
            outcome.queue_wait_ms,
            outcome.cancel_checks,
            started.elapsed().as_millis()
        );
        Ok(positions)
    }

    #[allow(clippy::too_many_lines)]
    /// List render chunk positions in region.
    pub fn region_chunk_positions(
        &self,
        region: Region,
        options: WorldScanOptions,
    ) -> Result<Vec<ChunkPos>> {
        let started = Instant::now();
        validate_render_region(region)?;
        let x_count = i64::from(region.max_chunk_x) - i64::from(region.min_chunk_x) + 1;
        let z_count = i64::from(region.max_chunk_z) - i64::from(region.min_chunk_z) + 1;
        let capacity = usize::try_from(x_count.saturating_mul(z_count))
            .map_err(|_| BedrockWorldError::Validation("render region is too large".to_string()))?;
        let mut positions = Vec::with_capacity(capacity);
        for z in region.min_chunk_z..=region.max_chunk_z {
            for x in region.min_chunk_x..=region.max_chunk_x {
                positions.push(ChunkPos {
                    x,
                    z,
                    dimension: region.dimension,
                });
            }
        }
        if positions.is_empty() {
            return Ok(Vec::new());
        }

        let worker_count = options.threading.resolve_checked(positions.len())?;
        log::debug!(
            "indexing render chunk region (dimension={:?}, min=({}, {}), max=({}, {}), workers={})",
            region.dimension,
            region.min_chunk_x,
            region.min_chunk_z,
            region.max_chunk_x,
            region.max_chunk_z,
            worker_count
        );
        if worker_count == 1 {
            let render_positions = positions
                .into_iter()
                .filter_map(|pos| match self.check_render_chunk_records(pos, &options) {
                    Ok(true) => Some(Ok(pos)),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                })
                .collect::<Result<Vec<_>>>()?;
            log::debug!(
                "render chunk region index complete (dimension={:?}, candidates={}, positions={}, workers={}, queue_depth=0, elapsed_ms={})",
                region.dimension,
                capacity,
                render_positions.len(),
                worker_count,
                started.elapsed().as_millis()
            );
            return Ok(render_positions);
        }

        let scan_options = WorldScanOptions {
            threading: WorldThreadingOptions::Single,
            pipeline: options.pipeline,
            cancel: options.cancel.clone(),
            progress: options.progress.clone(),
        };
        let next_position = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let queue_depth = options
            .pipeline
            .resolve_queue_depth(worker_count, positions.len());
        let (sender, receiver) = mpsc::sync_channel::<Result<Option<ChunkPos>>>(queue_depth);
        let executor = world_executor(worker_count)?;
        executor.pool.scope(|scope| {
            for worker_index in 0..worker_count {
                let next_position = Arc::clone(&next_position);
                let sender = sender.clone();
                let positions = &positions;
                let scan_options = scan_options.clone();
                scope.spawn(move |_| {
                    log::trace!("render region index worker {worker_index} started");
                    loop {
                        if scan_options
                            .cancel
                            .as_ref()
                            .is_some_and(CancelFlag::is_cancelled)
                        {
                            return;
                        }
                        let index = next_position.fetch_add(1, Ordering::Relaxed);
                        let Some(pos) = positions.get(index).copied() else {
                            log::trace!("render region index worker {worker_index} finished");
                            return;
                        };
                        let result = self
                            .check_render_chunk_records(pos, &scan_options)
                            .map(|is_renderable| is_renderable.then_some(pos));
                        if sender.send(result).is_err() {
                            return;
                        }
                    }
                });
            }
            drop(sender);

            let mut render_positions = Vec::new();
            for result in receiver {
                if let Some(pos) = result? {
                    render_positions.push(pos);
                }
            }
            render_positions.sort();
            log::debug!(
                "render chunk region index complete (dimension={:?}, candidates={}, positions={}, workers={}, queue_depth={}, elapsed_ms={})",
                region.dimension,
                positions.len(),
                render_positions.len(),
                worker_count,
                queue_depth,
                started.elapsed().as_millis()
            );
            Ok(render_positions)
        })
    }

    /// Discover chunk bounds.
    pub fn discover_chunk_bounds(
        &self,
        dimension: crate::Dimension,
        options: WorldScanOptions,
    ) -> Result<Option<ChunkBounds>> {
        let mut bounds: Option<ChunkBounds> = None;
        let mut seen_positions = BTreeSet::new();
        let mut entries_seen = 0usize;
        self.storage()
            .for_each_key(to_storage_read_options(&options), &mut |key| {
                check_cancelled(&options)?;
                entries_seen = entries_seen.saturating_add(1);
                if let BedrockDbKey::Chunk(chunk_key) = BedrockDbKey::decode(key) {
                    if chunk_key.pos.dimension == dimension && seen_positions.insert(chunk_key.pos)
                    {
                        match &mut bounds {
                            Some(bounds) => bounds.include(chunk_key.pos),
                            None => bounds = Some(ChunkBounds::from_first(chunk_key.pos)),
                        }
                    }
                }
                if entries_seen.is_multiple_of(8192) {
                    emit_progress(&options, entries_seen);
                }
                Ok(StorageVisitorControl::Continue)
            })?;
        Ok(bounds)
    }

    /// Nearest loaded chunk to spawn.
    pub fn nearest_loaded_chunk_to_spawn(
        &self,
        dimension: crate::Dimension,
        spawn_block_x: i32,
        spawn_block_z: i32,
        options: WorldScanOptions,
    ) -> Result<Option<ChunkPos>> {
        let spawn_chunk = BlockPos {
            x: spawn_block_x,
            y: 0,
            z: spawn_block_z,
        }
        .to_chunk_pos(dimension);
        let mut best = None::<(i64, ChunkPos)>;
        let mut seen_positions = BTreeSet::new();
        let mut entries_seen = 0usize;
        self.storage()
            .for_each_key(to_storage_read_options(&options), &mut |key| {
                check_cancelled(&options)?;
                entries_seen = entries_seen.saturating_add(1);
                if let BedrockDbKey::Chunk(chunk_key) = BedrockDbKey::decode(key) {
                    if chunk_key.pos.dimension == dimension && seen_positions.insert(chunk_key.pos)
                    {
                        let dx = i64::from(chunk_key.pos.x) - i64::from(spawn_chunk.x);
                        let dz = i64::from(chunk_key.pos.z) - i64::from(spawn_chunk.z);
                        let distance = dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz));
                        if best.is_none_or(|(best_distance, _)| distance < best_distance) {
                            best = Some((distance, chunk_key.pos));
                        }
                    }
                }
                if entries_seen.is_multiple_of(8192) {
                    emit_progress(&options, entries_seen);
                }
                Ok(StorageVisitorControl::Continue)
            })?;
        Ok(best.map(|(_, pos)| pos))
    }

    /// Get player.
    pub fn player(&self, id: &PlayerId) -> Result<Option<PlayerData>> {
        let Some(key) = id.storage_key() else {
            if *id == PlayerId::LegacyLevelDat {
                let document = self.read_level_dat()?;
                return crate::player::level_dat::read(&document);
            }
            return Ok(None);
        };
        self.storage()
            .get(key.as_ref())?
            .map(|bytes| PlayerData::from_raw(id.clone(), bytes, None))
            .transpose()
    }

    /// Saves edits to an existing LevelDB-backed player using its original source snapshot.
    ///
    /// The current structured NBT is serialized and the original `~local_player` or `player_*`
    /// value must still match when the single LevelDB batch commits. This does not write
    /// `level.dat.Player`, preserve a stale raw value as the edited value, or change formats.
    /// Unknown NBT fields in the player's structured root remain serialized. External game
    /// processes and direct raw storage writes remain outside the in-process commit lock.
    ///
    /// # Errors
    ///
    /// Returns validation errors for non-LevelDB players, serialization errors for invalid NBT,
    /// storage failures, or a concurrent-write error if the source record changed.
    pub fn save_player(&self, player: &PlayerData) -> Result<()> {
        self.ensure_writable()?;
        let mut transaction = self.transaction();
        transaction.update_player(player)?;
        transaction.commit()
    }

    /// Deletes an exact LevelDB-backed player record.
    ///
    /// Legacy level.dat pseudo players are intentionally rejected because they are not
    /// independent LevelDB records.
    pub fn delete_player(&self, id: &PlayerId) -> Result<()> {
        self.ensure_writable()?;
        let Some(key) = id.storage_key() else {
            return Err(BedrockWorldError::Validation(
                "player id has no deletable LevelDB key".to_string(),
            ));
        };
        let mut transaction = self.transaction();
        transaction.delete_raw_key(Bytes::copy_from_slice(key.as_ref()));
        transaction.commit()
    }

    /// Get chunk.
    pub fn chunk(&self, pos: ChunkPos) -> Result<LevelChunk> {
        let mut records = Vec::new();
        let prefix = record_prefix(pos);
        // A chunk prefix scan returns a handful of records; the table-parallel
        // pipeline only adds scan-pool scope scheduling (and concurrent scopes
        // from many reader threads can starve the shared scan pool), so read
        // per-chunk records sequentially.
        let options = StorageReadOptions {
            scan_mode: crate::storage::StorageScanMode::Sequential,
            ..StorageReadOptions::default()
        };
        self.storage().for_each_prefix(
            &prefix,
            options,
            &mut |raw_key, value| {
                let key = ChunkKey::decode(raw_key).map_err(|error| {
                    BedrockWorldError::CorruptWorld(format!(
                        "invalid chunk record key under prefix for {pos:?}: {error}"
                    ))
                })?;
                if key.pos == pos {
                    records.push(ChunkRecord {
                        key,
                        value: value.clone(),
                    });
                }
                Ok(StorageVisitorControl::Continue)
            },
        )?;
        let version = records
            .iter()
            .find(|record| record.key.tag == ChunkRecordTag::Version)
            .and_then(|record| record.value.first().copied());
        Ok(LevelChunk {
            pos,
            version,
            records,
        })
    }

    /// Scans the world storage using the selected retention options.
    pub fn scan(&self, options: ScanOptions) -> Result<WorldScan> {
        let level_dat = self.read_level_dat()?;
        parse_world(level_dat, self.storage(), options)
    }

    /// Reads one chunk and its biome model with a single batched key lookup.
    ///
    /// [`Self::chunk`] scans every record under the chunk prefix, which walks
    /// each table file for that prefix. Bulk readers already know the record
    /// layout, so this fetches the fixed tag set plus the 1.18+ subchunk range
    /// in one call instead.
    pub fn chunk_snapshot(
        &self,
        pos: ChunkPos,
    ) -> Result<(LevelChunk, Option<crate::scan::BiomeData>)> {
        const TAGS: [ChunkRecordTag; 13] = [
            ChunkRecordTag::Version,
            ChunkRecordTag::VersionOld,
            ChunkRecordTag::Data3D,
            ChunkRecordTag::Data2D,
            ChunkRecordTag::Data2DLegacy,
            ChunkRecordTag::LegacyTerrain,
            ChunkRecordTag::FinalizedState,
            ChunkRecordTag::BlockEntity,
            ChunkRecordTag::Entity,
            ChunkRecordTag::PendingTicks,
            ChunkRecordTag::BlockExtraData,
            ChunkRecordTag::BiomeState,
            ChunkRecordTag::HardcodedSpawners,
        ];
        const SUBCHUNK_MIN_Y: i8 = -4;
        const SUBCHUNK_COUNT: usize = 24;
        let mut keys = Vec::with_capacity(TAGS.len() + SUBCHUNK_COUNT);
        for tag in TAGS {
            keys.push(ChunkKey::new(pos, tag).encode());
        }
        for offset in 0..SUBCHUNK_COUNT {
            keys.push(
                ChunkKey::subchunk(pos, SUBCHUNK_MIN_Y + i8::try_from(offset).unwrap_or(0)).encode(),
            );
        }
        let values = self.storage().get_many(&keys)?;
        let mut records = Vec::new();
        let mut biome: Option<crate::scan::BiomeData> = None;
        let mut biome_tag: Option<ChunkRecordTag> = None;
        for (index, value) in values.into_iter().enumerate() {
            let Some(value) = value else {
                continue;
            };
            let key = if index < TAGS.len() {
                ChunkKey::new(pos, TAGS[index])
            } else {
                ChunkKey::subchunk(
                    pos,
                    SUBCHUNK_MIN_Y + i8::try_from(index - TAGS.len()).unwrap_or(0),
                )
            };
            match key.tag {
                ChunkRecordTag::Data3D
                | ChunkRecordTag::Data2D
                | ChunkRecordTag::Data2DLegacy => {
                    if let Some(existing) = biome_tag {
                        return Err(BedrockWorldError::CorruptWorld(format!(
                            "chunk ({}, {}, {:?}) contains mixed biome records {existing:?} and {:?}",
                            pos.x, pos.z, pos.dimension, key.tag
                        )));
                    }
                    let parsed = match key.tag {
                        ChunkRecordTag::Data3D => crate::scan::parse_data3d_with_min_y(
                            &value,
                            pos.y_range(ChunkVersion::New).0,
                        ),
                        ChunkRecordTag::Data2D => crate::scan::parse_legacy_data2d(&value),
                        _ => crate::scan::parse_data2d_legacy(&value),
                    }
                    .map_err(|error| {
                        BedrockWorldError::CorruptWorld(format!("biome data: {error}"))
                    })?;
                    biome = Some(parsed);
                    biome_tag = Some(key.tag);
                }
                _ => {}
            }
            records.push(ChunkRecord { key, value });
        }
        let version = records
            .iter()
            .find(|record| record.key.tag == ChunkRecordTag::Version)
            .and_then(|record| record.value.first().copied());
        Ok((
            LevelChunk {
                pos,
                version,
                records,
            },
            biome,
        ))
    }

    /// Reads one chunk with an explicit record selection.
    ///
    /// A converter that has already been told to skip entities, block entities
    /// or pending ticks should not pay for those keys: they are a third of the
    /// fixed tag set, and each is a point lookup the storage layer has to order
    /// and probe. Categories left out simply do not appear in the returned
    /// records.
    pub fn chunk_snapshot_selected(
        &self,
        pos: ChunkPos,
        records: crate::query::ChunkSnapshotSelection,
    ) -> Result<(LevelChunk, Option<crate::scan::BiomeData>)> {
        let mut keys: Vec<bytes::Bytes> = Vec::with_capacity(13 + 24);
        for tag in records.tags() {
            keys.push(ChunkKey::new(pos, tag).encode());
        }
        for offset in 0..24_i8 {
            keys.push(ChunkKey::subchunk(pos, -4 + offset).encode());
        }
        let values = self.storage().get_many(&keys)?;
        let tags = records.tags();
        let mut out = Vec::new();
        let mut biome: Option<crate::scan::BiomeData> = None;
        let mut biome_tag: Option<ChunkRecordTag> = None;
        for (slot, value) in values.into_iter().enumerate() {
            let Some(value) = value else {
                continue;
            };
            let key = if slot < tags.len() {
                ChunkKey::new(pos, tags[slot])
            } else {
                ChunkKey::subchunk(pos, -4 + i8::try_from(slot - tags.len()).unwrap_or(0))
            };
            match key.tag {
                ChunkRecordTag::Data3D
                | ChunkRecordTag::Data2D
                | ChunkRecordTag::Data2DLegacy => {
                    if let Some(existing) = biome_tag {
                        return Err(BedrockWorldError::CorruptWorld(format!(
                            "chunk ({}, {}, {:?}) contains mixed biome records {existing:?} and {:?}",
                            pos.x, pos.z, pos.dimension, key.tag
                        )));
                    }
                    let parsed = match key.tag {
                        ChunkRecordTag::Data3D => crate::scan::parse_data3d_with_min_y(
                            &value,
                            pos.y_range(ChunkVersion::New).0,
                        ),
                        ChunkRecordTag::Data2D => crate::scan::parse_legacy_data2d(&value),
                        _ => crate::scan::parse_data2d_legacy(&value),
                    }
                    .map_err(|error| {
                        BedrockWorldError::CorruptWorld(format!("biome data: {error}"))
                    })?;
                    biome = Some(parsed);
                    biome_tag = Some(key.tag);
                }
                _ => {}
            }
            out.push(ChunkRecord { key, value });
        }
        let version = out
            .iter()
            .find(|record| record.key.tag == ChunkRecordTag::Version)
            .and_then(|record| record.value.first().copied());
        Ok((
            LevelChunk {
                pos,
                version,
                records: out,
            },
            biome,
        ))
    }

    /// Reads several chunks' records with one batched key lookup.
    ///
    /// [`Self::chunk_snapshot`] issues one `get_many` per chunk, which repeats
    /// the batch setup (key vector, result vector, SST ordering) for every
    /// chunk. Grouping a window of chunks into a single call lets the storage
    /// layer sort and probe once: measured 2.20 s -> 0.59 s for 4,000 chunks'
    /// worth of keys on a real save, a 3.7x read speedup.
    ///
    /// Results keep the input order. The batch size is the caller's choice:
    /// larger windows amortise more setup but hold more decoded records, so
    /// callers should keep it in the tens rather than the thousands.
    pub fn chunk_snapshots(
        &self,
        positions: &[ChunkPos],
    ) -> Result<Vec<(LevelChunk, Option<crate::scan::BiomeData>)>> {
        if positions.is_empty() {
            return Ok(Vec::new());
        }
        const TAGS: [ChunkRecordTag; 13] = [
            ChunkRecordTag::Version,
            ChunkRecordTag::VersionOld,
            ChunkRecordTag::Data3D,
            ChunkRecordTag::Data2D,
            ChunkRecordTag::Data2DLegacy,
            ChunkRecordTag::LegacyTerrain,
            ChunkRecordTag::FinalizedState,
            ChunkRecordTag::BlockEntity,
            ChunkRecordTag::Entity,
            ChunkRecordTag::PendingTicks,
            ChunkRecordTag::BlockExtraData,
            ChunkRecordTag::BiomeState,
            ChunkRecordTag::HardcodedSpawners,
        ];
        const SUBCHUNK_MIN_Y: i8 = -4;
        const SUBCHUNK_COUNT: usize = 24;
        const KEYS_PER_CHUNK: usize = TAGS.len() + SUBCHUNK_COUNT;

        let mut keys = Vec::with_capacity(positions.len() * KEYS_PER_CHUNK);
        for pos in positions {
            for tag in TAGS {
                keys.push(ChunkKey::new(*pos, tag).encode());
            }
            for offset in 0..SUBCHUNK_COUNT {
                keys.push(
                    ChunkKey::subchunk(*pos, SUBCHUNK_MIN_Y + i8::try_from(offset).unwrap_or(0))
                        .encode(),
                );
            }
        }
        let values = self.storage().get_many(&keys)?;
        let mut snapshots = Vec::with_capacity(positions.len());
        for (chunk_index, pos) in positions.iter().enumerate() {
            let base = chunk_index * KEYS_PER_CHUNK;
            let mut records = Vec::new();
            let mut biome: Option<crate::scan::BiomeData> = None;
            let mut biome_tag: Option<ChunkRecordTag> = None;
            for slot in 0..KEYS_PER_CHUNK {
                let Some(value) = values[base + slot].as_ref() else {
                    continue;
                };
                let key = if slot < TAGS.len() {
                    ChunkKey::new(*pos, TAGS[slot])
                } else {
                    ChunkKey::subchunk(
                        *pos,
                        SUBCHUNK_MIN_Y + i8::try_from(slot - TAGS.len()).unwrap_or(0),
                    )
                };
                match key.tag {
                    ChunkRecordTag::Data3D
                    | ChunkRecordTag::Data2D
                    | ChunkRecordTag::Data2DLegacy => {
                        if let Some(existing) = biome_tag {
                            return Err(BedrockWorldError::CorruptWorld(format!(
                                "chunk ({}, {}, {:?}) contains mixed biome records {existing:?} and {:?}",
                                pos.x, pos.z, pos.dimension, key.tag
                            )));
                        }
                        let parsed = match key.tag {
                            ChunkRecordTag::Data3D => crate::scan::parse_data3d_with_min_y(
                                value,
                                pos.y_range(ChunkVersion::New).0,
                            ),
                            ChunkRecordTag::Data2D => crate::scan::parse_legacy_data2d(value),
                            _ => crate::scan::parse_data2d_legacy(value),
                        }
                        .map_err(|error| {
                            BedrockWorldError::CorruptWorld(format!("biome data: {error}"))
                        })?;
                        biome = Some(parsed);
                        biome_tag = Some(key.tag);
                    }
                    _ => {}
                }
                records.push(ChunkRecord {
                    key,
                    value: value.clone(),
                });
            }
            let version = records
                .iter()
                .find(|record| record.key.tag == ChunkRecordTag::Version)
                .and_then(|record| record.value.first().copied());
            snapshots.push((
                LevelChunk {
                    pos: *pos,
                    version,
                    records,
                },
                biome,
            ));
        }
        Ok(snapshots)
    }

    /// Scans the known records for one chunk using the selected retention options.
    pub fn scan_chunk(&self, pos: ChunkPos, options: ScanOptions) -> Result<crate::scan::Chunk> {
        let chunk = self.chunk(pos)?;
        Ok(crate::scan::Chunk::new(pos, &chunk.records, options))
    }

    /// Reads one persisted SubChunk using the requested decode mode.
    pub fn subchunk(
        &self,
        pos: ChunkPos,
        y: i8,
        mode: SubChunkDecodeMode,
    ) -> Result<Option<crate::SubChunk>> {
        let key = ChunkKey::subchunk(pos, y);
        self.storage()
            .get(&key.encode())?
            .map(|value| SubChunk::read(y, value, mode))
            .transpose()
    }

    /// Get biome storage.
    pub fn biome_storage(&self, pos: ChunkPos, y: i32) -> Result<Option<BiomeStorage>> {
        let Some(biome_data) = self.biome_data(pos)? else {
            return Ok(None);
        };
        for storage in biome_data.storages {
            if biome_storage_contains_y(&storage, y) {
                return Ok(Some(storage));
            }
        }
        Ok(None)
    }

    /// Get biome storages.
    pub fn biome_storages(&self, pos: ChunkPos) -> Result<Option<Vec<BiomeStorage>>> {
        Ok(self.biome_data(pos)?.map(|biome_data| biome_data.storages))
    }

    fn check_render_chunk_records(
        &self,
        pos: ChunkPos,
        options: &WorldScanOptions,
    ) -> Result<bool> {
        let prefix = record_prefix(pos);
        let mut found = false;
        self.storage().for_each_prefix_key(
            &prefix,
            to_storage_read_options(options),
            &mut |key| {
                check_cancelled(options)?;
                if let BedrockDbKey::Chunk(chunk_key) = BedrockDbKey::decode(key) {
                    if chunk_key.pos == pos && chunk_key.tag.is_render_chunk_record() {
                        found = true;
                        return Ok(StorageVisitorControl::Stop);
                    }
                }
                Ok(StorageVisitorControl::Continue)
            },
        )?;
        Ok(found)
    }

    /// Get height at.
    pub fn height(&self, pos: ChunkPos, local_x: u8, local_z: u8) -> Result<Option<i16>> {
        validate_local_column(local_x, local_z)?;
        Ok(self
            .height_map(pos)?
            .and_then(|heights| heights[usize::from(local_z)][usize::from(local_x)]))
    }

    /// Get height map.
    pub fn height_map(&self, pos: ChunkPos) -> Result<Option<[[Option<i16>; 16]; 16]>> {
        if let Some(biome_data) = self
            .biome_data(pos)
            .map_err(|error| BedrockWorldError::CorruptWorld(format!("height data: {error}")))?
        {
            return Ok(Some(render_height_map_from_biome_data(pos, &biome_data)));
        }
        let key = ChunkKey::new(pos, ChunkRecordTag::LegacyTerrain).encode();
        if let Some(value) = self.storage().get(&key)? {
            let terrain = LegacyTerrain::parse(value)?;
            return Ok(Some(render_height_map_from_legacy_terrain(&terrain)));
        }
        Ok(None)
    }

    /// Get legacy biome colors.
    pub fn legacy_biome_colors(&self, pos: ChunkPos) -> Result<Option<[[Option<u32>; 16]; 16]>> {
        let key = ChunkKey::new(pos, ChunkRecordTag::LegacyTerrain).encode();
        let Some(value) = self.storage().get(&key)? else {
            return Ok(None);
        };
        let terrain = LegacyTerrain::parse(value)?;
        Ok(Some(biome_colors_from_legacy_terrain(&terrain)))
    }

    /// Get legacy biome samples.
    pub fn legacy_biome_samples(
        &self,
        pos: ChunkPos,
    ) -> Result<Option<[[Option<LegacyBiomeSample>; 16]; 16]>> {
        let key = ChunkKey::new(pos, ChunkRecordTag::LegacyTerrain).encode();
        let Some(value) = self.storage().get(&key)? else {
            return Ok(None);
        };
        let terrain = LegacyTerrain::parse(value)?;
        Ok(Some(biome_samples_from_legacy_terrain(&terrain)))
    }

    /// Get legacy biome color.
    pub fn legacy_biome_color(
        &self,
        pos: ChunkPos,
        local_x: u8,
        local_z: u8,
    ) -> Result<Option<u32>> {
        validate_local_column(local_x, local_z)?;
        Ok(self
            .legacy_biome_colors(pos)?
            .and_then(|colors| colors[usize::from(local_z)][usize::from(local_x)]))
    }

    /// Get legacy biome sample.
    pub fn legacy_biome_sample(
        &self,
        pos: ChunkPos,
        local_x: u8,
        local_z: u8,
    ) -> Result<Option<LegacyBiomeSample>> {
        validate_local_column(local_x, local_z)?;
        Ok(self
            .legacy_biome_samples(pos)?
            .and_then(|samples| samples[usize::from(local_z)][usize::from(local_x)]))
    }

    /// Get biome id.
    pub fn biome_id(&self, pos: ChunkPos, local_x: u8, local_z: u8, y: i32) -> Result<Option<u32>> {
        validate_local_column(local_x, local_z)?;
        let Some(storage) = self.biome_storage(pos, y)? else {
            return Ok(None);
        };
        Ok(biome_id_from_storage(&storage, local_x, local_z, y))
    }

    /// Get surface column.
    pub fn surface_column(
        &self,
        pos: ChunkPos,
        local_x: u8,
        local_z: u8,
        options: SurfaceColumnOptions,
    ) -> Result<Option<SurfaceColumn>> {
        validate_local_column(local_x, local_z)?;
        let chunk = self.load_render_chunk(
            pos,
            ChunkLoadOptions::for_data_request(
                ChunkDataRequest::new()
                    .surface_columns(ExactSurfaceSubchunkPolicy::Full)
                    .biome(BiomeDataRequirement::SurfaceColumns),
            ),
        )?;
        let Some(sample) = chunk.column_sample_at(local_x, local_z) else {
            return Ok(None);
        };
        let biome_id = sample.biome.map(|biome| match biome {
            TerrainColumnBiome::Id(id) => id,
            TerrainColumnBiome::Legacy(sample) => u32::from(sample.biome_id),
        });
        let (water_depth, under_water_block_name) = if options.transparent_water {
            sample.water.as_ref().map_or((0, None), |water| {
                (
                    water.depth,
                    water
                        .underwater_block_state
                        .as_ref()
                        .map(|state| state.name.clone()),
                )
            })
        } else {
            (0, None)
        };
        Ok(Some(SurfaceColumn {
            y: i32::from(sample.surface_y),
            block_name: sample.surface_block_state.name.clone(),
            biome_id,
            water_depth,
            under_water_block_name,
            is_fallback: sample.source == TerrainSampleSource::LegacyFallback,
        }))
    }

    /// Load render chunk.
    pub fn load_render_chunk(&self, pos: ChunkPos, options: ChunkLoadOptions) -> Result<ChunkData> {
        let (mut chunks, _) = self.load_render_chunks_with_stats([pos], options)?;
        chunks.pop().ok_or_else(|| {
            BedrockWorldError::CorruptWorld("exact render load returned no chunk".to_string())
        })
    }

    /// Loads only canonical terrain column samples for one chunk.
    ///
    /// The request remains configurable for subchunk, biome, block-entity, storage,
    /// cancellation, and threading policy, but this entry point always retains packed
    /// palette indices rather than materializing full 3D index arrays.
    pub fn load_surface_columns(
        &self,
        pos: ChunkPos,
        mut options: ChunkLoadOptions,
    ) -> Result<Option<TerrainColumnSamples>> {
        let mut request = options.data_request.clone();
        if !request
            .subchunks
            .iter()
            .any(|requirement| matches!(requirement, SubchunkDataRequirement::SurfaceColumns(_)))
        {
            return Err(BedrockWorldError::Validation(
                "surface-column loads require a SurfaceColumns data requirement".to_string(),
            ));
        }
        request.subchunks.retain(|requirement| {
            !matches!(
                requirement,
                SubchunkDataRequirement::Layer(_)
                    | SubchunkDataRequirement::CaveSlice(_)
                    | SubchunkDataRequirement::Full3dIndices
            )
        });
        options.data_request = request;
        Ok(self.load_render_chunk(pos, options)?.column_samples)
    }

    /// Load render chunks.
    pub fn load_render_chunks(
        &self,
        positions: impl IntoIterator<Item = ChunkPos>,
        options: ChunkLoadOptions,
    ) -> Result<Vec<ChunkData>> {
        Ok(self.load_render_chunks_with_stats(positions, options)?.0)
    }

    /// Load render chunks with stats.
    pub fn load_render_chunks_with_stats(
        &self,
        positions: impl IntoIterator<Item = ChunkPos>,
        options: ChunkLoadOptions,
    ) -> Result<(Vec<ChunkData>, ChunkLoadStats)> {
        self.load_render_chunks_reusing_subchunks(positions, options, BTreeMap::new())
    }

    /// Load a render batch using earlier exact reads from this same snapshot.
    ///
    /// The caller must discard prior reads after a source revision change
    /// and use the same SubChunk decode mode for both reads. This entry point
    /// reuses prior reads for full 3D requests.
    pub fn load_render_chunks_reusing_subchunks(
        &self,
        positions: impl IntoIterator<Item = ChunkPos>,
        options: ChunkLoadOptions,
        predecoded: BTreeMap<ChunkPos, crate::surface::ReadSubchunks>,
    ) -> Result<(Vec<ChunkData>, ChunkLoadStats)> {
        self.load_render_chunk_sections(positions, options, predecoded, &BTreeMap::new())
    }

    /// Restricts full 3D reads to selected section indices per column, before
    /// constructing storage keys. Unlisted columns use the normal full range.
    /// Omitted sections are unknown, not evidence of an empty section.
    /// Prior reads must match the source revision and decode mode.
    pub fn load_render_chunk_sections(
        &self,
        positions: impl IntoIterator<Item = ChunkPos>,
        options: ChunkLoadOptions,
        mut predecoded: BTreeMap<ChunkPos, crate::surface::ReadSubchunks>,
        sections: &BTreeMap<ChunkPos, Vec<i8>>,
    ) -> Result<(Vec<ChunkData>, ChunkLoadStats)> {
        let started = Instant::now();
        let positions = positions.into_iter().collect::<Vec<_>>();
        if positions.is_empty() {
            log::debug!("loading render chunks skipped (chunks=0)");
            return Ok((Vec::new(), ChunkLoadStats::default()));
        }
        let mut positions = positions;
        sort_render_chunk_positions(&mut positions, options.priority);
        let worker_count = options.threading.resolve_checked(positions.len())?;
        log::debug!(
            "loading render chunks (chunks={}, workers={}, data_request={:?}, queue_depth={}, priority={:?})",
            positions.len(),
            worker_count,
            options.data_request,
            options
                .pipeline
                .resolve_queue_depth(worker_count, positions.len()),
            options.priority
        );
        let full = options.data_request.subchunks.as_slice()
            == [crate::surface::SubchunkDataRequirement::Full3dIndices];
        if !full {
            predecoded.clear();
        } else {
            for (pos, read) in &mut predecoded {
                if let Some(indices) = sections.get(pos) {
                    read.present.retain(|y, _| indices.contains(y));
                }
            }
        }
        let storage = self.storage();
        let can_window = positions.len() >= 16
            && options.progress.is_none()
            && options.storage_cache_policy == crate::storage::StorageCachePolicy::Use
            && uses_hint_surface_subchunks(&options)
            && predecoded.is_empty()
            && storage.repeatable_exact_reads();
        let mut reads = ExactRenderReads {
            storage,
            window: can_window.then(|| storage.exact_read_window(SURFACE_READ_WINDOW_BYTES)).flatten(),
        };
        if reads.window.is_some() && positions.len() > SURFACE_READ_WINDOW_CHUNKS {
            self.load_surface_storage_windows(positions, &options, worker_count, started, &mut reads)
        } else {
            self.load_render_chunks_exact_batch_sorted(
                positions, options, worker_count, started, predecoded, full.then_some(sections), &mut reads,
            )
        }
    }

    fn load_surface_storage_windows(
        &self,
        positions: Vec<ChunkPos>,
        options: &ChunkLoadOptions,
        worker_count: usize,
        started: Instant,
        reads: &mut ExactRenderReads<'_>,
    ) -> Result<(Vec<ChunkData>, ChunkLoadStats)> {
        // Inside each group use storage-key locality rather than display priority.
        // The public result is restored to the original sorted request order.
        let mut order = positions.into_iter().enumerate().collect::<Vec<_>>();
        order.sort_unstable_by(|&(_, a), &(_, b)| {
            let key = |pos: ChunkPos| ChunkKey::new(pos, ChunkRecordTag::Data3D).encode_inline();
            key(a).as_bytes().cmp(key(b).as_bytes())
        });
        let mut loaded = Vec::with_capacity(order.len());
        let mut timings = ChunkLoadStats::default();
        let mut offset = 0;
        while offset < order.len() {
            check_render_load_cancelled(options)?;
            let end = if reads.window.is_some() {
                (offset + SURFACE_READ_WINDOW_CHUNKS).min(order.len())
            } else {
                order.len()
            };
            let group = &order[offset..end];
            let (values, stats) = self.load_render_chunks_exact_batch_sorted(
                group.iter().map(|&(_, pos)| pos).collect(),
                options.clone(),
                worker_count.min(group.len()),
                started,
                BTreeMap::new(),
                None,
                reads,
            )?;
            if reads.window.as_ref().is_some_and(|window| window.reused_blocks() == 0) {
                // A legacy/custom table or scattered request that reused nothing
                // should not keep paying for artificial grouping.
                reads.window = None;
            }
            if let Some(window) = &mut reads.window {
                window.reset();
            }
            offset = end;
            loaded.extend(group.iter().map(|&(i, _)| i).zip(values));
            timings.keys_requested += stats.keys_requested;
            timings.keys_found += stats.keys_found;
            timings.exact_get_batches += stats.exact_get_batches;
            timings.db_read_ms += stats.db_read_ms;
            timings.decode_ms += stats.decode_ms;
            timings.biome_parse_us += stats.biome_parse_us;
            timings.subchunk_parse_us += stats.subchunk_parse_us;
            timings.surface_scan_us += stats.surface_scan_us;
            timings.block_entity_parse_us += stats.block_entity_parse_us;
            timings.full_reload_ms += stats.full_reload_ms;
        }
        loaded.sort_unstable_by_key(|&(index, _)| index);
        let chunks = loaded.into_iter().map(|(_, chunk)| chunk).collect::<Vec<_>>();
        let mut stats = render_load_stats(&chunks, worker_count, 0, started.elapsed().as_millis());
        stats.detected_format = self.format;
        stats.keys_requested = timings.keys_requested;
        stats.keys_found = timings.keys_found;
        stats.exact_get_batches = timings.exact_get_batches;
        stats.db_read_ms = timings.db_read_ms;
        stats.decode_ms = timings.decode_ms;
        stats.biome_parse_us = timings.biome_parse_us;
        stats.subchunk_parse_us = timings.subchunk_parse_us;
        stats.surface_scan_us = timings.surface_scan_us;
        stats.block_entity_parse_us = timings.block_entity_parse_us;
        stats.biome_parse_ms = stats.biome_parse_us / 1_000;
        stats.subchunk_parse_ms = stats.subchunk_parse_us / 1_000;
        stats.surface_scan_ms = stats.surface_scan_us / 1_000;
        stats.block_entity_parse_ms = stats.block_entity_parse_us / 1_000;
        stats.full_reload_ms = timings.full_reload_ms;
        log_render_load_complete(&stats);
        Ok((chunks, stats))
    }

    #[allow(clippy::too_many_lines)]
    fn load_render_chunks_exact_batch_sorted(
        &self,
        positions: Vec<ChunkPos>,
        options: ChunkLoadOptions,
        worker_count: usize,
        started: Instant,
        mut predecoded: BTreeMap<ChunkPos, crate::surface::ReadSubchunks>,
        sections: Option<&BTreeMap<ChunkPos, Vec<i8>>>,
        reads: &mut ExactRenderReads<'_>,
    ) -> Result<(Vec<ChunkData>, ChunkLoadStats)> {
        check_render_load_cancelled(&options)?;
        let mut raw_chunks = positions
            .iter()
            .copied()
            .map(|pos| RawChunkData {
                pos,
                biome_record: None,
                subchunks: BTreeMap::new(),
                predecoded: predecoded.remove(&pos).unwrap_or_default(),
                block_entities: None,
                legacy_terrain: None,
            })
            .collect::<Vec<_>>();

        let mut keys = Vec::new();
        let mut requests = Vec::new();
        for (chunk_index, pos) in positions.iter().copied().enumerate() {
            if legacy_terrain_required(&options) {
                push_render_record_request(
                    &mut keys,
                    &mut requests,
                    chunk_index,
                    pos,
                    RenderRecordKind::LegacyTerrain,
                );
            }
            if biome_record_required(&options) {
                push_render_record_request(
                    &mut keys,
                    &mut requests,
                    chunk_index,
                    pos,
                    RenderRecordKind::Data3D,
                );
                push_render_record_request(
                    &mut keys,
                    &mut requests,
                    chunk_index,
                    pos,
                    RenderRecordKind::Data2D,
                );
                push_render_record_request(
                    &mut keys,
                    &mut requests,
                    chunk_index,
                    pos,
                    RenderRecordKind::Data2DLegacy,
                );
            }
            if !uses_hint_surface_subchunks(&options) {
                let selected = sections.and_then(|map| map.get(&pos));
                for y in planned_render_subchunk_ys(pos, &options, None)? {
                    if selected.is_some_and(|indices| !indices.contains(&y)) {
                        continue;
                    }
                    if raw_chunks[chunk_index].predecoded.requested.contains(&y) {
                        continue;
                    }
                    push_render_record_request(
                        &mut keys,
                        &mut requests,
                        chunk_index,
                        pos,
                        RenderRecordKind::Subchunk(y),
                    );
                }
            }
            if loads_block_entities(&options) {
                push_render_record_request(
                    &mut keys,
                    &mut requests,
                    chunk_index,
                    pos,
                    RenderRecordKind::BlockEntity,
                );
            }
        }

        let mut keys_requested = keys.len();
        let mut exact_get_batches = 0usize;
        let mut db_read_ms = 0u128;
        let storage_read_options = to_render_storage_read_options(&options);
        let db_started = Instant::now();
        let values = reads.get(&keys, storage_read_options.clone())?;
        db_read_ms = db_read_ms.saturating_add(db_started.elapsed().as_millis());
        exact_get_batches = exact_get_batches.saturating_add(usize::from(!keys.is_empty()));
        let mut keys_found = apply_render_record_values(&mut raw_chunks, &requests, values)?;

        if legacy_terrain_fallback_required(&options) {
            let mut fallback_keys = Vec::new();
            let mut fallback_requests = Vec::new();
            for (chunk_index, raw) in raw_chunks.iter().enumerate() {
                if raw.subchunks.is_empty()
                    && raw.predecoded.present.is_empty()
                    && raw.legacy_terrain.is_none()
                {
                    push_render_record_request(
                        &mut fallback_keys,
                        &mut fallback_requests,
                        chunk_index,
                        raw.pos,
                        RenderRecordKind::LegacyTerrain,
                    );
                }
            }
            if !fallback_keys.is_empty() {
                let db_started = Instant::now();
                let values = reads.get(&fallback_keys, storage_read_options.clone())?;
                db_read_ms = db_read_ms.saturating_add(db_started.elapsed().as_millis());
                exact_get_batches = exact_get_batches.saturating_add(1);
                keys_requested = keys_requested.saturating_add(fallback_keys.len());
                keys_found = keys_found.saturating_add(apply_render_record_values(
                    &mut raw_chunks,
                    &fallback_requests,
                    values,
                )?);
            }
        }

        let mut requested_surface_bands = None;
        if uses_hint_surface_subchunks(&options) {
            if self.storage().repeatable_exact_reads() {
                requested_surface_bands =
                    Some(vec![RequestedSurfaceBands::default(); raw_chunks.len()]);
            }
            let mut needed_keys = Vec::new();
            let mut needed_requests = Vec::new();
            for (chunk_index, raw) in raw_chunks.iter().enumerate() {
                let height_map = match height_map_for_surface_plan(raw.pos, raw.biome_record.as_ref())? {
                    Some(heights) => Some(heights),
                    None => legacy_height_map_from_raw(raw.legacy_terrain.as_ref())?,
                };
                for y in planned_render_subchunk_ys(raw.pos, &options, height_map.as_ref())? {
                    if let Some(bands) = &mut requested_surface_bands {
                        bands[chunk_index].record(y);
                    }
                    if raw.subchunks.contains_key(&y) {
                        continue;
                    }
                    push_render_record_request(
                        &mut needed_keys,
                        &mut needed_requests,
                        chunk_index,
                        raw.pos,
                        RenderRecordKind::Subchunk(y),
                    );
                }
            }
            if !needed_keys.is_empty() {
                let db_started = Instant::now();
                let values = reads.get(&needed_keys, storage_read_options.clone())?;
                db_read_ms = db_read_ms.saturating_add(db_started.elapsed().as_millis());
                exact_get_batches = exact_get_batches.saturating_add(1);
                keys_requested = keys_requested.saturating_add(needed_keys.len());
                keys_found = keys_found.saturating_add(apply_render_record_values(
                    &mut raw_chunks,
                    &needed_requests,
                    values,
                )?);
            }
        }

        check_render_load_cancelled(&options)?;
        let reused_subchunks = raw_chunks.iter().map(|raw| raw.predecoded.present.len()).sum();
        let decode_started = Instant::now();
        let (mut chunks, decode_timing) = if worker_count == 1 {
            let mut chunks = Vec::with_capacity(raw_chunks.len());
            let mut timing = ChunkDecodeTiming::default();
            for raw in raw_chunks {
                check_render_load_cancelled(&options)?;
                let (chunk, chunk_timing) = render_chunk_from_raw(raw, &options)?;
                timing.add(chunk_timing);
                chunks.push(chunk);
                emit_render_load_progress(&options, chunks.len());
            }
            (chunks, timing)
        } else {
            let executor = world_executor(worker_count)?;
            let decoded = executor.pool.install(|| {
                raw_chunks
                    .into_par_iter()
                    .map(|raw| {
                        check_render_load_cancelled(&options)?;
                        render_chunk_from_raw(raw, &options)
                    })
                    .collect::<Result<Vec<_>>>()
            })?;
            let mut chunks = Vec::with_capacity(decoded.len());
            let mut timing = ChunkDecodeTiming::default();
            for (chunk, chunk_timing) in decoded {
                timing.add(chunk_timing);
                chunks.push(chunk);
            }
            (chunks, timing)
        };
        let full_reload_ms = self.reload_incomplete_surface_chunks(
            &mut chunks,
            &options,
            requested_surface_bands.as_deref(),
            reads,
        )?;
        let decode_ms = decode_started.elapsed().as_millis();
        let mut stats = render_load_stats(&chunks, worker_count, 0, started.elapsed().as_millis());
        stats.subchunks_decoded = stats.subchunks_decoded.saturating_sub(reused_subchunks);
        stats.keys_requested = keys_requested;
        stats.keys_found = keys_found;
        stats.exact_get_batches = exact_get_batches;
        stats.prefix_scans = 0;
        stats.decode_ms = decode_ms;
        stats.db_read_ms = db_read_ms;
        stats.biome_parse_us = decode_timing.biome_parse_us;
        stats.subchunk_parse_us = decode_timing.subchunk_parse_us;
        stats.surface_scan_us = decode_timing.surface_scan_us;
        stats.block_entity_parse_us = decode_timing.block_entity_parse_us;
        stats.biome_parse_ms = stats.biome_parse_us / 1_000;
        stats.subchunk_parse_ms = stats.subchunk_parse_us / 1_000;
        stats.surface_scan_ms = stats.surface_scan_us / 1_000;
        stats.block_entity_parse_ms = stats.block_entity_parse_us / 1_000;
        stats.full_reload_ms = full_reload_ms;
        stats.detected_format = self.format;
        stats.legacy_pocket_chunks = if self.format == WorldFormat::PocketChunksDat {
            stats.legacy_terrain_records
        } else {
            0
        };
        log_render_load_complete(&stats);
        Ok((chunks, stats))
    }

    fn reload_incomplete_surface_chunks(
        &self,
        chunks: &mut [ChunkData],
        options: &ChunkLoadOptions,
        requested_bands: Option<&[RequestedSurfaceBands]>,
        reads: &mut ExactRenderReads<'_>,
    ) -> Result<u128> {
        if !uses_hint_surface_subchunks(options) {
            return Ok(0);
        }

        let mut full_options = options.clone();
        exact_surface_full_request(&mut full_options);
        let mut reload_indexes = Vec::new();
        for (index, chunk) in chunks.iter().enumerate() {
            if exact_surface_reload_required(chunk)? {
                reload_indexes.push(index);
            }
        }
        if reload_indexes.is_empty() {
            return Ok(0);
        }
        check_render_load_cancelled(options)?;
        if let Some(requested_bands) = requested_bands {
            return self.complete_exact_surface_chunks(
                chunks,
                &reload_indexes,
                requested_bands,
                &full_options,
                reads,
            );
        }

        let reload_positions = reload_indexes.iter().map(|&index| chunks[index].pos);
        let started = Instant::now();
        let worker_count = options.threading.resolve_checked(reload_indexes.len())?;
        full_options.threading = if worker_count <= 1 {
            WorldThreadingOptions::Single
        } else {
            WorldThreadingOptions::Fixed(worker_count)
        };
        let (reloaded, stats) =
            self.load_render_chunks_with_stats(reload_positions, full_options)?;
        for (chunk_index, reloaded_chunk) in reload_indexes.into_iter().zip(reloaded) {
            if let Some(chunk) = chunks.get_mut(chunk_index) {
                *chunk = reloaded_chunk;
            }
        }
        let elapsed = started.elapsed().as_millis().max(stats.load_ms);
        log::debug!(
            "hint surface full reload complete (chunks={}, workers={}, load_ms={}, db_read_ms={}, decode_ms={})",
            stats.requested_chunks,
            stats.worker_threads,
            stats.load_ms,
            stats.db_read_ms,
            stats.decode_ms
        );
        Ok(elapsed)
    }

    fn complete_exact_surface_chunks(
        &self,
        chunks: &mut [ChunkData],
        reload_indexes: &[usize],
        requested: &[RequestedSurfaceBands],
        options: &ChunkLoadOptions,
        reads: &mut ExactRenderReads<'_>,
    ) -> Result<u128> {
        use crate::surface::complete_render_surface;

        let started = Instant::now();
        let worker_count = options.threading.resolve_checked(reload_indexes.len())?;
        let mut keys = crate::storage::StorageKeyBatchBuilder::new();
        let mut bands = Vec::new();
        for &index in reload_indexes {
            check_render_load_cancelled(options)?;
            for y in planned_render_subchunk_ys(chunks[index].pos, options, None)? {
                if !requested[index].contains(y) {
                    let key = ChunkKey::subchunk(chunks[index].pos, y).encode_inline();
                    keys.push(key.as_bytes());
                    bands.push((index, y));
                }
            }
        }

        // Keep the original exact multi-get's coalescing; only the unresolved keys are read.
        // A read-only storage version makes previously absent keys reusable as well.
        let values = if bands.is_empty() {
            Vec::new()
        } else {
            let keys = keys.finish();
            reads.get(keys.keys(), to_render_storage_read_options(options))?
        };
        if bands.len() != values.len() {
            return Err(BedrockWorldError::Validation(
                "surface completion returned the wrong number of raw records".into(),
            ));
        }
        let mut by_chunk = (0..chunks.len()).map(|_| Vec::new()).collect::<Vec<_>>();
        for ((index, y), value) in bands.into_iter().zip(values) {
            if let Some(value) = value {
                by_chunk[index].push((y, value));
                // Release the now-stale columns before any completion workers run.
                chunks[index].column_samples = None;
            }
        }

        if worker_count <= 1 {
            for (completed, &index) in reload_indexes.iter().enumerate() {
                check_render_load_cancelled(options)?;
                let values = std::mem::take(&mut by_chunk[index]);
                if !values.is_empty() {
                    complete_render_surface(&mut chunks[index], values, options)?;
                }
                emit_render_load_progress(options, completed + 1);
            }
        } else {
            world_executor(worker_count)?.pool.install(|| {
                chunks.par_iter_mut().zip(by_chunk.into_par_iter()).try_for_each(
                    |(chunk, values)| {
                        check_render_load_cancelled(options)?;
                        if values.is_empty() {
                            return Ok(());
                        }
                        complete_render_surface(chunk, values, options)
                    },
                )
            })?;
        }
        let elapsed = started.elapsed().as_millis();
        log::debug!(
            "hint surface missing-band completion complete (chunks={}, workers={}, load_ms={elapsed})",
            reload_indexes.len(),
            worker_count,
        );
        Ok(elapsed)
    }

    /// Load render region.
    pub fn load_render_region(
        &self,
        region: Region,
        options: RegionLoadOptions,
    ) -> Result<RegionLoad> {
        if region.min_chunk_x > region.max_chunk_x || region.min_chunk_z > region.max_chunk_z {
            return Err(BedrockWorldError::Validation(format!(
                "invalid render region: min=({}, {}) max=({}, {})",
                region.min_chunk_x, region.min_chunk_z, region.max_chunk_x, region.max_chunk_z
            )));
        }
        let chunk_count_x = i64::from(region.max_chunk_x) - i64::from(region.min_chunk_x) + 1;
        let chunk_count_z = i64::from(region.max_chunk_z) - i64::from(region.min_chunk_z) + 1;
        let capacity = usize::try_from(chunk_count_x.saturating_mul(chunk_count_z))
            .map_err(|_| BedrockWorldError::Validation("render region is too large".to_string()))?;
        let mut positions = Vec::with_capacity(capacity);
        for z in region.min_chunk_z..=region.max_chunk_z {
            for x in region.min_chunk_x..=region.max_chunk_x {
                positions.push(ChunkPos {
                    x,
                    z,
                    dimension: region.dimension,
                });
            }
        }
        let (chunks, stats) = self.load_render_chunks_with_stats(positions, options.into())?;
        Ok(RegionLoad {
            region,
            chunks,
            stats,
        })
    }

    /// Get block state at.
    pub fn block_state(
        &self,
        dimension: crate::Dimension,
        block_pos: BlockPos,
    ) -> Result<Option<BlockState>> {
        let chunk_pos = block_pos.to_chunk_pos(dimension);
        let (_, block_y, _) = block_pos.in_chunk_offset();
        let subchunk_y = block_y_to_subchunk_y(block_y)?;
        let subchunk = self.subchunk(chunk_pos, subchunk_y, SubChunkDecodeMode::FullIndices)?;
        let (local_x, _, local_z) = block_pos.in_chunk_offset();
        let local_y = u8::try_from(block_y - i32::from(subchunk_y) * 16).map_err(|_| {
            BedrockWorldError::Validation(format!("block y={block_y} is outside subchunk bounds"))
        })?;
        if let Some(subchunk) = subchunk {
            if let Some(state) = subchunk.block_state_at(local_x, local_y, local_z) {
                return Ok(Some(state.clone()));
            }
            if let Some(id) = subchunk.legacy_block_id_at(local_x, local_y, local_z) {
                return Ok(Some(
                    crate::chunk::legacy_terrain::legacy_numeric_block_state(
                        id,
                        subchunk.legacy_block_data_at(local_x, local_y, local_z),
                    ),
                ));
            }
        }
        self.legacy_terrain_block_state_at(chunk_pos, local_x, block_y, local_z)
    }

    /// Decodes the subchunk layer containing the requested world Y coordinate.
    pub fn subchunk_layer(
        &self,
        pos: ChunkPos,
        y: i32,
        mode: SubChunkDecodeMode,
    ) -> Result<Option<SubChunk>> {
        let subchunk_y = block_y_to_subchunk_y(y)?;
        self.subchunk(pos, subchunk_y, mode)
    }
}
