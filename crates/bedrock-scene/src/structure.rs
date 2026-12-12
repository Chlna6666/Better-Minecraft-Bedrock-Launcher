//! Scene construction from decoded Bedrock structures.

use super::*;

/// Builds a structure mesh at its chunk-aligned X/Z anchor and world Y origin.
///
/// # Errors
/// Returns an error for invalid bounds, structure indices, or mesh geometry.
pub fn build(
    structure: &bedrock_world::structure::McStructureFile,
    anchor_chunk: ChunkPos,
    origin_y: i32,
    render_palette: &RenderPalette,
) -> Result<SceneMesh, String> {
    let max_block_x = structure.size.x.saturating_sub(1);
    let max_block_z = structure.size.z.saturating_sub(1);
    let bounds = SlimeChunkBounds {
        dimension: anchor_chunk.dimension,
        min_chunk_x: anchor_chunk.x,
        max_chunk_x: anchor_chunk.x.saturating_add(max_block_x.div_euclid(16)),
        min_chunk_z: anchor_chunk.z,
        max_chunk_z: anchor_chunk.z.saturating_add(max_block_z.div_euclid(16)),
    };
    bounds.validate().map_err(|error| error.to_string())?;

    let palette = structure
        .palette
        .iter()
        .map(|entry| {
            (
                BlockState {
                    name: entry.name.clone(),
                    states: entry.states.clone(),
                    version: entry.version,
                },
                block_class(&entry.name),
            )
        })
        .collect::<Vec<_>>();
    let lookup = |index: i32| {
        let (state, class) = palette.get(usize::try_from(index).ok()?)?;
        block_class_is_renderable(*class).then_some((state, *class))
    };
    let blocks = structure
        .blocks()
        .map_err(|error| format!("结构方块索引无效：{error}"))?;
    let mut chunk_builders = FxHashMap::<ChunkKey, ChunkBlocks>::default();
    let origin_x = anchor_chunk.x.saturating_mul(16);
    let origin_z = anchor_chunk.z.saturating_mul(16);

    // The palette owns stable entries for this entire traversal.
    let mut properties = BlockPropertiesCache::new(None);
    let mut colors = BlockColorCache::new_neutral(render_palette);
    for block in blocks {
        let key = BlockKey {
            x: origin_x.saturating_add(block.x),
            y: origin_y.saturating_add(block.y),
            z: origin_z.saturating_add(block.z),
        };
        let chunk_key = ChunkKey::from_block(key);
        let builder = chunk_builders.entry(chunk_key).or_default();
        builder.push_layers(
            key,
            lookup(block.primary),
            lookup(block.secondary),
            None,
            None,
            &mut properties,
            &mut colors,
        );
    }

    let mut builder = SceneBuilder::new(bounds, 0).with_neutral_colors();
    for chunk_position in chunk_positions(bounds) {
        let chunk_key = ChunkKey::from_pos(chunk_position);
        let mut blocks = chunk_builders.remove(&chunk_key).unwrap_or_default();
        blocks.internally_culled_blocks = filter_internal_block_records(&mut blocks);
        builder.insert_prepared(PreparedChunk {
            chunk_key,
            subchunk_count: structure_subchunk_count(&blocks),
            internally_culled_blocks: blocks.internally_culled_blocks,
            blocks: Some(blocks),
        });
    }

    builder.build_selection()
}
pub(super) fn structure_subchunk_count(blocks: &ChunkBlocks) -> usize {
    let mut subchunks = FxHashSet::default();
    for block in &blocks.opaque_blocks {
        subchunks.insert(block.key.y.div_euclid(16));
    }
    for block in &blocks.glass_blocks {
        subchunks.insert(block.key.y.div_euclid(16));
    }
    for block in &blocks.detail_blocks {
        subchunks.insert(block.key.y.div_euclid(16));
    }
    for block in &blocks.glass_detail_blocks {
        subchunks.insert(block.key.y.div_euclid(16));
    }
    for block in &blocks.water_blocks {
        subchunks.insert(block.key.y.div_euclid(16));
    }
    for block in &blocks.lava_blocks {
        subchunks.insert(block.key.y.div_euclid(16));
    }
    subchunks.len()
}

#[cfg(test)]
pub(super) fn push_structure_block(
    key: BlockKey,
    primary: Option<&BlockState>,
    secondary: Option<&BlockState>,
    render_palette: &RenderPalette,
    builder: &mut ChunkBlocks,
) -> Result<(), String> {
    fn classify(state: &BlockState) -> (&BlockState, BlockClass) {
        (state, block_class(&state.name))
    }
    builder.push_layers(
        key,
        primary
            .map(classify)
            .filter(|(_, class)| block_class_is_renderable(*class)),
        secondary.map(classify),
        None,
        None,
        &mut BlockPropertiesCache::new(None),
        &mut BlockColorCache::new_neutral(render_palette),
    );
    Ok(())
}

pub(super) fn chunk_positions(bounds: SlimeChunkBounds) -> Vec<ChunkPos> {
    (bounds.min_chunk_z..=bounds.max_chunk_z)
        .flat_map(|z| {
            (bounds.min_chunk_x..=bounds.max_chunk_x).map(move |x| ChunkPos {
                x,
                z,
                dimension: bounds.dimension,
            })
        })
        .collect()
}
