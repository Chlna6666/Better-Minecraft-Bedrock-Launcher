use super::*;

// Retain the world-space texture density of each cell in a merged run.
fn append_planes(planes: FaceMerger, pass: StreamPass, output: &mut Vec<StreamFace>) {
    let mut faces = Vec::new();
    planes.emit_into(&mut faces, &mut FaceBudget::new(usize::MAX));
    output.extend(faces.into_iter().map(|face| {
        let mut face = stream_face_from_preview(face, pass);
        let span = |i: usize| {
            (0..3)
                .map(|axis| (face.corners[i][axis] - face.corners[0][axis]).abs() as f32)
                .sum::<f32>()
        };
        let width = span(1);
        let height = span(3);
        face.uv = Some(cube_face_uv(face.normal).map(|[u, v]| [u * width, v * height]));
        face
    }));
}

impl SceneBuilder {
    /// Above-ground distant terrain. Keep exact world coordinates, material
    /// transitions, exposed cliffs and the water bed. Never round the edge
    /// of a column onto a coarser grid shared with a full-detail neighbour.
    pub fn build_stream_surface_faces(
        &self,
        targets: &[ChunkPos],
        hidden: &BTreeSet<(ChunkPos, i32)>,
    ) -> Vec<ChunkFaces> {
        targets
            .par_iter()
            .filter_map(|&pos| {
                let blocks = self.block_chunks.get(&ChunkKey::from_pos(pos))?;
                let mut heights = [i32::MIN; 256];
                let mut beds = [i32::MIN; 256];
                let wet = !blocks.water.is_empty() || !blocks.waterlogged_water.is_empty();
                for block in &blocks.opaque_blocks {
                    let key = block.key;
                    if !blocks.foliage.contains(&key) {
                        let index = (key.x.rem_euclid(16) + 16 * key.z.rem_euclid(16)) as usize;
                        heights[index] = heights[index].max(key.y);
                        // Fluid render records can omit enclosed cells. The
                        // occupancy sets still identify the bed under a roof,
                        // including waterlogged plants and bottom slabs.
                        if wet && key.y > beds[index] {
                            let above = key.above();
                            if blocks.water.contains(&above) || blocks.waterlogged_water.contains(&above) {
                                beds[index] = key.y;
                            }
                        }
                    }
                }
                // A shaft or missing footprint must not be sealed by a proxy.
                // A completely covered column keeps four extra blocks below its
                // lowest surface to cover steps along the border.
                let surface = heights.into_iter().min()?;
                let bed = beds.into_iter().filter(|&y| y != i32::MIN).min().unwrap_or(surface);
                let floor = surface.min(bed).saturating_sub(4);
                let mut floors = [floor; 256];
                // A cliff can start exactly at a chunk edge. Follow the
                // neighbour down to its solid landing instead of cutting
                // off the outer wall at our own surface height.
                let bottom = i32::from(blocks.min_y);
                if floor > bottom {
                    let (x, z) = (pos.x * 16, pos.z * 16);
                    for i in 0..16 {
                        for (x, z, index) in [
                            (x - 1, z + i, 16 * i),
                            (x + 16, z + i, 16 * i + 15),
                            (x + i, z - 1, i),
                            (x + i, z + 16, 240 + i),
                        ] {
                            let mut edge = BlockKey { x, y: floor, z };
                            let neighbor = ChunkKey::from_block(edge);
                            if !self.block_chunks.contains_key(&neighbor)
                                && !self.boundary_chunks.contains_key(&neighbor)
                            {
                                continue;
                            }
                            while edge.y > bottom && !self.opaque_neighbor_hides_transparent(edge) {
                                edge.y -= 1;
                            }
                            // A steep edge must not pull the other 255
                            // stacks (and their caves) back into the mesh.
                            let limit = &mut floors[index as usize];
                            *limit = (*limit).min(edge.y);
                        }
                    }
                }
                let visible = |key: BlockKey| {
                    let index = (key.x.rem_euclid(16) + 16 * key.z.rem_euclid(16)) as usize;
                    key.y >= floors[index] && !section_is_hidden_with_face_halo(hidden, pos, key.y)
                };
                let mut faces = Vec::new();
                for (records, pass) in [
                    (&blocks.opaque_blocks, StreamPass::Opaque),
                    (&blocks.glass_blocks, StreamPass::Glass),
                ] {
                    let mut planes = FaceMerger::new();
                    for block in records.iter().filter(|b| visible(b.key)) {
                        let glass = pass == StreamPass::Glass;
                        let mask = if glass {
                            self.hidden_glass_sides(block.key, &block.material)
                        } else {
                            0
                        };
                        for face in FACE_DEFINITIONS {
                            let blocked = if glass {
                                mask & u16::from(super::neighbors::detail_side(face.normal)) != 0
                            } else {
                                self.is_opaque_neighbor(block.key, face)
                            };
                            if !blocked {
                                planes.push(
                                    block.key,
                                    face,
                                    block.colors.color_from_normal(face.normal),
                                    block.material.clone(),
                                    0.,
                                );
                            }
                        }
                    }
                    append_planes(planes, pass, &mut faces);
                }
                self.push_stream_detail_faces(blocks, &mut faces, pos, hidden, Some(floor));
                for (records, kind, pass) in [
                    (&blocks.water_blocks, BlockClass::Water, StreamPass::Water),
                    (&blocks.lava_blocks, BlockClass::Lava, StreamPass::Lava),
                ] {
                    let mut surface = FaceMerger::new();
                    for block in records.iter().filter(|b| visible(b.key)) {
                        let height = self.fluid_surface_height(block.key, block.height, kind);
                        for face in FACE_DEFINITIONS {
                            let Some(bottom) = self.exposed_fluid_face_bottom(block, face, kind)
                            else {
                                continue;
                            };
                            if face.normal[1] > 0 {
                                surface.push(
                                    block.key,
                                    face,
                                    block.color,
                                    block.material.clone(),
                                    1. - height,
                                );
                            } else {
                                faces.push(stream_fluid_face_segment(
                                    block.key,
                                    face,
                                    block.color,
                                    fluid_material(block, face.normal),
                                    pass,
                                    bottom,
                                    height,
                                ));
                            }
                        }
                    }
                    append_planes(surface, pass, &mut faces);
                }
                (!faces.is_empty()).then_some(ChunkFaces { pos, faces })
            })
            .collect()
    }

    /// Builds a coarse, material-preserving far mesh from occupied cells. The source chunks and
    /// their neighbors stay available for culling while only the target columns emit faces.
    ///
    /// # Panics
    /// Panics if the scale is not a divisor of 16 greater than one.
    pub fn build_stream_lod_faces(&self, targets: &[ChunkPos], scale: i32) -> Vec<ChunkFaces> {
        assert!(
            scale > 1 && 16 % scale == 0,
            "LOD scale must divide 16 and exceed one"
        );
        let coarse_key = |key: BlockKey| BlockKey {
            x: key.x.div_euclid(scale),
            y: key.y.div_euclid(scale),
            z: key.z.div_euclid(scale),
        };
        let mut opaque = FxHashMap::<BlockKey, &BlockRecord>::default();
        let mut glass = FxHashMap::<BlockKey, &BlockRecord>::default();
        let mut water = FxHashMap::<BlockKey, &FluidBlock>::default();
        let mut lava = FxHashMap::<BlockKey, &FluidBlock>::default();
        let prefer = |candidate: BlockKey, current: BlockKey| {
            candidate.y > current.y
                || (candidate.y == current.y && (candidate.x, candidate.z) < (current.x, current.z))
        };
        for blocks in self.block_chunks.values() {
            for block in &blocks.opaque_blocks {
                opaque
                    .entry(coarse_key(block.key))
                    .and_modify(|current| {
                        if prefer(block.key, current.key) {
                            *current = block;
                        }
                    })
                    .or_insert(block);
            }
            for block in &blocks.glass_blocks {
                glass
                    .entry(coarse_key(block.key))
                    .and_modify(|current| {
                        if prefer(block.key, current.key) {
                            *current = block;
                        }
                    })
                    .or_insert(block);
            }
            for block in &blocks.water_blocks {
                water
                    .entry(coarse_key(block.key))
                    .and_modify(|current| {
                        if prefer(block.key, current.key) {
                            *current = block;
                        }
                    })
                    .or_insert(block);
            }
            for block in &blocks.lava_blocks {
                lava.entry(coarse_key(block.key))
                    .and_modify(|current| {
                        if prefer(block.key, current.key) {
                            *current = block;
                        }
                    })
                    .or_insert(block);
            }
        }
        assert!(
            self.boundary_chunks.is_empty() || scale == 4,
            "cached coarse neighbors require scale 4"
        );
        let mut boundary_opaque = FxHashSet::default();
        let mut boundary_glass = FxHashSet::default();
        let mut boundary_water = FxHashSet::default();
        let mut boundary_lava = FxHashSet::default();
        for boundary in self.boundary_chunks.values() {
            boundary_opaque.extend(boundary.coarse_opaque.iter().copied());
            boundary_glass.extend(boundary.coarse_glass.iter().copied());
            boundary_water.extend(boundary.coarse_water.iter().copied());
            boundary_water.extend(boundary.waterlogged_water.iter().copied());
            boundary_lava.extend(boundary.coarse_lava.iter().copied());
            boundary_lava.extend(boundary.waterlogged_lava.iter().copied());
        }
        let scaled_face = |key: BlockKey, face: FaceDefinition, color, material, pass| {
            let base = BlockKey {
                x: key.x * scale,
                y: key.y * scale,
                z: key.z * scale,
            };
            let mut output = stream_cube_face(base, face, color, material, pass);
            for corner in &mut output.corners {
                for axis in 0..3 {
                    let origin = f64::from([base.x, base.y, base.z][axis]);
                    corner[axis] = origin + (corner[axis] - origin) * f64::from(scale);
                }
            }
            output
        };
        let mut columns = FxHashMap::<(i32, i32), Vec<BlockKey>>::default();
        for key in opaque
            .keys()
            .chain(glass.keys())
            .chain(water.keys())
            .chain(lava.keys())
        {
            columns
                .entry((key.x.div_euclid(16 / scale), key.z.div_euclid(16 / scale)))
                .or_default()
                .push(*key);
        }
        for keys in columns.values_mut() {
            keys.sort_unstable_by_key(|key| (key.x, key.y, key.z));
            keys.dedup();
        }
        targets
            .par_iter()
            .filter_map(|pos| {
                let keys = columns.get(&(pos.x, pos.z))?;
                let mut faces = Vec::new();
                for &key in keys {
                    if let Some(block) = opaque.get(&key) {
                        for face in FACE_DEFINITIONS {
                            let neighbor = key.neighbor(face);
                            if opaque.contains_key(&neighbor) || boundary_opaque.contains(&neighbor)
                            {
                                continue;
                            }
                            faces.push(scaled_face(
                                key,
                                face,
                                block.colors.color_from_normal(face.normal),
                                face_material_name(block.material.clone(), face.normal),
                                StreamPass::Opaque,
                            ));
                        }
                        continue;
                    }
                    if let Some(block) = glass.get(&key) {
                        for face in FACE_DEFINITIONS {
                            let neighbor = key.neighbor(face);
                            if opaque.contains_key(&neighbor)
                                || boundary_opaque.contains(&neighbor)
                                || glass.contains_key(&neighbor)
                                || boundary_glass.contains(&neighbor)
                            {
                                continue;
                            }
                            faces.push(scaled_face(
                                key,
                                face,
                                block.colors.color_from_normal(face.normal),
                                face_material_name(block.material.clone(), face.normal),
                                StreamPass::Glass,
                            ));
                        }
                        continue;
                    }
                    for (cells, boundary_cells, pass) in [
                        (&water, &boundary_water, StreamPass::Water),
                        (&lava, &boundary_lava, StreamPass::Lava),
                    ] {
                        if let Some(block) = cells.get(&key) {
                            for face in FACE_DEFINITIONS {
                                let neighbor = key.neighbor(face);
                                if opaque.contains_key(&neighbor)
                                    || boundary_opaque.contains(&neighbor)
                                    || glass.contains_key(&neighbor)
                                    || boundary_glass.contains(&neighbor)
                                    || cells.contains_key(&neighbor)
                                    || boundary_cells.contains(&neighbor)
                                {
                                    continue;
                                }
                                faces.push(scaled_face(
                                    key,
                                    face,
                                    block.color,
                                    fluid_material(block, face.normal),
                                    pass,
                                ));
                            }
                            break;
                        }
                    }
                }
                (!faces.is_empty()).then_some(ChunkFaces { pos: *pos, faces })
            })
            .collect()
    }
}
