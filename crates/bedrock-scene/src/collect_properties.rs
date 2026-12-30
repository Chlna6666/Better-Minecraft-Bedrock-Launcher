//! Resolves immutable palette-entry properties once instead of once for every occupied voxel.

use super::{
    Arc, BiomeSample, BlockClass, BlockEntityModelState, BlockFaceColors, BlockModelRepository,
    BlockState, ConnectionKind, DetailShape, FxHashMap, MaterialName, NeighborModel, RenderPalette,
    StairState, block_color, block_face_colors, connection_kind, detail_shape, fluid_height,
    lava_color, material_block_name, material_name, neighbor_model, normalized_block_name,
    door_upper, piston_facing, resolved_detail_shape, stair_state, transparent_color,
    water_color,
};

pub(super) struct BlockPropertiesCache<'a> {
    models: Option<&'a BlockModelRepository>,
    entries: FxHashMap<usize, BlockProperties>,
}

impl<'a> BlockPropertiesCache<'a> {
    pub(super) fn new(models: Option<&'a BlockModelRepository>) -> Self {
        Self {
            models,
            entries: FxHashMap::default(),
        }
    }

    pub(super) fn resolve(&mut self, state: &BlockState, class: BlockClass) -> &BlockProperties {
        // The cache is local to one immutable ChunkData traversal. Palette entries keep stable
        // addresses for that traversal, so no state hashing, cloning or persistent pointer is needed.
        self.entries
            .entry(std::ptr::from_ref(state) as usize)
            .or_insert_with(|| BlockProperties::new(state, class, self.models))
    }
}

/// Hashable copy of the color-affecting part of one biome sample. Two blocks
/// share one color resolution iff their palette entry and this key are equal.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct BiomeColorKey {
    biome_id: Option<u32>,
    legacy_color: Option<[u8; 4]>,
    grass_tint: Option<[u8; 4]>,
    foliage_tint: Option<[u8; 4]>,
    dry_foliage_tint: Option<[u8; 4]>,
    water_tint: Option<[u8; 4]>,
}

impl BiomeColorKey {
    fn from_sample(sample: BiomeSample) -> Self {
        Self {
            biome_id: sample.biome_id,
            legacy_color: sample
                .legacy_color
                .map(|color| [color.red, color.green, color.blue, color.alpha]),
            grass_tint: sample
                .grass_tint
                .map(|color| [color.red, color.green, color.blue, color.alpha]),
            dry_foliage_tint: sample.dry_foliage_tint.map(|color| color.to_array()),
            water_tint: sample.water_tint.map(|color| color.to_array()),
            foliage_tint: sample
                .foliage_tint
                .map(|color| [color.red, color.green, color.blue, color.alpha]),
        }
    }
}

/// One palette entry's color variants resolved against one biome sample.
pub(super) struct BlockColorEntry {
    pub(super) face: BlockFaceColors,
    pub(super) flat: [f32; 4],
    pub(super) transparent: [f32; 4],
    pub(super) water: [f32; 4],
    pub(super) lava: [f32; 4],
}

/// Resolves per-block colors once per (palette entry, biome sample) instead of
/// once for every occupied voxel. Mirrors [`BlockPropertiesCache`]: palette
/// entries keep stable addresses for one immutable ChunkData traversal, so a
/// pointer key replaces state-name hashing. A typical chunk resolves a few
/// hundred entries instead of tens of thousands of multi-probe palette
/// lookups and tint computations.
pub(super) struct BlockColorCache<'a> {
    palette: &'a RenderPalette,
    /// Structure/model inspection uses the palette's authored colors without
    /// simulated directional face lighting. World previews retain their shading.
    shade_faces: bool,
    entries: FxHashMap<(usize, Option<BiomeColorKey>), BlockColorEntry>,
}

impl<'a> BlockColorCache<'a> {
    pub(super) fn new(palette: &'a RenderPalette) -> Self {
        Self {
            palette,
            shade_faces: true,
            entries: FxHashMap::default(),
        }
    }

    pub(super) fn new_neutral(palette: &'a RenderPalette) -> Self {
        Self {
            palette,
            shade_faces: false,
            entries: FxHashMap::default(),
        }
    }

    pub(super) fn resolve(
        &mut self,
        state: &BlockState,
        biome: Option<BiomeSample>,
    ) -> &BlockColorEntry {
        let key = (
            std::ptr::from_ref(state) as usize,
            biome.map(BiomeColorKey::from_sample),
        );
        self.entries.entry(key).or_insert_with(|| BlockColorEntry {
            face: block_face_colors(self.palette, state, biome, self.shade_faces),
            flat: block_color(self.palette, state, biome),
            transparent: transparent_color(self.palette, state, biome),
            water: water_color(self.palette, state, biome),
            lava: lava_color(self.palette, state, biome),
        })
    }
}

pub(super) struct BlockProperties {
    pub(super) material: MaterialName,
    pub(super) normalized_name: Arc<str>,
    pub(super) stair_state: Option<StairState>,
    pub(super) connection_kind: Option<ConnectionKind>,
    pub(super) neighbor_model: NeighborModel,
    pub(super) fluid_height: f32,
    pub(super) foliage: bool,
    shape: Option<Arc<DetailShape>>,
    resolved_shape: bool,
}

impl BlockProperties {
    pub(super) fn new(
        state: &BlockState,
        class: BlockClass,
        models: Option<&BlockModelRepository>,
    ) -> Self {
        let material_source = material_block_name(state, class);
        let resolved = models.and_then(|models| resolved_detail_shape(models, state, class));
        let resolved_shape = resolved.is_some();
        let shape = resolved
            .or_else(|| {
                (!matches!(class, BlockClass::Water | BlockClass::Lava))
                    .then(|| detail_shape(state, None))
                    .flatten()
            })
            .map(Arc::new);
        let normalized_name = normalized_block_name(&state.name);
        let properties = Self {
            material: material_name(material_source.as_ref(), class),
            foliage: class == BlockClass::Opaque
                && super::is_foliage_block(normalized_name.trim_start_matches("minecraft:")),
            normalized_name: Arc::from(normalized_name),
            stair_state: stair_state(state),
            connection_kind: connection_kind(state),
            // Piston bases keep the resolved palette shape (the retracted platform cube)
            // AND stay neighbour-driven: an arm block in the facing direction flips the
            // pushed face to the dark inner art, which the cached shape cannot know.
            // Door upper halves are the same shape of problem: their own hinge/open
            // storage is unreliable, so the placement comes from the lower half below.
            neighbor_model: door_upper(state)
                .map(NeighborModel::DoorUpper)
                .or_else(|| {
                    piston_facing(state).map(NeighborModel::PistonBase)
                })
                .unwrap_or_else(|| {
                    if resolved_shape {
                        NeighborModel::None
                    } else {
                        neighbor_model(state)
                    }
                }),
            fluid_height: fluid_height(state),
            shape,
            resolved_shape,
        };
        properties
    }

    pub(super) fn shape(
        &self,
        state: &BlockState,
        entity: Option<&BlockEntityModelState>,
    ) -> Option<Arc<DetailShape>> {
        // A bed's colour comes from its block entity, so a bed must never take the cached shape:
        // that cache is keyed by palette entry, which cannot tell a red bed from a white one.
        // The golem statue pose and the skull yaw live on the block entity too and need the
        // same bypass.
        let entity_coloured = entity.is_some_and(|entity| {
            entity.bed_colour.is_some() || entity.pose.is_some() || entity.skull_yaw.is_some()
        });
        if entity_coloured {
            return detail_shape(state, entity).map(Arc::new);
        }
        if self.resolved_shape || entity.is_none() {
            self.shape.clone()
        } else {
            // Paired chests depend on block-entity coordinates, not only the palette entry.
            detail_shape(state, entity).map(Arc::new)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn repeated_palette_entries_share_materials_and_detail_geometry() {
        let state = BlockState {
            name: "minecraft:oak_stairs".into(),
            states: BTreeMap::new(),
            version: None,
        };
        let mut cache = BlockPropertiesCache::new(None);
        let first = cache.resolve(&state, BlockClass::DetailOpaque);
        let material = first.material.clone();
        let shape = first.shape(&state, None).unwrap();
        let second = cache.resolve(&state, BlockClass::DetailOpaque);
        assert!(Arc::ptr_eq(&material, &second.material));
        assert!(Arc::ptr_eq(&shape, &second.shape(&state, None).unwrap()));
        assert_eq!(cache.entries.len(), 1);
    }
}
