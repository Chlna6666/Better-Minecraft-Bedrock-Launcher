//! Bounded flat-world generation for a new, exclusive destination.
//! Encode a vertical template once; every horizontal chunk shares its payloads.
use super::{CreateOptions, Spawn, World};
use crate::{
    BedrockWorldError, BlockPalette, BlockState, ChunkKey, ChunkPos, ChunkRecordTag, Dimension,
    NbtTag, Result, block_storage_index, encode_data3d_quart,
};
use std::path::Path;

/// A horizontal rectangle centred on chunk (0,0). Layers run from y = -64 up.
#[derive(Debug, Clone)]
pub struct FlatWorldPlan {
    width: u8,
    depth: u8,
    layers: Vec<(String, u16)>,
    height: u16,
}

fn invalid(reason: &str) -> BedrockWorldError {
    BedrockWorldError::Validation(reason.into())
}

impl FlatWorldPlan {
    /// Accept known, non-ticking vanilla blocks only. Unsupported IDs, states and
    /// block entities must never be silently replaced by a different block.
    pub fn parse(width: u8, depth: u8, spec: &str) -> Result<Self> {
        if !(1..=32).contains(&width) || !(1..=32).contains(&depth) || spec.len() > 1024 {
            return Err(invalid("X/Z: 1–32 chunks; layer text ≤ 1024 bytes"));
        }
        let mut layers = Vec::new();
        let mut height = 0u16;
        for item in spec.split(',') {
            let (name, count) = item
                .trim()
                .rsplit_once('*')
                .ok_or_else(|| invalid("block*count, block*count"))?;
            let name = name
                .trim()
                .strip_prefix("minecraft:")
                .unwrap_or(name.trim());
            if !matches!(
                name,
                "bedrock"
                    | "stone"
                    | "dirt"
                    | "grass_block"
                    | "cobblestone"
                    | "glass"
                    | "iron_block"
                    | "gold_block"
                    | "diamond_block"
                    | "obsidian"
                    | "oak_planks"
                    | "emerald_block"
                    | "bricks"
                    | "netherrack"
                    | "end_stone"
                    | "sandstone"
                    | "smooth_stone"
                    | "snow"
                    | "white_wool"
                    | "red_wool"
            ) {
                return Err(invalid(&format!("Unsupported block: {name}")));
            }
            let n = count
                .trim()
                .parse::<u16>()
                .map_err(|_| invalid("Layer thickness: 1–128"))?;
            if n == 0 || n > 128 - height || layers.len() >= 16 {
                return Err(invalid("1–16 layers; 1–128 blocks total"));
            }
            height += n;
            layers.push((format!("minecraft:{name}"), n));
        }
        Ok(Self {
            width,
            depth,
            layers,
            height,
        })
    }

    /// Returns (chunk count, non-air block count, spawn Y).
    pub fn dimensions(&self) -> (u32, u32, i32) {
        let chunks = u32::from(self.width) * u32::from(self.depth);
        (
            chunks,
            chunks * 256 * u32::from(self.height),
            i32::from(self.height) - 64,
        )
    }

    /// Create only a new directory. Never write into a pre-existing world,
    /// even if it is empty. The caller chooses a single child of a picked folder.
    pub fn create_new(&self, path: &Path, mut options: CreateOptions) -> Result<()> {
        if options.level_name.trim().is_empty() || !path.is_absolute() {
            return Err(invalid(
                "An absolute destination and a level name are required",
            ));
        }
        let (_, _, spawn_y) = self.dimensions();
        options.spawn = Spawn {
            x: 8,
            y: spawn_y,
            z: 8,
        };
        let layers = self
            .layers
            .iter()
            .map(|(name, n)| serde_json::json!({"block_name": name, "count": n}))
            .collect::<Vec<_>>();
        let flat = serde_json::json!({"biome_id":1,"block_layers":layers,"encoding_version":6,
            "structure_options":null,"world_version":"version.post_1_18"})
        .to_string();
        let biomes = encode_data3d_quart(&[self.height as i16 - 1; 256], &[[1; 64]; 24])?;
        let state = |name: &str| {
            let mut b = BlockState {
                name: name.to_owned(),
                states: Default::default(),
                version: Some(18_168_865),
            };
            if name == "minecraft:bedrock" {
                b.states.insert("infiniburn_bit".into(), NbtTag::Byte(0));
            }
            b
        };
        let mut palette = vec![state("minecraft:air")];
        let mut column = vec![];
        for (name, n) in &self.layers {
            column.extend(std::iter::repeat_n(palette.len() as u16, usize::from(*n)));
            palette.push(state(name));
        }
        let mut subchunks = vec![];
        for (i, slab) in column.chunks(16).enumerate() {
            let y = i as i8 - 4;
            let mut indices = vec![0; 4096];
            for x in 0..16 {
                for z in 0..16 {
                    let base = block_storage_index(x, 0, z);
                    indices[base..base + slab.len()].copy_from_slice(slab);
                }
            }
            let p = BlockPalette::with_unpacked_indices(palette.clone(), indices, None);
            subchunks.push((
                y,
                crate::chunk::encoding::encode_paletted_subchunk(9, y, &[&p])?,
            ));
        }
        // create_dir is the exclusive claim. No check-then-overwrite race on a
        // user-provided directory; a failed write is retained for inspection.
        std::fs::create_dir(path)?;
        let world = World::create(path, options)?;
        let mut dat = world.read_level_dat()?;
        let NbtTag::Compound(root) = &mut dat.root else {
            return Err(invalid("Invalid level.dat root"));
        };
        root.insert("Generator".into(), NbtTag::Int(2));
        root.insert("FlatWorldLayers".into(), NbtTag::String(flat));
        root.insert("hasBeenLoadedInCreative".into(), NbtTag::Byte(1));
        world.write_level_dat(&dat)?;
        let mut tx = world.transaction();
        for z in 0..i32::from(self.depth) {
            for x in 0..i32::from(self.width) {
                let pos = ChunkPos {
                    x: x - i32::from(self.width / 2),
                    z: z - i32::from(self.depth / 2),
                    dimension: Dimension::Overworld,
                };
                tx.put_raw(&ChunkKey::new(pos, ChunkRecordTag::Version), vec![40u8]);
                tx.put_raw(&ChunkKey::new(pos, ChunkRecordTag::Data3D), biomes.clone());
                for (y, bytes) in &subchunks {
                    tx.put_raw(&ChunkKey::subchunk(pos, *y), bytes.clone())
                }
                tx.put_raw(
                    &ChunkKey::new(pos, ChunkRecordTag::FinalizedState),
                    2_i32.to_le_bytes().to_vec(),
                );
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(all(test, feature = "bedrock-leveldb"))]
mod tests {
    use super::*;
    #[test]
    fn flat_world_round_trip_and_exclusive_target() {
        let plan =
            FlatWorldPlan::parse(3, 2, "minecraft:bedrock*1, stone*15, gold_block*2").unwrap();
        assert_eq!(plan.dimensions(), (6, 27648, -46));
        let root = std::env::temp_dir().join(format!(
            "bmcbl-flat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let opts = CreateOptions::new("QA", -123);
        assert!(plan.create_new(&root, opts.clone()).is_err());
        let path = root.join("world");
        plan.create_new(&path, opts.clone()).unwrap();
        let bytes = std::fs::read(path.join("level.dat")).unwrap();
        assert!(plan.create_new(&path, opts).is_err());
        assert_eq!(bytes, std::fs::read(path.join("level.dat")).unwrap());
        let world = World::open(
            &path,
            super::super::OpenOptions {
                read_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        let NbtTag::Compound(root_tag) = world.read_level_dat().unwrap().root else {
            panic!()
        };
        assert_eq!(root_tag["RandomSeed"], NbtTag::Long(-123));
        assert_eq!(root_tag["SpawnY"], NbtTag::Int(-46));
        assert_eq!(root_tag["Generator"], NbtTag::Int(2));
        for x in -1..=1 {
            for z in -1..=0 {
                let chunk = world
                    .chunk(ChunkPos {
                        x,
                        z,
                        dimension: Dimension::Overworld,
                    })
                    .unwrap();
                for (sy, iy, name) in [
                    (-4, 0, "minecraft:bedrock"),
                    (-4, 15, "minecraft:stone"),
                    (-3, 1, "minecraft:gold_block"),
                    (-3, 2, "minecraft:air"),
                ] {
                    let part = chunk.subchunk(sy).unwrap().unwrap();
                    assert_eq!(part.block_state_at(14, iy, 8).unwrap().name, name);
                }
                let data = chunk
                    .records
                    .iter()
                    .find(|r| r.key.tag == ChunkRecordTag::Data3D)
                    .unwrap();
                assert_eq!(
                    crate::Biome3d::parse(&data.value).unwrap().height_map,
                    vec![17; 256]
                );
            }
        }
        drop(world);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn flat_world_rejects_bad_dimensions_and_layers() {
        for args in [
            (0, 1, "stone*1"),
            (33, 1, "stone*1"),
            (1, 1, "stone*0"),
            (1, 1, "stone*128,dirt*1"),
            (1, 1, "foo*1"),
            (1, 1, "bedrock*2,air*1"),
            (1, 1, "stone*1,"),
        ] {
            assert!(FlatWorldPlan::parse(args.0, args.1, args.2).is_err());
        }
    }
}
