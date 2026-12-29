use super::*;

/// Collects renderable block records from the selected subchunks.
///
/// # Errors
/// Returns an error if a block cannot be added to the scene.
pub fn collect(
    chunk: &ChunkData,
    block_models: Option<&BlockModelRepository>,
    biome_blend: Option<&BiomeBlendField>,
    include_subchunk: impl Fn(i8) -> bool,
) -> Result<ChunkBlocks, String> {
    let palette = RenderPalette::builtin_shared();
    let mut colors = BlockColorCache::new(&palette);
    let mut properties = BlockPropertiesCache::new(block_models);
    let entities = block_entity_model_states(chunk);
    let sections = chunk
        .subchunks
        .iter()
        .filter(|&(&y, _)| include_subchunk(y))
        .map(|(&y, section)| (y, SubchunkPalette::classify(section)))
        .filter(|(_, palette)| palette.renderable);
    let mut blocks = ChunkBlocks::default();
    let origin_x = chunk.pos.x.saturating_mul(16);
    let origin_z = chunk.pos.z.saturating_mul(16);
    // Drop temporary decoded indices before moving on to the next section.
    for (section_y, palette) in sections {
        blocks.occupied.reserve(4096);
        blocks.opaque_blocks.reserve(4096);
        for local_y in 0u8..16 {
            let y = i32::from(section_y) * 16 + i32::from(local_y);
            for z in 0u8..16 {
                for x in 0u8..16 {
                    let (primary, secondary) = palette.layers_at(x, local_y, z);
                    if primary.is_none() && secondary.is_none() {
                        continue;
                    }
                    let key = BlockKey {
                        x: origin_x + i32::from(x),
                        y,
                        z: origin_z + i32::from(z),
                    };
                    blocks.push_layers(
                        key,
                        primary,
                        secondary,
                        block_biome_sample(chunk, x, z, y, biome_blend),
                        entities.get(&key),
                        &mut properties,
                        &mut colors,
                    );
                }
            }
        }
    }
    blocks.rebuild_neighbor_indexes();
    blocks.internally_culled_blocks = filter_internal_block_records(&mut blocks);
    blocks.compact_storage();
    Ok(blocks)
}
