//! Worker-owned light solves use one-chunk halo and retain only center samples plus one cell.
use super::*;
use bedrock_light::{LightCell, LightVolume};
mod mesh;
mod sources;

pub(super) struct ChunkLighting {
    pub(super) sources: Arc<[super::super::types::World3dLocalLight]>,
    inputs: [Option<Weak<World3dChunkProbe>>; 9],
    pending: [bool; 9],
    origin: [i32; 3],
    size: [u32; 3],
    levels: Box<[u8]>,
    pub(super) ambient: f32,
    has_sky: bool,
}

/// Decoded light input for one immutable column. Neighboring center columns
/// share palette work. Air above and below stored sections is implicit.
#[derive(Clone)]
pub(super) struct CachedLightColumn {
    probe: Weak<World3dChunkProbe>,
    min_y: i32,
    height: u32,
    cells: Arc<[LightCell]>,
}

// The worker owns cache updates. Solvers only borrow immutable decoded
// columns, and allocate the full halo inside the bounded parallel stage.
struct LightJob {
    pos: ChunkPos,
    min_y: i32,
    height: u32,
    probe: Arc<World3dChunkProbe>,
    inputs: [Option<Weak<World3dChunkProbe>>; 9],
    pending: [bool; 9],
    columns: [Option<CachedLightColumn>; 9],
}

impl LightJob {
    fn solve(
        self,
        models: &bedrock_block_model::BlockModelRepository,
        resolver: &ObjTextureResolver,
        vibrant: bool,
    ) -> Result<Arc<ChunkLighting>, String> {
        let Self { pos, min_y, height, .. } = self;
        let size = [48, height, 48];
        let origin = [pos.x * 16 - 16, min_y, pos.z * 16 - 16];
        let mut cells = vec![LightCell::OPAQUE; (48 * height * 48) as usize];
        for (index, column) in self.columns.iter().enumerate() {
            if let Some(column) = column {
                copy_light_column(column, &mut cells, min_y, height as usize, index % 3, index / 3);
            }
        }
        let has_sky = pos.dimension == Dimension::Overworld;
        let sources = if vibrant {
            sources::collect(models, resolver, &self.probe, &cells, min_y, height)
        } else {
            Arc::from([])
        };
        let solved = LightVolume::solve(size, &cells, has_sky).map_err(|e| e.to_string())?;
        let levels = center_levels(solved.levels(), height, self.pending);
        Ok(Arc::new(ChunkLighting {
            sources,
            inputs: self.inputs,
            pending: self.pending,
            origin: [origin[0] + 15, min_y, origin[2] + 15],
            size: [18, height, 18],
            levels: levels.into_boxed_slice(),
            ambient: match pos.dimension {
                Dimension::Nether => 0.25,
                Dimension::End => 0.15,
                _ => 0.05,
            },
            has_sky,
        }))
    }
}

fn center_levels(samples: &[u8], height: u32, pending: [bool; 9]) -> Vec<u8> {
    let mut levels = Vec::with_capacity((18 * height * 18) as usize);
    // No sky may leak through an unread cave wall. Extend the nearest
    // solved value for interpolation only, until the neighbor is known.
    // Confirmed world edges and real neighbors use their exact samples.
    let h = height as usize;
    for z in 15usize..33 {
        let group = z / 16 * 3;
        let offset = |x: usize| {
            let (sx, sz) = if pending[group + x / 16] {
                (x.clamp(16, 31), z.clamp(16, 31))
            } else {
                (x, z)
            };
            sz * h * 48 + sx
        };
        let (left, middle, right) = (offset(15), offset(16), offset(32));
        for y in 0..h {
            let row = y * 48;
            levels.push(samples[left + row]);
            levels.extend_from_slice(&samples[middle + row..middle + row + 16]);
            levels.push(samples[right + row]);
        }
    }
    levels
}

impl Worker {
    pub(super) fn build_light_fields(
        &mut self,
        targets: &[ChunkPos],
    ) -> HashMap<ChunkPos, Result<Arc<ChunkLighting>, String>> {
        if !self.lighting.is_lit() {
            return HashMap::new();
        }
        let mut fields = HashMap::with_capacity(targets.len());
        let mut pending = Vec::new();
        for &pos in targets {
            match self.prepare_light_job(pos) {
                Ok(Some(job)) => pending.push(job),
                Ok(None) => { fields.insert(pos, Ok(self.light_fields[&pos].clone())); }
                Err(error) => { fields.insert(pos, Err(error)); }
            }
        }
        let vibrant = self.lighting == super::super::rendering::LightingMode::VibrantPreview;
        let models = self.models.as_ref();
        let resolver = self.resolver.as_ref();
        let solve = |job: LightJob| (job.pos, job.solve(models, resolver, vibrant));
        if pending.len() < 2 {
            fields.extend(pending.into_iter().map(solve));
        } else {
            let min_len = pending.len().div_ceil(rayon::current_num_threads().min(4));
            fields.extend(pending.into_par_iter().with_min_len(min_len).map(solve).collect::<Vec<_>>());
        }
        fields
    }

    fn prepare_light_job(&mut self, pos: ChunkPos) -> Result<Option<LightJob>, String> {
        let neighbor = |i: usize| ChunkPos {
            x: pos.x + (i % 3) as i32 - 1,
            z: pos.z + (i / 3) as i32 - 1,
            dimension: pos.dimension,
        };
        let probes: [Option<Arc<World3dChunkProbe>>; 9] =
            std::array::from_fn(|i| self.light_probe_arc(neighbor(i)).cloned());
        let pending = std::array::from_fn(|i| {
            probes[i].is_none() && (!self.missing.contains(&neighbor(i))
                || self.partial_columns.contains_key(&neighbor(i)))
        });
        let inputs = std::array::from_fn(|i| probes[i].as_ref().map(Arc::downgrade));
        if let Some(old) = self.light_fields.get(&pos)
            && old.pending == pending
            && inputs.iter().zip(&old.inputs).all(|(a, b)| match (a, b) {
                (Some(a), Some(b)) => Weak::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            })
        {
            return Ok(None);
        }
        let probe = probes[4]
            .as_ref()
            .ok_or_else(|| "光照计算缺少目标区块".to_string())?;
        let version = if probe.min_y < 0 {
            ChunkVersion::New
        } else {
            ChunkVersion::Old
        };
        let bounds = pos.y_range(version);
        let columns = std::array::from_fn(|i| {
            Some(self.cached_light_column(neighbor(i), probes[i].as_ref()?, bounds))
        });
        let (min_y, height) = light_range(&columns, bounds);
        Ok(Some(LightJob {
            pos, min_y, height, probe: probe.clone(), inputs, pending, columns,
        }))
    }

    fn cached_light_column(
        &mut self,
        pos: ChunkPos,
        probe: &Arc<World3dChunkProbe>,
        bounds: (i32, i32),
    ) -> CachedLightColumn {
        if let Some(cached) = self.light_columns.get(&pos)
            && Weak::ptr_eq(&cached.probe, &Arc::downgrade(probe))
        {
            return cached.clone();
        }
        let (min_y, height) = match (
            probe.subchunks.first_key_value(),
            probe.subchunks.last_key_value(),
        ) {
            (Some((&lo, _)), Some((&hi, _))) => {
                let min = (i32::from(lo) * 16).max(bounds.0);
                let max = (i32::from(hi) * 16 + 15).min(bounds.1);
                (min, (max - min + 1).max(0) as u32)
            }
            _ => (bounds.0, 0),
        };
        let mut cells = vec![LightCell::AIR; 16 * height as usize * 16];
        if height != 0 {
            write_probe_cells(&self.models, probe, &mut cells, [0, min_y, 0], 16);
        }
        let column = CachedLightColumn {
            probe: Arc::downgrade(probe),
            min_y,
            height,
            cells: cells.into(),
        };
        self.light_columns.insert(pos, column.clone());
        column
    }

    fn light_probe_arc(&self, pos: ChunkPos) -> Option<&Arc<World3dChunkProbe>> {
        self.probe_stash
            .get(&pos)
            .map(|entry| &entry.0)
            .or_else(|| self.cache.get(&pos).map(|chunk| &chunk.probe))
    }
}

/// Copy a predecoded 16xH light column into a 48xH neighbor halo. Rows are
/// contiguous so the hot path is memcpy rather than palette/BlockState lookups.
// Skylight reaches the first occupied row unattenuated. All other light
// loses at least one level per step, so an extra section covers propagation
// through adjacent air as well as samples one cell outside the mesh.
fn light_range(columns: &[Option<CachedLightColumn>; 9], bounds: (i32, i32)) -> (i32, u32) {
    let (mut lo, mut hi) = (bounds.1, bounds.0);
    for column in columns.iter().flatten().filter(|c| c.height != 0) {
        lo = lo.min(column.min_y);
        hi = hi.max(column.min_y + column.height as i32 - 1);
    }
    if lo > hi {
        return (bounds.0, 1);
    }
    let min = (lo - 16).max(bounds.0);
    let max = (hi + 16).min(bounds.1);
    (min, (max - min + 1) as u32)
}

fn copy_light_column(
    column: &CachedLightColumn,
    destination: &mut [LightCell],
    min_y: i32,
    height: usize,
    dx: usize,
    dz: usize,
) {
    let rows = column.height as usize;
    let start = if rows == 0 {
        0
    } else {
        (column.min_y - min_y) as usize
    };
    for z in 0..16 {
        let base = (dz * 16 + z) * height * 48 + dx * 16;
        for y in 0..height {
            let dst = base + y * 48;
            if (start..start + rows).contains(&y) {
                let src = (z * rows + y - start) * 16;
                destination[dst..dst + 16].copy_from_slice(&column.cells[src..src + 16]);
            } else {
                destination[dst..dst + 16].fill(LightCell::AIR);
            }
        }
    }
}

fn write_probe_cells(
    models: &bedrock_block_model::BlockModelRepository,
    probe: &World3dChunkProbe,
    cells: &mut [LightCell],
    origin: [i32; 3],
    stride: usize,
) {
    let [ox, min_y, oz] = origin;
    let height = cells.len() / (stride * stride);
    let max_y = min_y + height as i32 - 1;
    let (ox, oz) = (ox as usize, oz as usize);
    for z in oz..oz + 16 {
        for y in 0..height {
            let begin = (z * height + y) * stride + ox;
            cells[begin..begin + 16].fill(LightCell::AIR);
        }
    }
    for (&sub_y, entry) in &probe.subchunks {
        let palettes = match &entry.subchunk.format {
            SubChunkFormat::Paletted { storages, .. } => storages
                .iter()
                .map(|storage| {
                    let properties = storage
                        .states
                        .iter()
                        .map(|state| {
                            models.light_properties(
                                &bedrock_block_model::BlockStateQuery::from_world_state(state),
                            )
                        })
                        .collect::<Vec<_>>();
                    (storage.scan(), properties)
                })
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        for i in 0..4096u16 {
            let (x, y, z) = ((i % 16) as u8, (i / 16 % 16) as u8, (i / 256) as u8);
            let world_y = i32::from(sub_y) * 16 + i32::from(y);
            if !(min_y..=max_y).contains(&world_y) {
                continue;
            }
            let mut emission = 0;
            let mut dampening = 0;
            if palettes.is_empty() {
                dampening = if entry.subchunk.legacy_block_id_at(x, y, z) == Some(0) {
                    0
                } else {
                    15
                };
            } else {
                for (storage, palette) in &palettes {
                    if let Some(p) = storage
                        .index_at(x, y, z)
                        .and_then(|i| palette.get(usize::from(i)))
                    {
                        emission = emission.max(p.emission);
                        dampening = dampening.max(p.dampening);
                    } else {
                        dampening = 15;
                    }
                }
            }
            let index = ((oz + usize::from(z)) * height + (world_y - min_y) as usize) * stride
                + ox
                + usize::from(x);
            cells[index] = LightCell::new(emission, dampening).unwrap_or(LightCell::OPAQUE);
        }
    }
}

impl ChunkLighting {
    pub(super) fn storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.levels.len()
            + std::mem::size_of_val(self.sources.as_ref())
    }

    pub(super) fn changed_bands(&self, previous: Option<&Self>) -> Vec<(i32, i32)> {
        let Some(old) = previous.filter(|old| old.origin == self.origin && old.size == self.size)
        else {
            return vec![(
                self.origin[1].div_euclid(64),
                (self.origin[1] + self.size[1] as i32 - 1).div_euclid(64),
            )];
        };
        if std::ptr::eq(self, old) {
            return Vec::new();
        }
        let mut min = i32::MAX;
        let mut max = i32::MIN;
        for (i, (&next, &previous)) in self.levels.iter().zip(old.levels.iter()).enumerate() {
            if next != previous {
                let y = self.origin[1] + (i as u32 / self.size[0] % self.size[1]) as i32;
                min = min.min(y);
                max = max.max(y);
            }
        }
        if min > max {
            Vec::new()
        } else {
            vec![(
                (min - 1).max(self.origin[1]).div_euclid(64),
                (max + 1)
                    .min(self.origin[1] + self.size[1] as i32 - 1)
                    .div_euclid(64),
            )]
        }
    }
    pub(super) fn packed_at(&self, p: [i32; 3]) -> u8 {
        let q = std::array::from_fn::<_, 3, _>(|a| i64::from(p[a]) - i64::from(self.origin[a]));
        if self.has_sky && q[1] >= i64::from(self.size[1]) {
            return 0xf0;
        }
        if (0..3).any(|a| q[a] < 0 || q[a] >= i64::from(self.size[a])) {
            return 0;
        }
        self.levels
            [((q[2] * i64::from(self.size[1]) + q[1]) * i64::from(self.size[0]) + q[0]) as usize]
    }

    pub(super) fn gpu_levels(
        &self,
        pos: ChunkPos,
        band: &bedrock_scene::stream::GpuCubeBand,
    ) -> Vec<u8> {
        (0..band.size[0] * band.size[1] * band.size[2])
            .map(|i| {
                self.packed_at([
                    pos.x * 16 + band.origin.x as i32 + (i % band.size[0]) as i32,
                    band.origin.y as i32 + (i / band.size[0] % band.size[1]) as i32,
                    pos.z * 16 + band.origin.z as i32 + (i / band.size[0] / band.size[1]) as i32,
                ])
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn field() -> ChunkLighting {
        ChunkLighting {
            sources: Arc::from([]),
            inputs: std::array::from_fn(|_| None),
            pending: [false; 9],
            origin: [-1, -64, -1],
            size: [18, 384, 18],
            levels: vec![0xf0; 18 * 384 * 18].into_boxed_slice(),
            ambient: 0.05,
            has_sky: true,
        }
    }

    #[test]
    fn flat_models_have_an_interior_light_cell_on_every_axis() {
        let light = field();
        let plane = Mesh::plane(1., 1.).unwrap();
        for axis in 0..3 {
            let vertices = plane
                .vertices()
                .iter()
                .map(|vertex| {
                    let mut vertex = *vertex;
                    let p = vertex.position;
                    vertex.position = match axis {
                        0 => Vec3::new(p.y, p.x, p.z),
                        1 => p,
                        _ => Vec3::new(p.x, p.z, p.y),
                    };
                    vertex
                })
                .collect::<Vec<_>>();
            let mesh = plane.with_vertices(vertices).unwrap();
            let templates = mesh
                .vertices()
                .chunks_exact(4)
                .map(|quad| gpui_3d::VoxelFaceTemplate {
                    vertices: std::array::from_fn(|index| quad[index]),
                    material_slot: 0,
                    neighbour: [0, 1, 0],
                })
                .collect::<Vec<_>>();
            assert!(
                light.static_source_faces(templates).is_ok(),
                "flat axis {axis}"
            );
        }
    }
    #[test]
    fn sky_column_changes_invalidate_all_affected_height_bands() {
        let before = field();
        let mut after = field();
        for y in 0..=200 {
            after.levels[(7 * 384 + y) * 18 + 7] = 0;
        }
        assert_eq!(after.changed_bands(Some(&before)), vec![(-1, 2)]);
        assert!(before.changed_bands(Some(&before)).is_empty());
        let mut boundary = field();
        boundary.levels[(7 * 384 + 127) * 18 + 7] = 0;
        assert_eq!(boundary.changed_bands(Some(&before)), vec![(0, 1)]);
        assert_eq!(before.changed_bands(None), vec![(-1, 4)]);
    }

    #[test]
    fn cached_column_rows_match_full_halo_layout_at_negative_world_heights() {
        let height = 32usize;
        let source = (0..16 * height * 16)
            .map(|index| LightCell::new((index % 16) as u8, (index / 16 % 16) as u8).unwrap())
            .collect::<Vec<_>>();
        let column = CachedLightColumn {
            probe: Weak::new(), min_y: -32, height: height as u32, cells: source.clone().into(),
        };
        let mut halo = vec![LightCell::OPAQUE; 48 * height * 48];
        for dz in 0..3 {
            for dx in 0..3 {
                copy_light_column(&column, &mut halo, -32, height, dx, dz);
                for z in 0..16 {
                    for y in 0..height {
                        let a = ((dz * 16 + z) * height + y) * 48 + dx * 16;
                        let b = (z * height + y) * 16;
                        assert_eq!(&halo[a..a + 16], &source[b..b + 16]);
                    }
                }
            }
        }
    }

    #[test]
    fn pending_halo_extends_only_unread_edges_and_never_overwrites_diagonals() {
        let mut samples = vec![0; 48 * 48];
        for z in 16..32 {
            samples[z * 48 + 16..z * 48 + 32].fill(0xf0);
        }
        samples[15 * 48 + 15] = 0x72;
        let mut pending = [false; 9];
        pending[1] = true;
        pending[5] = true;
        let provisional = center_levels(&samples, 1, pending);
        assert_eq!(provisional[0], 0x72);
        assert_eq!(&provisional[1..17], &[0xf0; 16]);
        assert_eq!(provisional[18 + 17], 0xf0);
        assert_eq!(provisional[18], 0);
        assert_eq!(center_levels(&samples, 1, [false; 9])[1], 0);
        samples[15 * 48 + 16] = 0xb2;
        assert_eq!(center_levels(&samples, 1, [false; 9])[1], 0xb2);
    }

    #[test]
    fn compact_light_solve_matches_full_height_with_sky_and_border_emitters() {
        let mut source = vec![LightCell::AIR; 16 * 16 * 16];
        source[0..256].fill(LightCell::OPAQUE);
        source[16 * 15 + 15] = LightCell::new(15, 0).unwrap();
        source[16 * 16 * 8] = LightCell::new(13, 2).unwrap();
        let columns = std::array::from_fn(|i| {
            (i != 0).then(|| CachedLightColumn {
                probe: Weak::new(),
                min_y: if i == 3 { -16 } else { 0 },
                height: 16,
                cells: source.clone().into(),
            })
        });
        let (lo, height) = light_range(&columns, (-64, 319));
        assert_eq!((lo, height), (-32, 64));
        let solve = |min, h: usize, sky| {
            let mut cells = vec![LightCell::OPAQUE; 48 * h * 48];
            for (i, column) in columns.iter().enumerate() {
                if let Some(column) = column {
                    copy_light_column(column, &mut cells, min, h, i % 3, i / 3);
                }
            }
            LightVolume::solve([48, h as u32, 48], &cells, sky).unwrap()
        };
        for sky in [false, true] {
            let full = solve(-64, 384, sky);
            let compact = solve(lo, height as usize, sky);
            for z in 0..48 {
                let a = (z * 384 + (lo + 64) as usize) * 48;
                let b = z * height as usize * 48;
                let n = height as usize * 48;
                assert_eq!(&full.levels()[a..a + n], &compact.levels()[b..b + n]);
            }
        }
    }

    #[test]
    fn waterlogged_storage_preserves_solid_opacity_and_unknown_payloads_stay_dark() {
        use bedrock_world::{BlockPalette, BlockState};
        let storage = |name: &str| {
            BlockPalette::with_unpacked_indices(
                vec![BlockState {
                    name: name.into(),
                    states: BTreeMap::new(),
                    version: None,
                }],
                vec![0; 4096],
                None,
            )
        };
        let pos = ChunkPos {
            x: 0,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let mut probe = World3dChunkProbe {
            pos,
            min_y: 0,
            state_version: None,
            storage_bytes: 0,
            visibility: BTreeMap::new(),
            subchunks: BTreeMap::from([(
                0,
                super::super::super::types::ProbingSubChunk {
                    subchunk: bedrock_world::SubChunk {
                        y: 0,
                        format: SubChunkFormat::Paletted {
                            version: 9,
                            storages: vec![storage("minecraft:stone"), storage("minecraft:water")],
                        },
                    },
                    flags: vec![],
                },
            )]),
        };
        let models = bedrock_block_model::BlockModelRepository::new();
        let mut cells = vec![LightCell::OPAQUE; 48 * 16 * 48];
        write_probe_cells(&models, &probe, &mut cells, [16, 0, 16], 48);
        assert_eq!(
            LightVolume::solve([48, 16, 48], &cells, true)
                .unwrap()
                .packed_at([16, 15, 16]),
            Some(0)
        );
        if let SubChunkFormat::Paletted { storages, .. } =
            &mut probe.subchunks.get_mut(&0).unwrap().subchunk.format
        {
            storages[0] = storage("minecraft:air");
        }
        write_probe_cells(&models, &probe, &mut cells, [16, 0, 16], 48);
        assert_eq!(
            LightVolume::solve([48, 16, 48], &cells, true)
                .unwrap()
                .packed_at([16, 15, 16]),
            Some(13 << 4)
        );
        probe.subchunks.get_mut(&0).unwrap().subchunk.format = SubChunkFormat::Raw {
            version: None,
            bytes: Vec::new().into(),
        };
        write_probe_cells(&models, &probe, &mut cells, [16, 0, 16], 48);
        assert_eq!(cells[(16 * 16 + 15) * 48 + 16], LightCell::OPAQUE);
    }
}
