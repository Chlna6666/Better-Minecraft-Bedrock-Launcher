use super::*;

impl ChunkBlocks {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_layers(
        &mut self,
        key: BlockKey,
        primary: Option<(&BlockState, BlockClass)>,
        secondary: Option<(&BlockState, BlockClass)>,
        biome: Option<BiomeSample>,
        entity: Option<&BlockEntityModelState>,
        properties: &mut BlockPropertiesCache<'_>,
        colors: &mut BlockColorCache<'_>,
    ) {
        // A distinct liquid shares the cell even when the primary block is solid.
        // Other secondary states only fill an empty primary layer.
        let secondary = secondary.filter(|&(_, class)| {
            if primary.is_some_and(|(_, p)| p == class) {
                return false;
            }
            match class {
                BlockClass::Water => {
                    self.waterlogged_water.insert(key);
                }
                BlockClass::Lava => {
                    self.waterlogged_lava.insert(key);
                }
                _ => return primary.is_none() && block_class_is_renderable(class),
            }
            true
        });
        for (state, class) in primary.into_iter().chain(secondary) {
            self.push_block(
                key,
                state,
                class,
                biome,
                entity,
                properties.resolve(state, class),
                colors,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_block(
        &mut self,
        key: BlockKey,
        state: &BlockState,
        block_class: BlockClass,
        biome: Option<BiomeSample>,
        block_entity_state: Option<&BlockEntityModelState>,
        properties: &BlockProperties,
        colors: &mut BlockColorCache<'_>,
    ) {
        include_block_bounds(
            key,
            &mut self.min_x,
            &mut self.max_x,
            &mut self.min_y,
            &mut self.max_y,
            &mut self.min_z,
            &mut self.max_z,
        );
        // A banner's dye and pattern layers live on the block entity, so its faces name a
        // per-variant material that the texture stage composites from `banner_base` + `banner.tga`.
        // The composited sheet already carries the dye, so the vertex colour stays white.
        let banner_art = block_entity_state
            .and_then(|state| state.banner.as_deref())
            .filter(|_| is_banner_block(&state.name));
        let material = banner_art.map_or_else(
            || properties.material.clone(),
            |art| MaterialName::from(art.material_name()),
        );

        if matches!(
            block_class,
            BlockClass::TransparentGlass | BlockClass::DetailGlass
        ) {
            self.transparent_materials.insert(key, material.clone());
        }
        if let Some(kind) = properties.connection_kind {
            self.connection_kinds.insert(key, kind);
        }
        let colors = colors.resolve(state, biome);
        if let BlockClass::Water | BlockClass::Lava = block_class {
            let (cells, records, color) = if block_class == BlockClass::Water {
                (&mut self.water, &mut self.water_blocks, colors.water)
            } else {
                (&mut self.lava, &mut self.lava_blocks, colors.lava)
            };
            cells.insert(key);
            records.push(FluidBlock {
                key,
                color,
                material,
                height: properties.fluid_height,
            });
        } else if let Some(shape) = properties
            .shape(state, block_entity_state)
            .filter(|shape| !shape.is_empty())
        {
            let (records, color) = match block_class {
                BlockClass::TransparentGlass | BlockClass::DetailGlass => {
                    (&mut self.glass_detail_blocks, colors.transparent)
                }
                BlockClass::Opaque if banner_art.is_some() => (&mut self.detail_blocks, [1.0; 4]),
                _ => (&mut self.detail_blocks, colors.flat),
            };
            records.push(DetailBlock {
                key,
                normalized_name: properties.normalized_name.clone(),
                neighbor_model: properties.neighbor_model,
                stair_state: properties.stair_state,
                shape,
                color,
                material,
            });
        } else if block_class == BlockClass::Opaque {
            self.occupied.insert(key);
            // Cutout leaves occlude opaque faces but not fluids or glass.
            if properties.foliage {
                self.foliage.insert(key);
            }
            self.opaque_blocks
                .push(BlockRecord::new(key, colors.face, material));
        } else if block_class == BlockClass::TransparentGlass {
            self.glass.insert(key);
            self.glass_blocks
                .push(BlockRecord::uniform(key, colors.transparent, material));
        }
    }
}

pub(super) fn filter_internal_block_records(blocks: &mut ChunkBlocks) -> usize {
    let opaque_before = blocks.opaque_blocks.len();
    let glass_before = blocks.glass_blocks.len();
    let water_before = blocks.water_blocks.len();
    let lava_before = blocks.lava_blocks.len();

    let occupied = &blocks.occupied;
    blocks
        .opaque_blocks
        .retain(|block| !opaque_block_is_fully_hidden(block.key, occupied));

    let glass = &blocks.glass;
    let foliage = &blocks.foliage;
    // Same-fluid neighbours include waterlogged cells: a fluid record inside
    // a waterlogged cell must not be culled as "hidden by the block" when the
    // neighbouring cell carries the same liquid layer.
    let water_cells: FxHashSet<BlockKey> = blocks
        .water
        .union(&blocks.waterlogged_water)
        .copied()
        .collect();
    let lava_cells: FxHashSet<BlockKey> = blocks
        .lava
        .union(&blocks.waterlogged_lava)
        .copied()
        .collect();
    let water = &water_cells;
    let lava = &lava_cells;
    blocks.glass_blocks.retain(|block| {
        !transparent_block_is_fully_hidden(block.key, occupied, foliage, glass, water, lava)
            || FACE_DEFINITIONS.iter().any(|&face| {
                blocks
                    .transparent_materials
                    .get(&block.key.neighbor(face))
                    .is_some_and(|other| other != &block.material)
            })
    });

    let partial_heights = &blocks.partial_fluid_heights;
    blocks.water_blocks.retain(|block| {
        !transparent_block_is_fully_hidden(block.key, occupied, foliage, water, glass, lava)
            || has_exposed_liquid_side_above_neighbor(block, water, partial_heights)
    });

    blocks.lava_blocks.retain(|block| {
        !transparent_block_is_fully_hidden(block.key, occupied, foliage, lava, glass, water)
            || has_exposed_liquid_side_above_neighbor(block, lava, partial_heights)
    });

    opaque_before
        .saturating_sub(blocks.opaque_blocks.len())
        .saturating_add(glass_before.saturating_sub(blocks.glass_blocks.len()))
        .saturating_add(water_before.saturating_sub(blocks.water_blocks.len()))
        .saturating_add(lava_before.saturating_sub(blocks.lava_blocks.len()))
}

pub(super) fn opaque_block_is_fully_hidden(
    block: BlockKey,
    occupied: &FxHashSet<BlockKey>,
) -> bool {
    FACE_DEFINITIONS
        .iter()
        .all(|face| occupied.contains(&block.neighbor(*face)))
}

pub(super) fn transparent_block_is_fully_hidden(
    block: BlockKey,
    occupied: &FxHashSet<BlockKey>,
    foliage: &FxHashSet<BlockKey>,
    same_class: &FxHashSet<BlockKey>,
    other_transparent_a: &FxHashSet<BlockKey>,
    other_transparent_b: &FxHashSet<BlockKey>,
) -> bool {
    FACE_DEFINITIONS.iter().all(|face| {
        let neighbor = block.neighbor(*face);
        same_class.contains(&neighbor)
            || (occupied.contains(&neighbor)
                // Cutout foliage never hides a transparent face: the water or
                // glass stays visible through the leaf texture gaps.
                && !foliage.contains(&neighbor)
                && !other_transparent_a.contains(&neighbor)
                && !other_transparent_b.contains(&neighbor))
    })
}

/// A fluid fully surrounded by other fluid blocks can still expose a
/// vertical upper strip beside a lower fluid level. This is the only
/// expensive path for pre-culling: the common exterior-face path returns
/// before examining level differences.
pub(super) fn has_exposed_liquid_side_above_neighbor(
    block: &FluidBlock,
    same_fluid: &FxHashSet<BlockKey>,
    partial_heights: &FxHashMap<BlockKey, f32>,
) -> bool {
    FACE_DEFINITIONS
        .into_iter()
        .filter(|face| face.normal[1] == 0)
        .any(|face| {
            let neighbour = block.key.neighbor(face);
            same_fluid.contains(&neighbour)
                && partial_heights
                    .get(&neighbour)
                    // A missing entry is the official source surface height
                    // (level/9 = 8/9), not a full column.
                    .copied()
                    .unwrap_or(SOURCE_FLUID_HEIGHT)
                    < block.height - 0.0001
        })
}
pub(super) fn include_block_bounds(
    block: BlockKey,
    min_x: &mut i32,
    max_x: &mut i32,
    min_y: &mut i16,
    max_y: &mut i16,
    min_z: &mut i32,
    max_z: &mut i32,
) {
    *min_x = (*min_x).min(block.x);
    *max_x = (*max_x).max(block.x);
    if let Ok(y) = i16::try_from(block.y) {
        *min_y = (*min_y).min(y);
        *max_y = (*max_y).max(y);
    }
    *min_z = (*min_z).min(block.z);
    *max_z = (*max_z).max(block.z);
}
