//! Reusable model templates. Per-block vertices are expanded by the GPU, not this adapter.
use super::*;
use std::{
    collections::hash_map::Entry,
    hash::{Hash, Hasher},
    ops::Range,
};

#[derive(Clone, Debug, Eq, PartialEq)]
/// Canonical full-state cache key shared by GPU template deduplication and
/// the CPU fallback's neighbor-dependent shape memo.
pub(super) struct QueryKey(pub(super) BlockStateQuery);
impl Hash for QueryKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.name.hash(state);
        for (name, value) in &self.0.states {
            name.hash(state);
            match value {
                bedrock_block_model::BlockStateValue::Bool(v) => {
                    0u8.hash(state);
                    v.hash(state);
                }
                bedrock_block_model::BlockStateValue::Int(v) => {
                    1u8.hash(state);
                    v.hash(state);
                }
                bedrock_block_model::BlockStateValue::String(v) => {
                    2u8.hash(state);
                    v.hash(state);
                }
            }
        }
    }
}

#[derive(Eq, PartialEq, Hash)]
enum ModelKey {
    Cube(MaterialName, [[u32; 4]; 6], bool, u16),
    Detail(usize, MaterialName, [u32; 4], bool, u16, Option<QueryKey>),
    Fluid(MaterialName, [u32; 4], bool, u32, [Option<u32>; 6]),
}

pub(super) struct ModelRecord {
    pub key: BlockKey,
    pub faces: Range<u32>,
    pub height: f32,
    pub mask: u32,
    /// Canonical opaque full cube, eligible for the native GPU cell mesher.
    /// Transparent, fluid and detail models remain neighbor-aware instances.
    pub opaque_cube: bool,
}
pub(super) struct ModelPlan {
    pub faces: Vec<StreamFace>,
    pub neighbours: Vec<[i32; 3]>,
    pub records: Vec<ModelRecord>,
    pub min_offset: [i32; 3],
    pub max_offset: [i32; 3],
    pub centers: Vec<(f32, f32)>,
    range_centers: FxHashMap<(u32, u32), [f32; 2]>,
}

impl ModelPlan {
    pub(super) fn new(
        builder: &SceneBuilder,
        blocks: &ChunkBlocks,
        skip_cell: impl Fn(i32, bool) -> bool,
    ) -> Self {
        let mut plan = Self {
            faces: Vec::new(),
            neighbours: Vec::new(),
            records: Vec::new(),
            min_offset: [-1; 3],
            max_offset: [1; 3],
            centers: Vec::new(),
            range_centers: FxHashMap::default(),
        };
        let mut models = FxHashMap::<ModelKey, Range<u32>>::default();
        for (records, glass) in [(&blocks.opaque_blocks, false), (&blocks.glass_blocks, true)] {
            for block in records {
                if skip_cell(block.key.y, false) {
                    continue;
                }
                let colors = FACE_DEFINITIONS.map(|face| {
                    block
                        .colors
                        .color_from_normal(face.normal)
                        .map(f32::to_bits)
                });
                let hidden = if glass {
                    builder.hidden_glass_sides(block.key, &block.material)
                } else {
                    0
                };
                let key = ModelKey::Cube(block.material.clone(), colors, glass, hidden);
                let range = models
                    .entry(key)
                    .or_insert_with(|| {
                        let start = plan.faces.len() as u32;
                        for face in FACE_DEFINITIONS {
                            if hidden & u16::from(super::neighbors::detail_side(face.normal)) != 0 {
                                continue;
                            }
                            plan.push(
                                stream_cube_face(
                                    BlockKey { x: 0, y: 0, z: 0 },
                                    face,
                                    block.colors.color_from_normal(face.normal),
                                    face_material_name(block.material.clone(), face.normal),
                                    if glass {
                                        StreamPass::Glass
                                    } else {
                                        StreamPass::Opaque
                                    },
                                ),
                                face.normal,
                            );
                        }
                        start..plan.faces.len() as u32
                    })
                    .clone();
                if range.is_empty() {
                    continue;
                }
                plan.records.push(ModelRecord {
                    key: block.key,
                    faces: range,
                    height: 1.0,
                    mask: if glass { 0 } else { 1 },
                    opaque_cube: !glass,
                });
            }
        }
        // Each miss expands model UVs once. Reuse the temporary face allocation
        // for the remaining misses, while the immutable templates keep their order.
        let mut detail_faces = Vec::new();
        for (records, glass) in [
            (&blocks.detail_blocks, false),
            (&blocks.glass_detail_blocks, true),
        ] {
            for block in records {
                let custom = block.normalized_name.contains(':')
                    && !block.normalized_name.starts_with("minecraft:");
                if !custom && skip_cell(block.key.y, true) {
                    continue;
                }
                let hidden = if glass {
                    builder.hidden_glass_sides(block.key, &block.material)
                } else {
                    u16::from(builder.hidden_snow_sides(block))
                };
                let key = ModelKey::Detail(
                    Arc::as_ptr(&block.shape) as usize,
                    block.material.clone(),
                    block.color.map(f32::to_bits),
                    glass,
                    hidden,
                    builder.detail_shape_query(block).map(QueryKey),
                );
                let range = match models.entry(key) {
                    Entry::Occupied(entry) => entry.get().clone(),
                    Entry::Vacant(entry) => {
                        let start = plan.faces.len() as u32;
                        let ModelKey::Detail(_, _, _, _, _, query) = entry.key() else {
                            unreachable!("only detail keys are inserted by this loop");
                        };
                        let inferred = query
                            .as_ref()
                            .and_then(|query| model_family::resolve_shape(&query.0))
                            .map(detail_shape_from_model);
                        push_detail_block_faces(
                            block,
                            BlockKey { x: 0, y: 0, z: 0 },
                            inferred.as_ref().unwrap_or(&block.shape),
                            &mut detail_faces,
                        );
                        let unshaded = block.normalized_name.ends_with("redstone_wire")
                            || is_unshaded_detail(&block.normalized_name);
                        for mut face in detail_faces.drain(..) {
                            let neighbour = super::neighbors::detail_neighbor(
                                &face,
                                BlockKey { x: 0, y: 0, z: 0 },
                            );
                            if hidden != 0
                                && hidden
                                    & super::neighbors::contact_bit(
                                        &face,
                                        BlockKey { x: 0, y: 0, z: 0 },
                                        neighbour,
                                    )
                                    != 0
                            {
                                continue;
                            }
                            if unshaded {
                                face.shade = 1.0;
                            }
                            plan.push(
                                stream_face_from_preview(
                                    face,
                                    if glass {
                                        StreamPass::DetailGlass
                                    } else {
                                        StreamPass::DetailOpaque
                                    },
                                ),
                                neighbour,
                            );
                        }
                        let range = start..plan.faces.len() as u32;
                        entry.insert(range.clone());
                        range
                    }
                };
                if !range.is_empty() {
                    plan.records.push(ModelRecord {
                        key: block.key,
                        faces: range,
                        height: 1.0,
                        // The template already removed pane contacts, excluding foliage.
                        mask: if glass { 0 } else { 1 },
                        opaque_cube: false,
                    });
                }
            }
        }
        for (records, water) in [(&blocks.water_blocks, true), (&blocks.lava_blocks, false)] {
            for block in records {
                if skip_cell(block.key.y, false) {
                    continue;
                }
                let kind = if water {
                    BlockClass::Water
                } else {
                    BlockClass::Lava
                };
                let surface = builder.fluid_surface_height(block.key, block.height, kind);
                // A binary same-fluid mask loses steps between unequal levels.
                // Share the exposed shape, including its surface-anchored UVs.
                let bottoms = FACE_DEFINITIONS.map(|face| {
                    builder
                        .fluid_face_bottom_at(block.key, face, kind, surface)
                        .map(f32::to_bits)
                });
                if bottoms == [None; 6] {
                    continue;
                }
                let key = ModelKey::Fluid(
                    block.material.clone(),
                    block.color.map(f32::to_bits),
                    water,
                    surface.to_bits(),
                    bottoms,
                );
                let range = models
                    .entry(key)
                    .or_insert_with(|| {
                        let start = plan.faces.len() as u32;
                        for (face, bottom) in FACE_DEFINITIONS.into_iter().zip(bottoms) {
                            let Some(bottom) = bottom else { continue };
                            plan.push(
                                stream_fluid_face_segment(
                                    BlockKey { x: 0, y: 0, z: 0 },
                                    face,
                                    block.color,
                                    fluid_material(block, face.normal),
                                    if water {
                                        StreamPass::Water
                                    } else {
                                        StreamPass::Lava
                                    },
                                    f32::from_bits(bottom),
                                    surface,
                                ),
                                face.normal,
                            );
                        }
                        start..plan.faces.len() as u32
                    })
                    .clone();
                plan.records.push(ModelRecord {
                    key: block.key,
                    faces: range,
                    height: 1.0,
                    mask: 0,
                    opaque_cube: false,
                });
            }
        }
        for record in &plan.records {
            plan.range_centers
                .entry((record.faces.start, record.faces.end))
                .or_insert_with(|| {
                    plan.centers[record.faces.start as usize..record.faces.end as usize]
                        .iter()
                        .fold([f32::MAX, -f32::MAX], |[min, max], &(a, b)| {
                            [min.min(a), max.max(b)]
                        })
                });
        }
        plan
    }
    fn push(&mut self, face: StreamFace, neighbour: [i32; 3]) {
        for axis in 0..3 {
            self.min_offset[axis] = self.min_offset[axis].min(neighbour[axis]);
            self.max_offset[axis] = self.max_offset[axis].max(neighbour[axis]);
        }
        let center = face.corners.iter().map(|p| p[1] as f32).sum::<f32>() * 0.25;
        self.faces.push(face);
        self.neighbours.push(neighbour);
        self.centers.push((center, center));
    }
    pub(super) fn band_range(&self, record: &ModelRecord) -> (i32, i32) {
        let [min, max] = self.range_centers[&(record.faces.start, record.faces.end)];
        (
            ((record.key.y as f32 + min * record.height) / 64.0).floor() as i32,
            ((record.key.y as f32 + max * record.height) / 64.0).floor() as i32,
        )
    }
}
