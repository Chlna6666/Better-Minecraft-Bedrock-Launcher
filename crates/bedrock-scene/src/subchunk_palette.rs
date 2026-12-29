use super::*;

type Entry<'a> = (&'a BlockState, BlockClass);

pub(super) struct SubchunkPalette<'a> {
    layers: Vec<(bedrock_world::chunk::PaletteScan<'a>, Vec<BlockClass>)>,
    pub(super) renderable: bool,
}

impl<'a> SubchunkPalette<'a> {
    pub(super) fn classify(section: &'a bedrock_world::SubChunk) -> Self {
        let mut layers = Vec::new();
        let mut renderable = false;
        // Only paletted sections expose block states through SubChunk.
        if let bedrock_world::SubChunkFormat::Paletted { storages, .. } = &section.format {
            for storage in storages {
                let classes = storage
                    .states
                    .iter()
                    .map(|state| block_class(&state.name))
                    .collect::<Vec<_>>();
                if classes.iter().copied().any(block_class_is_renderable) {
                    renderable = true;
                } else if !layers.is_empty() {
                    continue;
                }
                layers.push((storage.scan(), classes));
            }
        }
        Self { layers, renderable }
    }

    pub(super) fn layers_at(&self, x: u8, y: u8, z: u8) -> (Option<Entry<'a>>, Option<Entry<'a>>) {
        let mut entries = self.layers.iter().map(|(storage, classes)| {
            let index = usize::from(storage.index_at(x, y, z)?);
            let class = *classes.get(index)?;
            block_class_is_renderable(class).then(|| (&storage.states()[index], class))
        });
        let primary = entries.next().flatten();
        // Topmost fluid wins even beneath a non-fluid overlay. A solid
        // overlay only fills an empty primary layer.
        let mut fallback = None;
        for entry in entries.rev().flatten() {
            if matches!(entry.1, BlockClass::Water | BlockClass::Lava) {
                return (primary, Some(entry));
            }
            fallback.get_or_insert(entry);
        }
        (primary, fallback)
    }
}

#[cfg(test)]
mod palette_collect_tests {
    use super::*;

    fn section(layers: &[&[&str]]) -> bedrock_world::SubChunk {
        bedrock_world::SubChunk {
            y: 0,
            format: bedrock_world::SubChunkFormat::Paletted {
                version: 9,
                storages: layers
                    .iter()
                    .map(|layer| {
                        ::bedrock_world::block::BlockPalette::with_unpacked_indices(
                            layer
                                .iter()
                                .map(|name| BlockState {
                                    name: (*name).to_owned(),
                                    states: BTreeMap::new(),
                                    version: None,
                                })
                                .collect(),
                            vec![0; 4096],
                            None,
                        )
                    })
                    .collect(),
            },
        }
    }

    #[test]
    fn multiple_fluid_storages_use_top_layer_priority() {
        let data = section(&[&["minecraft:water"], &["minecraft:lava"]]);
        let palette = SubchunkPalette::classify(&data);
        let (primary, secondary) = palette.layers_at(2, 3, 4);
        assert_eq!(primary.unwrap().1, BlockClass::Water);
        assert_eq!(secondary.unwrap().1, BlockClass::Lava);
    }

    #[test]
    fn skips_all_air_subchunks_without_losing_waterlogged_overlay() {
        let air = section(&[&["minecraft:air", "minecraft:cave_air"]]);
        assert!(!SubchunkPalette::classify(&air).renderable);
        let data = section(&[&["minecraft:oak_stairs"], &["minecraft:water"]]);
        let palette = SubchunkPalette::classify(&data);
        assert!(palette.renderable);
        let (primary, secondary) = palette.layers_at(3, 4, 5);
        assert_eq!(primary.unwrap().1, BlockClass::DetailOpaque);
        assert_eq!(secondary.unwrap().1, BlockClass::Water);
        let stone = section(&[&["minecraft:stone", "minecraft:deepslate"]]);
        let (primary, secondary) = SubchunkPalette::classify(&stone).layers_at(0, 0, 0);
        assert_eq!(primary.unwrap().1, BlockClass::Opaque);
        assert!(secondary.is_none());
    }

    #[test]
    fn air_primary_preserves_top_solid_unless_a_fluid_is_present() {
        let air = &["minecraft:air"][..];
        let stone = &["minecraft:stone"][..];
        let data = section(&[air, air, stone]);
        let (primary, secondary) = SubchunkPalette::classify(&data).layers_at(0, 0, 0);
        assert!(primary.is_none());
        assert_eq!(secondary.unwrap().1, BlockClass::Opaque);
        let data = section(&[air, &["minecraft:water"], stone]);
        let (_, secondary) = SubchunkPalette::classify(&data).layers_at(0, 0, 0);
        assert_eq!(secondary.unwrap().1, BlockClass::Water);
    }
}
