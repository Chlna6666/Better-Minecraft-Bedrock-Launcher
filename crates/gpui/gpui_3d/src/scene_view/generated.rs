//! Compute-generated face descriptors, retained templates and native draw arguments.
use super::{
    artifacts,
    gpu::{ArenaAllocation, MeshArena, MeshResources},
};
use crate::{Mesh, VoxelFaceTemplate, VoxelMeshSource};
use anyhow::{Context as _, anyhow};
use gfx_core::*;
use gpui::ExtensionDevice;
use std::{collections::HashMap, time::Instant};

#[cfg(all(test, any(target_os = "windows", target_os = "linux", target_os = "freebsd")))]
#[path = "generated_tests.rs"]
pub(super) mod tests;

#[cfg(all(test, target_os = "windows"))]
#[path = "generated_lighting_tests.rs"]
mod lighting_tests;

pub(super) struct GeneratedMesh {
    pub templates: BufferId,
    pub arguments: BufferId,
    pub template_allocation: Option<ArenaAllocation>,
    /// Absolute index of the first 112-byte header record in the shared page.
    pub template_base: u32,
    pub template_page_bytes: u64,
    /// Resident material-count buffer shared by other generated Sections.
    pub argument_allocation: Option<ArenaAllocation>,
    pub argument_base: u32,
    pub argument_page_bytes: u64,
}
pub(super) struct Shaders(pub [ShaderModuleId; 9]);
pub(super) fn create_shaders(
    device: &mut dyn ExtensionDevice,
    backend: BackendKind,
) -> gpui::Result<Shaders> {
    let mut shaders = Vec::new();
    for entry in [
        "cs_mesh",
        "cs_mesh_static_counts",
        "cs_mesh_static_emit",
        "cs_mesh_instance_counts",
        "cs_mesh_instance_scan",
        "cs_mesh_instance_emit",
        "cs_mesh_greedy_mask",
        "cs_mesh_rows",
        "cs_mesh_rows_grouped",
    ] {
        match create_shader(device, backend, entry) {
            Ok(shader) => shaders.push(shader),
            Err(error) => {
                for shader in shaders {
                    let _ = device.destroy_shader_module(shader);
                }
                return Err(error);
            }
        }
    }
    Ok(Shaders(
        shaders
            .try_into()
            .map_err(|_| anyhow!("missing meshing stage"))?,
    ))
}

pub(super) fn create_shader(
    device: &mut dyn ExtensionDevice,
    backend: BackendKind,
    entry: &str,
) -> gpui::Result<ShaderModuleId> {
    let artifact = match backend {
        #[cfg(target_os = "windows")]
        BackendKind::Dx11 => artifacts::scene_view_dx11_shader(entry),
        #[cfg(target_os = "windows")]
        BackendKind::Dx12 => artifacts::scene_view_dx12_shader(entry),
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android"))]
        BackendKind::Vulkan => artifacts::scene_view_vulkan_shader(entry),
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        BackendKind::OpenGl => artifacts::scene_view_opengl_shader(entry),
        #[cfg(target_os = "android")]
        BackendKind::OpenGl => artifacts::scene_view_opengl_es_shader(entry),
        _ => None,
    }
    .ok_or_else(|| anyhow!("GPU voxel meshing shader is unavailable"))?;
    Ok(device.create_shader_module(&ShaderModuleDescriptor {
        label: Some("voxel meshing".into()),
        binary: artifact.to_binary(ShaderStage::Compute, entry)?,
    })?)
}

/// Map a face material to its first matching part. Preserve the existing
/// fallback to part zero for malformed or missing material references.
fn material_part_lookup(source: &VoxelMeshSource) -> HashMap<u32, usize> {
    let mut lookup = HashMap::with_capacity(source.parts.len());
    for (index, part) in source.parts.iter().enumerate() {
        lookup.entry(part.material_slot()).or_insert(index);
    }
    lookup
}

// This decision is immutable for every instance of a model template. Doing
// it per rendered cell in WGSL repeatedly unpacked four 24-byte vertices.
// The high bit of face.info.z is free: the source's index capacity is bounded
// below 2^31. The low 31 bits retain the existing per-material output offset.
const GREEDY_FACE_BIT: u32 = 0x8000_0000;

fn canonical_greedy_face(face: &VoxelFaceTemplate) -> bool {
    let axis = match face.neighbour {
        [1 | -1, 0, 0] => 0usize,
        [0, 1 | -1, 0] => 1usize,
        [0, 0, 1 | -1] => 2usize,
        _ => return false,
    };
    let boundary = if face.neighbour[axis] > 0 { 1.0 } else { 0.0 };
    let mut low = [1.0f32; 3];
    let mut high = [0.0f32; 3];
    let mut uv_low = [1.0f32; 2];
    let mut uv_high = [0.0f32; 2];
    let packed_color = |v: &crate::Vertex| -> u32 {
        v.color
            .iter()
            .enumerate()
            .fold(0u32, |word, (index, value)| {
                word | (((value * 255.0).round() as u32) << (index * 8))
            })
    };
    let tint = packed_color(&face.vertices[0]);
    for v in &face.vertices {
        let pos = [v.position.x, v.position.y, v.position.z];
        let uv = [v.uv.x, v.uv.y];
        if packed_color(v) != tint {
            return false;
        }
        for i in 0..3 {
            if pos[i] != 0.0 && pos[i] != 1.0 {
                return false;
            }
            low[i] = low[i].min(pos[i]);
            high[i] = high[i].max(pos[i]);
        }
        for i in 0..2 {
            uv_low[i] = uv_low[i].min(uv[i]);
            uv_high[i] = uv_high[i].max(uv[i]);
        }
    }
    for i in 0..3 {
        if i == axis {
            if low[i] != boundary || high[i] != boundary {
                return false;
            }
        } else if low[i] != 0.0 || high[i] != 1.0 {
            return false;
        }
    }
    (0..2).all(|i| uv_low[i] == 0.0 && (uv_high[i] == 0.0 || (uv_high[i] - 1.0).abs() <= 0.00001))
}

/// A dense canonical cube grid may be processed one 16-cell face row at a
/// time. The row shader expects the six faces of each model in XYZ +/- order.
/// Reorder the *GPU encoded templates only*: CPU fallback and instance template
/// indices stay unchanged. Any duplicate/missing direction disables this path.
fn row_template_order(source: &VoxelMeshSource) -> Option<Vec<usize>> {
    if source.model_faces == 0 || source.model_faces % 6 != 0 {
        return None;
    }
    let mut order = Vec::with_capacity(source.templates.len());
    for group in source.templates[..source.model_faces].chunks_exact(6) {
        let mut slots = [None; 6];
        for (index, face) in group.iter().enumerate() {
            if !canonical_greedy_face(face) {
                return None;
            }
            let direction = match face.neighbour {
                [1, 0, 0] => 0,
                [-1, 0, 0] => 1,
                [0, 1, 0] => 2,
                [0, -1, 0] => 3,
                [0, 0, 1] => 4,
                [0, 0, -1] => 5,
                _ => return None,
            };
            if slots[direction].replace(order.len() + index).is_some() {
                return None;
            }
        }
        // Six distinct directions exactly fill the six slots.
        order.extend(slots.into_iter().flatten());
    }
    order.extend(source.model_faces..source.templates.len());
    Some(order)
}

/// Every work item owns one 16-cell row on one plane and one face direction;
/// the six directions share one Compute dispatch. u64 intermediates prevent
/// overflow for fused world3d sections; the caller falls back on large grids.
fn gpu_row_workgroups(size: [u32; 3], group_size: u32) -> Option<usize> {
    if group_size == 0 {
        return None;
    }
    let sx = u64::from(size[0].checked_sub(2)?);
    let sy = u64::from(size[1].checked_sub(2)?);
    let sz = u64::from(size[2].checked_sub(2)?);
    let x_tiles = sx.div_ceil(16);
    let z_tiles = sz.div_ceil(16);
    let nx = sx.checked_mul(sy)?.checked_mul(z_tiles)?;
    let ny = sy.checked_mul(sz)?.checked_mul(x_tiles)?;
    let nz = sz.checked_mul(sy)?.checked_mul(x_tiles)?;
    let rows = nx.checked_add(ny)?.checked_add(nz)?.checked_mul(2)?;
    let rows = u32::try_from(rows).ok()?;
    Some(usize::try_from(rows.div_ceil(group_size)).ok()?)
}

/// Use shared-memory material tickets only for fragmented canonical rows.
/// Dense solid Sections already emit very few rectangles, so bypassing the
/// workgroup hash/staging is cheaper. Part count limits hash-table occupancy.
fn prefer_grouped_row_reservation(source: &VoxelMeshSource, row_groups: Option<usize>) -> bool {
    row_groups.is_some()
        && (1..=64).contains(&source.parts.len())
        && source.exposed_cube_faces >= 512
        && source.exposed_cube_faces.saturating_mul(2) >= source.occupied_cube_cells
}

// Greedy faces have one packed tint and binary corner positions. Reuse
// corner 1's duplicate tint word for three corners and exact UV gradients.
// Non-binary UVs retain the original four-term shader calculation.
fn greedy_attributes(face: &VoxelFaceTemplate) -> u32 {
    let mut bits = 0u32;
    let mut gradients = [0i32; 4];
    let mut exact = true;
    for (i, vertex) in face.vertices.iter().enumerate() {
        let p = vertex.position;
        let xyz = p.x as u32 | ((p.y as u32) << 1) | ((p.z as u32) << 2);
        bits |= xyz << (3 * i);
        let u = if face.neighbour[0] != 0 { p.z } else { p.x };
        let v = if face.neighbour[1] != 0 { p.z } else { p.y };
        for (axis, uv) in [vertex.uv.x, vertex.uv.y].into_iter().enumerate() {
            exact &= uv == 0.0 || uv == 1.0;
            if uv == 1.0 {
                gradients[axis] += if u == 1.0 { 1 } else { -1 };
                gradients[axis + 2] += if v == 1.0 { 1 } else { -1 };
            }
        }
    }
    if exact {
        for (i, value) in gradients.into_iter().enumerate() {
            bits |= ((value + 4) as u32) << (12 + 4 * i);
        }
        bits |= 1 << 28;
    }
    bits
}

fn encode(source: &VoxelMeshSource) -> (Vec<u8>, Vec<u32>, bool, bool) {
    // Two 112-byte header records allow every generated Section to be
    // addressed by one GPU template-record index, without per-Mesh BindGroups.
    // Header 0 stores the original float origin as raw u32 words; header 1
    // stores the grid dimensions and the absolute lighting-word offset.
    let light_bytes = source.lighting.as_ref().map_or(0, |l| l.levels.len().next_multiple_of(4));
    let mut bytes = Vec::with_capacity(224 + source.templates.len() * 112 + light_bytes);
    for value in [
        source.origin.x,
        source.origin.y,
        source.origin.z,
        source.lighting.as_ref().map_or(0., |light| light.ambient),
    ] {
        bytes.extend(value.to_le_bytes());
    }
    bytes.resize(112, 0);
    for value in source.size.into_iter().chain([0]) {
        bytes.extend(value.to_le_bytes());
    }
    bytes.resize(224, 0);
    let mut static_counts = vec![0u32; source.parts.len()];
    // The previous per-template .position() scanned all material parts for
    // every face. Resolve each material slot once, independent of face count.
    let material_parts = material_part_lookup(source);
    let mut has_greedy_faces = false;
    let row_order = row_template_order(source);
    // No normalization for sources with repeated, missing or noncanonical
    // directions: they continue to use the existing per-voxel kernel.
    for index in 0..source.templates.len() {
        let source_index = row_order.as_ref().map_or(index, |order| order[index]);
        let face = &source.templates[source_index];
        let part = material_parts
            .get(&face.material_slot)
            .copied()
            .unwrap_or(0);
        let center = face.vertices.iter().map(|v| v.position.y).sum::<f32>() * 0.25;
        let address = if index < source.static_start {
            source.neighbour_delta(face) as u32
        } else if center < source.clip_y[0] || center >= source.clip_y[1] {
            u32::MAX
        } else {
            let slot = static_counts[part];
            static_counts[part] += 1;
            slot
        };
        let greedy_face = index < source.model_faces
            && (row_order.is_some() || canonical_greedy_face(face));
        has_greedy_faces |= greedy_face;
        let output_offset = source.parts[part].first_index() / 6;
        debug_assert_eq!(output_offset & GREEDY_FACE_BIT, 0);
        for value in [
            part as u32,
            address,
            output_offset | if greedy_face { GREEDY_FACE_BIT } else { 0 },
            center.to_bits(),
        ] {
            bytes.extend(value.to_le_bytes());
        }
        for (corner, vertex) in face.vertices.iter().enumerate() {
            for value in [vertex.position.x, vertex.position.y, vertex.position.z] {
                bytes.extend(value.to_le_bytes());
            }
            let color = vertex.color.iter().enumerate().fold(0u32, |word, (i, c)| {
                word | ((c * 255.0).round() as u32) << (8 * i)
            });
            let word = if greedy_face && corner == 1 {
                greedy_attributes(face)
            } else {
                color
            };
            bytes.extend(word.to_le_bytes());
            bytes.extend(vertex.uv.x.to_le_bytes());
            bytes.extend(vertex.uv.y.to_le_bytes());
        }
    }
    if let Some(light) = &source.lighting {
        let base = (bytes.len() / 4) as u32;
        bytes[124..128].copy_from_slice(&base.to_le_bytes());
        bytes.extend_from_slice(&light.levels);
        bytes.resize(bytes.len().div_ceil(4) * 4, 0);
    }
    (bytes, static_counts, has_greedy_faces, row_order.is_some())
}

#[cfg(test)]
mod row_meshing_algorithm_tests {
    use super::*;

    #[test]
    fn canonical_face_order_is_an_immutable_gpu_copy() {
        let source = crate::voxel_mesh::tests::source();
        let order = row_template_order(&source).expect("unit cube must be row-compatible");
        assert_eq!(order.len(), source.templates.len());
        for (encoded_index, source_index) in order[..6].iter().copied().enumerate() {
            let axis = match encoded_index / 2 {
                0 => [1, 0, 0],
                1 => [0, 1, 0],
                _ => [0, 0, 1],
            };
            let sign = if encoded_index % 2 == 0 { 1 } else { -1 };
            assert_eq!(
                source.templates[source_index].neighbour,
                axis.map(|v| v * sign)
            );
        }
        let (encoded, _, has_greedy, row_safe) = encode(&source);
        assert!(has_greedy && row_safe);
        assert!(encoded.len() >= 224 + 6 * 112);
    }

    #[test]
    fn packed_corners_preserve_winding_and_rotated_uv_gradients() {
        let source = crate::voxel_mesh::tests::source();
        for template in source.templates.iter() {
            let mut face = template.clone();
            for _ in 0..4 {
                let bits = greedy_attributes(&face);
                assert_ne!(bits & (1 << 28), 0);
                for (i, vertex) in face.vertices.iter().enumerate() {
                    let xyz = (bits >> (3 * i)) & 7;
                    assert_eq!(
                        vertex.position,
                        crate::Vec3::new((xyz & 1) as f32, ((xyz >> 1) & 1) as f32, (xyz >> 2) as f32)
                    );
                }
                for axis in 0..4 {
                    let expected = face.vertices.iter().map(|vertex| {
                        let p = vertex.position;
                        let tangent = match (axis < 2, face.neighbour) {
                            (true, [0, _, _]) => p.x,
                            (false, [_, 0, _]) => p.y,
                            _ => p.z,
                        };
                        let uv = if axis % 2 == 0 { vertex.uv.x } else { vertex.uv.y };
                        uv * (tangent - 0.5)
                    }).sum::<f32>();
                    let lane = (bits >> (12 + 4 * axis)) & 15;
                    assert_eq!(lane as f32 * 0.5 - 2.0, expected);
                }
                for vertex in &mut face.vertices {
                    let uv = vertex.uv;
                    vertex.uv.x = 1.0 - uv.y;
                    vertex.uv.y = uv.x;
                }
            }
            face.vertices[0].uv.x = 0.125;
            assert_eq!(greedy_attributes(&face) & (1 << 28), 0);
        }
    }

    #[test]
    fn row_dispatch_respects_3d_section_and_fusion_bounds() {
        assert_eq!(gpu_row_workgroups([18, 18, 18], 64), Some(24));
        assert_eq!(gpu_row_workgroups([18, 66, 18], 64), Some(96));
        assert_eq!(gpu_row_workgroups([34, 66, 34], 64), Some(384));
        assert_eq!(gpu_row_workgroups([18, 18, 18], 32), Some(48));
        assert_eq!(gpu_row_workgroups([18, 66, 18], 32), Some(192));
        assert_eq!(gpu_row_workgroups([34, 66, 34], 32), Some(768));
    }

    #[test]
    fn grouped_prefix_reservation_only_for_fragmented_row_meshes() {
        // 16^3 solid block: the original greedy row kernel already collapses
        // six surfaces to six rectangles; local aggregation would cost more.
        let size = [18u32; 3];
        let mut cells = vec![0u32; 18 * 18 * 18];
        for z in 1..17 {
            for y in 1..17 {
                for x in 1..17 {
                    cells[(z * 18 + y) * 18 + x] = 1;
                }
            }
        }
        let solid = crate::VoxelMeshSource::new(
            size,
            crate::Vec3::ZERO,
            cells.clone(),
            crate::voxel_mesh::tests::source().templates.to_vec(),
        )
        .unwrap()
        .with_greedy_visible_faces(true);
        assert!(!prefer_grouped_row_reservation(
            &solid,
            gpu_row_workgroups(size, 64)
        ));

        // Disjoint horizontal layers have many exposed faces, but no overlap
        // between adjacent layers. Grouped row material reservations can
        // amortize global atomic contention on this class of input.
        for z in 1..17 {
            for y in 1..17 {
                for x in 1..17 {
                    if y % 2 == 0 {
                        cells[(z * 18 + y) * 18 + x] = 0;
                    }
                }
            }
        }
        let layers = crate::VoxelMeshSource::new(
            size,
            crate::Vec3::ZERO,
            cells,
            crate::voxel_mesh::tests::source().templates.to_vec(),
        )
        .unwrap()
        .with_greedy_visible_faces(true);
        assert!(prefer_grouped_row_reservation(
            &layers,
            gpu_row_workgroups(size, 64)
        ));
        assert!(!prefer_grouped_row_reservation(&layers, None));

        // WGSL RowStageFace is 20 bytes. The 512 records + 128 triads +
        // existing 64-word instance scan fit under the portable 16-KiB limit.
        assert!(512 * 20 + 128 * 3 * 4 + 64 * 4 + 4 <= 16 * 1024);
    }
}

/// Section-scoped GPU resources prepared for one shared native compute batch.
/// The three meshing scratch/input buffers are released only AFTER the batch
/// dispatch completes. The immutable generated output/argument/template buffers
/// remain resident for subsequent frames.
struct PendingGenerated {
    buffers: Vec<BufferId>,
    bindings: Vec<ComputeBufferBinding>,
    stages: Vec<(usize, [u32; 3])>,
    generation: u64,
    // A generated section occupies an independently retired slice of a
    // page shared with other Section outputs. Legacy GPU tests use None.
    allocation: Option<ArenaAllocation>,
    template_allocation: Option<ArenaAllocation>,
    template_base: u32,
    template_page_bytes: u64,
    argument_allocation: Option<ArenaAllocation>,
    argument_base: u32,
    argument_page_bytes: u64,
    vertex_base: u32,
    vertex_binding_bytes: usize,
    /// Per-Section mesher input writes, deferred so one batch upload covers a
    /// whole streaming batch instead of one native submit per Section.
    staging: Vec<StagedBufferWrite>,
    /// Slots whose buffers belong to the batch scratch pool. The pool owner
    /// destroys them once after the batch dispatches; per-Section cleanup and
    /// post-dispatch scratch collection must skip them.
    shared_scratch: [bool; 6],
}

/// Owned staging write for one mesher input buffer.
struct StagedBufferWrite {
    descriptor: BufferWriteDescriptor,
    data: Vec<u8>,
}

impl PendingGenerated {
    fn into_resources(self) -> MeshResources {
        MeshResources {
            generation: self.generation,
            vertices: self.buffers[2],
            vertex_binding_bytes: self.vertex_binding_bytes,
            vertex_stride: 16,
            vertex_base: self.vertex_base,
            tangents: None,
            tangent_bytes: 0,
            indices: self.buffers[3],
            index_format: IndexFormat::Uint16,
            index_offset: 0,
            procedural_quads: true,
            allocation: self.allocation,
            generated: Some(GeneratedMesh {
                templates: self.buffers[1],
                arguments: self.buffers[3],
                template_allocation: self.template_allocation,
                template_base: self.template_base,
                template_page_bytes: self.template_page_bytes,
                argument_allocation: self.argument_allocation,
                argument_base: self.argument_base,
                argument_page_bytes: self.argument_page_bytes,
            }),
        }
    }
}

fn discard_pending_generated(
    device: &mut dyn ExtensionDevice,
    pending: Vec<PendingGenerated>,
    mut arena: Option<(&mut MeshArena, &mut MeshArena, &mut MeshArena)>,
) {
    for mesh in pending {
        for (slot, &buffer) in mesh.buffers.iter().enumerate() {
            // Shared mesher input pages belong to BatchScratch and are
            // destroyed exactly once by its owner, not by each Section.
            if !mesh.shared_scratch[slot]
                && (slot != 2 || mesh.allocation.is_none())
                && (slot != 1 || mesh.template_allocation.is_none())
                && (slot != 3 || mesh.argument_allocation.is_none())
            {
                let _ = device.destroy_buffer(buffer);
            }
        }
        if let Some((faces, templates, arguments)) = arena.as_mut() {
            if let Some(allocation) = mesh.argument_allocation {
                let _ = arguments.release(device, allocation);
            }
            if let Some(allocation) = mesh.template_allocation {
                let _ = templates.release(device, allocation);
            }
            if let Some(allocation) = mesh.allocation {
                let _ = faces.release(device, allocation);
            }
        }
    }
}

/// Allocate and upload only the changed Section's immutable compact source.
/// No Compute submission occurs here, allowing multiple independent Sections
/// to share one GPU command submission instead of one submission per mesh.
fn prepare_generated(
    device: &mut dyn ExtensionDevice,
    mesh: &Mesh,
    mut arena: Option<(&mut MeshArena, &mut MeshArena, &mut MeshArena, BackendKind)>,
    mut scratch: Option<&mut crate::scene_view::gpu::BatchScratch>,
) -> gpui::Result<PendingGenerated> {
    let source = mesh
        .gpu_voxels()
        .ok_or_else(|| anyhow!("missing voxel source"))?;
    let (mut templates, static_counts, has_greedy_faces, row_safe) = encode(source);
    let greedy = source.greedy_visible_faces && has_greedy_faces;
    // Pack straight into the final staging allocation. All shader offsets
    // are word indices, even for byte-packed classes and lighting.
    let jobs = source
        .instances
        .as_ref()
        .map_or(&[][..], |instances| instances.jobs.as_ref());
    let local_light = source.lighting.as_ref().filter(|l| greedy && !l.uniform);
    let class_words = source.instances.as_ref().map_or(0, |i| i.classes.storage_bytes().div_ceil(4));
    let grid_words = if source.model_faces == 0 { 0 } else { source.cells.len() };
    let mut words = Vec::with_capacity(
        grid_words + class_words + 2 * source.parts.len() + 8 * jobs.len()
            + local_light.map_or(0, |l| l.levels.len().div_ceil(4)),
    );
    if grid_words != 0 {
        words.extend(source.cells.iter().map(u32::to_le_bytes));
    }
    let class_offset = words.len() as u32;
    if let Some(instances) = &source.instances {
        instances.classes.encode(&mut words);
    }
    let ranges_offset = words.len() as u32;
    for part in &source.parts {
        let first = jobs.partition_point(|job| job.material < part.material_slot());
        let end = jobs.partition_point(|job| job.material <= part.material_slot());
        words.extend([first as u32, (end - first) as u32].map(u32::to_le_bytes));
    }
    let jobs_offset = words.len() as u32;
    for job in jobs {
        words.extend([
            job.position[0],
            job.position[1],
            job.position[2],
            job.height.to_bits(),
            job.first_face,
            job.face_count,
            job.material,
            job.occlusion_mask,
        ].map(u32::to_le_bytes));
    }
    let mut cells = words.into_flattened();
    // The compute binding views templates as 112-byte Face records, while
    // graphics reads packed light bytes from an absolute page offset. Keep
    // the transient, section-local light lookup in the cell scratch upload.
    if let Some(light) = local_light {
        let offset = u32::try_from(cells.len() / 4)?;
        templates[16..20].copy_from_slice(&offset.to_le_bytes());
        cells.extend_from_slice(&light.levels);
        cells.resize(cells.len().next_multiple_of(4), 0);
    }
    // A static-only Section has no cube cells or instance jobs. D3D12 and
    // Vulkan cannot portably create/bind a zero-byte storage buffer, yet the
    // shared mesher layout always declares binding 0. Keep a single inert
    // word to preserve the same 6-binding cross-backend pipeline.
    if cells.is_empty() {
        cells.extend_from_slice(&0u32.to_le_bytes());
    }
    let args = static_counts
        .into_iter()
        .flat_map(|count| [0u32, 1, 0, count])
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    // A 16-cell row owner replaces per-cell overlapping rectangle searches.
    // Only exact canonical six-face models are normalized into the row ABI.
    // Small or irregular sources continue using the proven original path.
    let interior_cells = source.size.iter().fold(1usize, |product, &extent| {
        product.saturating_mul((extent - 2) as usize)
    });
    // A row owner visits every interior position (including air) along its
    // direction. Sparse grids and surfaces with nearly all faces isolated
    // should keep the per-occupied-cell kernel; the 2D/3D benchmark confirms
    // that pre-scanning short, fragmented runs cannot amortize its cost.
    let row_groups = if greedy
        && row_safe
        && source.exposed_cube_faces >= 128
        && source.occupied_cube_cells.saturating_mul(4) >= interior_cells
        && source.exposed_cube_faces <= source.occupied_cube_cells.saturating_mul(3)
    {
        gpu_row_workgroups(source.size, 64)
    } else {
        None
    };
    // The shared-material reservation path uses 32 row owners, each emitting
    // at most 16 local descriptors into a 512-entry workgroup array. Its
    // 128-bin material table accepts at most 64 distinct parts, bounding
    // hash occupancy and ensuring progress without a global synchronization.
    //
    // Avoid running this extra local scan on solid terrain: greedy compression
    // already reduces a fully opaque section to a handful of rectangles, so
    // per-rectangle global atomics are cheaper there.
    let grouped_row = prefer_grouped_row_reservation(source, row_groups);
    let row_dispatch_groups = if grouped_row {
        gpu_row_workgroups(source.size, 32)
    } else {
        row_groups
    };
    // Evaluate AO and nonuniform light stencils once, never during each
    // overlapping row search. Direct runs only need geometry checks.
    let needs_mask = greedy
        && (local_light.is_some()
            || source.ambient_occlusion != 0
            || (row_groups.is_none()
                && source.exposed_cube_faces >= 128
                && source.exposed_cube_faces.saturating_mul(4)
                    >= source.occupied_cube_cells.saturating_mul(7)));
    // 0 = no merge; 1 = direct per-cell; 2 = cached per-cell;
    // 3 = direct row-run; 4 = cached row-run.
    let greedy_mode = if row_groups.is_some() {
        if needs_mask { 4.0 } else { 3.0 }
    } else if !greedy {
        0.0
    } else if needs_mask {
        2.0
    } else {
        1.0
    };
    let params = source
        .size
        .into_iter()
        .chain([source.static_start as u32])
        .flat_map(u32::to_le_bytes)
        .chain(
            [
                source.origin.x,
                source.origin.y,
                source.origin.z,
                greedy_mode,
            ]
            .into_iter()
            .flat_map(f32::to_le_bytes),
        )
        .chain(
            [
                source.clip_y[0],
                source.clip_y[1],
                f32::from_bits((source.templates.len() - source.static_start) as u32),
                f32::from_bits(source.ambient_occlusion),
            ]
            .into_iter()
            .flat_map(f32::to_le_bytes),
        )
        .chain(
            [
                jobs.len() as u32,
                ranges_offset,
                jobs_offset,
                class_offset
                    | if source
                        .instances
                        .as_ref()
                        .is_some_and(|instances| instances.classes.is_packed())
                    {
                        0x80000000
                    } else {
                        0
                    },
            ]
            .into_iter()
            .flat_map(u32::to_le_bytes),
        )
        .collect::<Vec<_>>();
    let output_bytes = source
        .capacity()
        .checked_mul(16)
        .ok_or_else(|| anyhow!("voxel capacity overflow"))?;
    // Keep instance prefix sums and per-cell greedy masks in disjoint ranges
    // of the same batch-scoped scratch buffer. Do not add a new bind group.
    let scratch_bytes = jobs
        .len()
        .max(1)
        .checked_add(if needs_mask { source.cells.len() } else { 0 })
        .and_then(|words| words.checked_mul(4))
        .ok_or_else(|| anyhow!("GPU greedy mask scratch capacity overflow"))?;
    let specs = [
        (cells.len(), BufferUsage::STORAGE | BufferUsage::COPY_DST),
        (
            templates.len(),
            BufferUsage::STORAGE | BufferUsage::COPY_DST,
        ),
        (
            output_bytes,
            BufferUsage::STORAGE | BufferUsage::STORAGE_WRITE,
        ),
        (
            args.len(),
            BufferUsage::STORAGE
                | BufferUsage::STORAGE_WRITE
                | BufferUsage::INDIRECT
                | BufferUsage::COPY_DST,
        ),
        (64, BufferUsage::UNIFORM | BufferUsage::COPY_DST),
        (
            scratch_bytes,
            BufferUsage::STORAGE | BufferUsage::STORAGE_WRITE,
        ),
    ];
    let mut buffers = Vec::new();
    // Slots served by the batch scratch pool are owned by the batch, not the
    // Section: cleanup and post-dispatch destruction must skip them.
    let mut shared_scratch = [false; 6];
    let mut scratch_offsets = [0u64; 6];
    let mut pooled_allocation = None;
    let mut template_allocation = None;
    let mut template_offset = 0u64;
    let mut template_base = 0u32;
    let mut template_page_bytes = templates.len() as u64;
    let mut argument_allocation = None;
    let mut argument_offset = 0u64;
    let mut argument_base = 0u32;
    let mut argument_page_bytes = args.len() as u64;
    let mut pooled_offset = 0u64;
    let mut pooled_capacity = output_bytes;
    let result = (|| {
        for (slot, (size, usage)) in specs.into_iter().enumerate() {
            if (slot == 1 || slot == 2 || slot == 3)
                && let Some((faces, templates, arguments, backend)) = arena.as_mut()
            {
                // Do not unify three distinct &mut MeshArena lifetimes in a
                // returned reference. Dispatch the allocation operation
                // itself; only its owned result crosses the match expression.
                let (allocation, buffer, offset, capacity) = match slot {
                    1 => templates.allocate(device, *backend, size as u64),
                    2 => faces.allocate(device, *backend, size as u64),
                    3 => arguments.allocate(device, *backend, size as u64),
                    _ => unreachable!(),
                }?;
                // Both immutable template inputs and generated face outputs
                // live in GPU-owner shared pages, but occupy disjoint slices.
                // Compute uses offset-qualified bindings while the shader
                // continues to address each Section relative to its slice.
                if slot == 1 {
                    template_allocation = Some(allocation);
                    template_offset = offset;
                    if offset % 112 != 0 {
                        return Err(anyhow!(
                            "template page offset violates 112-byte record alignment"
                        ));
                    }
                    template_base = u32::try_from(offset / 112)
                        .context("generated template index exceeds u32")?;
                    template_page_bytes = capacity;
                } else if slot == 2 {
                    pooled_allocation = Some(allocation);
                    pooled_offset = offset;
                    pooled_capacity = usize::try_from(capacity)
                        .context("generated face page exceeds host address space")?;
                    if offset / 16 >= 0x8000_0000 {
                        return Err(anyhow!("generated face pool exceeds vertex address range"));
                    }
                } else {
                    argument_allocation = Some(allocation);
                    argument_offset = offset;
                    if offset % 16 != 0 {
                        return Err(anyhow!(
                            "generated argument offset violates u32x4 record alignment"
                        ));
                    }
                    argument_base = u32::try_from(offset / 16)
                        .context("generated part-count address exceeds u32")?;
                    argument_page_bytes = capacity;
                }
                buffers.push(buffer);
            } else if slot != 1
                && slot != 2
                && slot != 3
                && let Some(scratch) = scratch.as_deref_mut()
            {
                let (buffer, offset) = match slot {
                    4 => scratch.params(device, size as u64)?,
                    5 => scratch.jobs(device, size as u64)?,
                    _ => scratch.cells(device, size as u64)?,
                };
                shared_scratch[slot] = true;
                scratch_offsets[slot] = offset;
                buffers.push(buffer);
            } else {
                buffers.push(device.create_buffer(&BufferDescriptor {
                    label: Some("GPU voxel meshing".into()),
                    size: size as u64,
                    usage,
                    memory_location: MemoryLocation::GpuOnly,
                })?);
            }
        }
        // Lighting words are addressed from the full page at render time,
        // not from a per-Section bound subrange. The mesher ignores this field.
        if source.lighting.is_some() {
            let local = u32::from_le_bytes(templates[124..128].try_into().unwrap());
            let page_offset = u32::try_from(template_offset / 4)
                .context("generated lighting offset exceeds u32")?;
            let absolute = page_offset
                .checked_add(local)
                .ok_or_else(|| anyhow!("generated lighting page address overflow"))?;
            templates[124..128].copy_from_slice(&absolute.to_le_bytes());
        }
        let staging = [(0, cells), (1, templates), (3, args), (4, params)]
            .map(|(slot, data)| StagedBufferWrite {
                descriptor: BufferWriteDescriptor {
                    buffer: buffers[slot],
                    offset: if shared_scratch[slot] {
                        scratch_offsets[slot]
                    } else {
                        match slot {
                            1 => template_offset,
                            3 => argument_offset,
                            _ => 0,
                        }
                    },
                },
                data,
            })
            .into_iter()
            .collect::<Vec<_>>();
        let bindings = specs
            .iter()
            .enumerate()
            .map(|(slot, (size, _))| ComputeBufferBinding {
                binding: slot as u32,
                buffer: BufferBinding {
                    buffer: buffers[slot],
                    offset: if shared_scratch[slot] {
                        scratch_offsets[slot]
                    } else {
                        match slot {
                            1 => template_offset,
                            2 => pooled_offset,
                            3 => argument_offset,
                            _ => 0,
                        }
                    },
                    size: *size as u64,
                    stride: None,
                },
                access: match slot {
                    2 | 3 | 5 => ComputeBufferAccess::ReadWrite,
                    4 => ComputeBufferAccess::Uniform,
                    _ => ComputeBufferAccess::ReadOnly,
                },
            })
            .collect::<Vec<_>>();
        let mut stages = Vec::new();
        if source.model_faces > 0 {
            // Per-cell and row-run paths are mutually exclusive for cube
            // faces. Static and instance emission keep their original stages.
            if needs_mask {
                stages.push((6, source.cells.len().div_ceil(64)));
            }
            if let Some(groups) = row_dispatch_groups {
                stages.push((if grouped_row { 8 } else { 7 }, groups));
            } else {
                stages.push((0, source.cells.len().div_ceil(64)));
            }
        }
        if source.templates.len() > source.static_start {
            stages.extend([
                (1, source.parts.len().div_ceil(64)),
                (
                    2,
                    (source.templates.len() - source.static_start).div_ceil(64),
                ),
            ]);
        }
        if !jobs.is_empty() {
            stages.extend([
                (3, jobs.len().div_ceil(64)),
                (4, source.parts.len()),
                (5, jobs.len().div_ceil(64)),
            ]);
        }
        let compute_caps = device.compute_capabilities();
        let stage_grids = stages
            .into_iter()
            // The shared ComputeDispatch contract rejects zero-sized grids.
            // Do not submit optional mesher stages without any work.
            .filter(|(_, count)| *count != 0)
            .map(|(stage, count)| {
                let count = u32::try_from(count).context("voxel dispatch overflow")?;
                Ok((stage, compute_caps.plan_linear_dispatch_2d(count)?))
            })
            .collect::<gpui::Result<Vec<_>>>()?;
        Ok::<_, anyhow::Error>((bindings, stage_grids, staging))
    })();
    let (bindings, stages, staging) = match result {
        Ok(prepared) => prepared,
        Err(error) => {
            for (slot, buffer) in buffers.into_iter().enumerate() {
                if !shared_scratch[slot]
                    && (slot != 2 || pooled_allocation.is_none())
                    && (slot != 1 || template_allocation.is_none())
                    && (slot != 3 || argument_allocation.is_none())
                {
                    let _ = device.destroy_buffer(buffer);
                }
            }
            if let Some((faces, templates, arguments, _)) = arena {
                if let Some(allocation) = argument_allocation {
                    let _ = arguments.release(device, allocation);
                }
                if let Some(allocation) = template_allocation {
                    let _ = templates.release(device, allocation);
                }
                if let Some(allocation) = pooled_allocation {
                    let _ = faces.release(device, allocation);
                }
            }
            return Err(error);
        }
    };
    Ok(PendingGenerated {
        buffers,
        bindings,
        stages,
        generation: mesh.generation(),
        vertex_base: (pooled_offset / 16) as u32,
        vertex_binding_bytes: pooled_capacity,
        staging,
        shared_scratch,
        allocation: pooled_allocation,
        template_allocation,
        template_base,
        template_page_bytes,
        argument_allocation,
        argument_base,
        argument_page_bytes,
    })
}

/// Prepare independent changed Sections, then submit all meshing stages through
/// the common cross-backend ordered ComputeDispatch API. Per-Section output
/// buffers remain stable and are not recreated for unchanged Scene snapshots.
#[cfg(test)]
pub(super) fn create_many(
    device: &mut dyn ExtensionDevice,
    meshes: &[&Mesh],
    shaders: &Shaders,
) -> gpui::Result<Vec<MeshResources>> {
    create_many_with_options(device, meshes, shaders, None, None, None, None, None)
}

/// Production GPU meshing suballocates output descriptors into shared writable
/// storage pages. Existing test helpers retain a standalone variant above.
pub(super) fn create_many_pooled(
    device: &mut dyn ExtensionDevice,
    meshes: &[&Mesh],
    shaders: &Shaders,
    arena: &mut MeshArena,
    template_arena: &mut MeshArena,
    argument_arena: &mut MeshArena,
    backend: BackendKind,
    batch_id: u64,
) -> gpui::Result<Vec<MeshResources>> {
    create_many_with_pools(
        device,
        meshes,
        shaders,
        arena,
        template_arena,
        argument_arena,
        backend,
        batch_id,
        None,
        None,
    )
}

/// Sidecar native-owner path. Reports the REAL submission IDs before any
/// later renderer error can discard prepared scene state. On backends without
/// a verified independent Compute queue, keeps the original ordered path.
pub(super) fn create_many_pooled_native(
    device: &mut dyn ExtensionDevice,
    meshes: &[&Mesh],
    shaders: &Shaders,
    arena: &mut MeshArena,
    template_arena: &mut MeshArena,
    argument_arena: &mut MeshArena,
    backend: BackendKind,
    batch_id: u64,
    accepted: &mut Vec<gfx_core::SubmissionId>,
    feedback: &mut super::queue_feedback::QueueFeedback,
) -> gpui::Result<Vec<MeshResources>> {
    create_many_with_pools(
        device,
        meshes,
        shaders,
        arena,
        template_arena,
        argument_arena,
        backend,
        batch_id,
        Some(accepted),
        Some(feedback),
    )
}

fn create_many_with_pools(
    device: &mut dyn ExtensionDevice,
    meshes: &[&Mesh],
    shaders: &Shaders,
    arena: &mut MeshArena,
    template_arena: &mut MeshArena,
    argument_arena: &mut MeshArena,
    backend: BackendKind,
    batch_id: u64,
    accepted: Option<&mut Vec<gfx_core::SubmissionId>>,
    feedback: Option<&mut super::queue_feedback::QueueFeedback>,
) -> gpui::Result<Vec<MeshResources>> {
    // One batch scratch pool serves every Section's cells/params/jobs input
    // buffers: three native buffer creations per batch instead of per Section.
    let mut scratch =
        crate::scene_view::gpu::BatchScratch::new(device.buffer_binding_limits(), backend);
    let profile = crate::gpu_submission_trace::enabled() && device.gpu_work_timestamps_supported();
    let result = create_many_with_options(
        device,
        meshes,
        shaders,
        Some((arena, template_arena, argument_arena, backend)),
        Some(&mut scratch),
        profile.then_some(batch_id),
        accepted,
        feedback,
    );
    match result {
        Ok(resources) => scratch
            .destroy(device)
            .map(|_| resources)
            .map_err(anyhow::Error::from),
        Err(error) => {
            let _ = scratch.destroy(device);
            Err(error)
        }
    }
}

/// Record GPU Resident suballocation uses on their exact physical queue
/// immediately before dispatch. The owner may fail before actual native
/// execution; do not quarantine an independent queue if its preflight
/// checkpoint or GPU wait was never accepted.
fn mark_generated_mesh_uses(
    faces: &mut MeshArena,
    templates: &mut MeshArena,
    arguments: &mut MeshArena,
    pending: &[PendingGenerated],
    queue: gfx_core::GpuQueueId,
) -> gfx_core::Result<()> {
    for mesh in pending {
        if let Some(allocation) = mesh.allocation {
            faces.mark_untracked_access_on_queue(
                allocation,
                gfx_core::GpuAccess::StorageWrite,
                queue,
            )?;
        }
        if let Some(allocation) = mesh.template_allocation {
            templates.mark_untracked_access_on_queue(
                allocation,
                gfx_core::GpuAccess::ReadBuffer,
                queue,
            )?;
        }
        if let Some(allocation) = mesh.argument_allocation {
            arguments.mark_untracked_access_on_queue(
                allocation,
                gfx_core::GpuAccess::StorageReadWrite,
                queue,
            )?;
        }
    }
    Ok(())
}

fn create_many_with_options(
    device: &mut dyn ExtensionDevice,
    meshes: &[&Mesh],
    shaders: &Shaders,
    mut arena: Option<(&mut MeshArena, &mut MeshArena, &mut MeshArena, BackendKind)>,
    mut scratch: Option<&mut crate::scene_view::gpu::BatchScratch>,
    batch_id: Option<u64>,
    mut accepted: Option<&mut Vec<gfx_core::SubmissionId>>,
    mut feedback: Option<&mut super::queue_feedback::QueueFeedback>,
) -> gpui::Result<Vec<MeshResources>> {
    if meshes.is_empty() {
        return Ok(Vec::new());
    }
    // The device chooses an actual native COMPUTE queue only when its
    // resource/command-list ABI is supported. Queue admission happens below
    // after workgroups are known: small batches stay on the ordered Graphics
    // path to avoid multiple semaphore/fence submissions per one-off Section.
    let available_native_queue = if accepted.is_some()
        && arena.as_ref().is_some_and(|(_, _, _, backend)| {
            matches!(backend, BackendKind::Vulkan | BackendKind::Dx12)
        }) {
        device.native_queue_for(gfx_core::GpuWorkStage::Compute)
    } else {
        None
    };

    // Trace only when explicitly enabled; no per-Section clock reads in the
    // hot path unless performance profiling was requested.
    let trace_started = super::renderer::trace_timings().then(Instant::now);
    let mut pending = Vec::with_capacity(meshes.len());
    for mesh in meshes {
        let pool = arena
            .as_mut()
            .map(|(faces, templates, arguments, backend)| {
                (&mut **faces, &mut **templates, &mut **arguments, *backend)
            });
        match prepare_generated(device, mesh, pool, scratch.as_deref_mut()) {
            Ok(mesh) => pending.push(mesh),
            Err(error) => {
                discard_pending_generated(
                    device,
                    pending,
                    arena.as_mut().map(|(faces, templates, arguments, _)| {
                        (&mut **faces, &mut **templates, &mut **arguments)
                    }),
                );
                return Err(error);
            }
        }
    }
    let prepare_ms = trace_started
        .map(|start| start.elapsed().as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    // One native upload submission covers every Section's mesher inputs;
    // per-Section write batches would each cost a full command submission.
    // Different input slots use distinct buffers. Submit each slot in
    // allocation order so adjacent writes share a destination transition.
    let mut staging_writes = (0..pending[0].staging.len())
        .flat_map(|slot| pending.iter().map(move |mesh| &mesh.staging[slot]))
        .map(|write| BufferWrite {
            descriptor: write.descriptor,
            data: &write.data,
        })
        .collect::<Vec<_>>();
    let mut contiguous = Vec::new();
    if arena.as_ref().is_some_and(|(_, _, _, backend)| *backend == BackendKind::Dx11) {
        super::uploads::coalesce_adjacent(&mut staging_writes, &mut contiguous);
    }
    if !staging_writes.is_empty() {
        // The native upload may still be using the shared resident template
        // and argument pages after the host buffer-write API returns.
        // Track the actual suballocation before dispatch, including a
        // partial-error path. The later primary-queue fence seals these Copy
        // writes; it does not imply GPU completion on return.
        if let Some((_, templates, arguments, _)) = arena.as_mut() {
            for mesh in &pending {
                if let Some(allocation) = mesh.template_allocation {
                    templates.mark_untracked_access(allocation, gfx_core::GpuAccess::CopyWrite)?;
                }
                if let Some(allocation) = mesh.argument_allocation {
                    arguments.mark_untracked_access(allocation, gfx_core::GpuAccess::CopyWrite)?;
                }
            }
        }
        let bytes = staging_writes
            .iter()
            .map(|write| write.data.len())
            .sum::<usize>();
        let started = crate::gpu_submission_trace::enabled().then(Instant::now);
        let upload_result = if let Some(batch_id) = batch_id {
            device.write_buffer_batch_profiled(
                &staging_writes,
                gfx_core::GpuTimestampTag {
                    batch_id,
                    stage: gfx_core::GpuTimestampStage::BufferUpload,
                },
            )
        } else {
            device.write_buffer_batch(&staging_writes)
        };
        if let Err(error) = upload_result {
            // A partial native upload cannot publish any Section as resident.
            // Release every prepared output and pooled allocation, then let
            // BatchScratch retire its shared buffers in the outer caller.
            drop(staging_writes);
            discard_pending_generated(
                device,
                pending,
                arena.as_mut().map(|(faces, templates, arguments, _)| {
                    (&mut **faces, &mut **templates, &mut **arguments)
                }),
            );
            return Err(error.into());
        }
        if let (Some(start), Some((_, _, _, backend))) = (started, arena.as_ref()) {
            let duration = start.elapsed();
            crate::gpu_submission_trace::observe(
                *backend,
                crate::gpu_submission_trace::Phase::GeneratedInputUpload,
                staging_writes.len(),
                bytes,
                duration,
            );
            // Include generated input staging in the budget's existing
            // GPU-owner buffer-write feedback; no extra driver call.
            crate::upload_feedback::observe_buffer_upload(
                *backend,
                bytes,
                staging_writes.len(),
                duration,
            );
            if let Some(batch_id) = batch_id {
                crate::upload_feedback::observe_tagged_upload(
                    *backend,
                    batch_id,
                    bytes,
                    staging_writes.len(),
                );
            }
        }
    }
    drop(staging_writes);
    for mesh in &mut pending {
        mesh.staging = Vec::new();
    }
    let mut dispatches = Vec::new();
    for mesh in &pending {
        for &(stage, workgroups) in &mesh.stages {
            dispatches.push(ComputeDispatch {
                shader: shaders.0[stage],
                bindings: &mesh.bindings,
                workgroups,
            });
        }
    }
    let dispatch_count = dispatches.len();
    let tracing_gpu_queue = crate::gpu_submission_trace::enabled();
    let hardware_timestamps = device.gpu_work_timestamps_supported();
    // Scan workgroups only on the hardware-queue candidate or diagnostics
    // path. No extra O(dispatches) pass for ordinary GL/DX11 rendering.
    let workgroups = if available_native_queue.is_some() || tracing_gpu_queue {
        dispatches.iter().fold(0u64, |total, dispatch| {
            total.saturating_add(
                dispatch
                    .workgroups
                    .iter()
                    .fold(1u64, |n, &count| n.saturating_mul(u64::from(count))),
            )
        })
    } else {
        0
    };
    // Native admission is per physical GPU owner and based on completed
    // hardware query pairs. At cold start, ordered work calibrates first;
    // native probes are bounded and never use a fixed Section/radius gate.
    let native_queue = available_native_queue.filter(|_| {
        feedback
            .as_deref_mut()
            .is_some_and(|model| model.admit_native(true, hardware_timestamps, workgroups))
    });
    let should_tag = if available_native_queue.is_none() {
        // No queue decision is possible: do not turn on permanent native
        // timestamp probes just because this SceneView owns a controller.
        // Preserve the existing explicitly requested debug trace.
        batch_id.is_some() && hardware_timestamps
    } else if let Some(model) = feedback.as_deref() {
        model.should_tag(hardware_timestamps)
    } else {
        batch_id.is_some() && hardware_timestamps
    };
    // A Scene publication may flush several distinct generated batches.
    // Give each GPU execution one unique hardware tag; don't correlate
    // multiple real command lists with the same publication ID.
    let compute_tag = should_tag.then(|| gfx_core::GpuTimestampTag {
        batch_id: if feedback.is_some() {
            crate::gpu_submission_trace::next_section_batch()
        } else {
            batch_id.unwrap_or_default()
        },
        stage: gfx_core::GpuTimestampStage::GeneratedMesh,
    });
    if tracing_gpu_queue {
        let rates = feedback.as_deref().map(|f| f.debug_summary());
        // Route opt-in GPU queue diagnostics through the host logging facade.
        log::info!(
            "gpui3d generated_mesh_queue publication_id={:?} sample_id={:?} native_queue={:?} workgroups={} dispatches={} meshes={} gpu_rates={:?} timing=completed_native_ticks_only",
            batch_id,
            compute_tag.map(|tag| tag.batch_id),
            native_queue,
            workgroups,
            dispatch_count,
            meshes.len(),
            rates,
        );
    }
    if dispatch_count != 0 && native_queue.is_none() {
        if let Some((faces, templates, arguments, _)) = arena.as_mut() {
            mark_generated_mesh_uses(
                faces,
                templates,
                arguments,
                &pending,
                gfx_core::GpuQueueId::PRIMARY,
            )?;
        }
    }
    let dispatch_started =
        (trace_started.is_some() || crate::gpu_submission_trace::enabled()).then(Instant::now);
    let submitted: anyhow::Result<()> = if dispatches.is_empty() {
        Ok(())
    } else if let Some(queue) = native_queue {
        (|| -> anyhow::Result<()> {
            // Signal AFTER all primary uploads, before any native Compute
            // commands. Report the accepted fence even on later failures.
            let checkpoint = device.checkpoint_gpu_queue(gfx_core::GpuQueueId::PRIMARY)?;
            if let Some(records) = accepted.as_deref_mut() {
                records.push(checkpoint);
            }
            if let Some((faces, templates, arguments, _)) = arena.as_mut() {
                for pool in [&mut **faces, &mut **templates, &mut **arguments] {
                    pool.register_native_primary_checkpoint(checkpoint)?;
                }
            }
            // Native backend queues a real device-side wait of the upload
            // checkpoint on precisely the selected Compute queue.
            let wait = device.enqueue_gpu_queue_wait(queue, checkpoint)?;
            // Preflight is complete. Mark potentially in-flight native work
            // immediately before Execute/queueSubmit, including partial error
            // paths where no reliable SubmissionId can be returned.
            if let Some((faces, templates, arguments, _)) = arena.as_mut() {
                mark_generated_mesh_uses(faces, templates, arguments, &pending, queue)?;
            }
            let compute_result = device.submit_compute(gfx_core::ComputeSubmit {
                queue,
                dispatches: &dispatches,
                timestamp_tag: compute_tag,
            });
            let compute = match compute_result {
                Ok(submission) => submission,
                Err(error) => {
                    if let Some(model) = feedback.as_deref_mut() {
                        model.native_failed();
                    }
                    // Do not silently resubmit on PRIMARY: the native error
                    // may have occurred after Execute/queueSubmit, with its
                    // allocations still conservatively marked in-flight.
                    return Err(error.into());
                }
            };
            if let Some(records) = accepted.as_deref_mut() {
                records.push(compute);
            }
            if let Some(model) = feedback.as_deref_mut() {
                // Record immediately after native acceptance: subsequent
                // Mesh Arena registration can fail without cancelling GPU
                // work or invalidating this physical producer fence.
                model.accepted(
                    compute_tag.map(|tag| tag.batch_id),
                    super::queue_feedback::ComputePath::Native,
                    workgroups,
                    Some(compute),
                );
            }
            // The physical GPU Page ranges have been conservatively marked
            // on the independent queue BEFORE native submission. Once
            // accepted, bind those declarations to its exact producer fence.
            let writes = pending
                .iter()
                .filter_map(|mesh| {
                    mesh.allocation
                        .map(|allocation| (allocation, gfx_core::GpuAccess::StorageWrite))
                })
                .collect::<Vec<_>>();
            let reads = pending
                .iter()
                .filter_map(|mesh| {
                    mesh.template_allocation
                        .map(|allocation| (allocation, gfx_core::GpuAccess::ReadBuffer))
                })
                .collect::<Vec<_>>();
            let arguments_used = pending
                .iter()
                .filter_map(|mesh| {
                    mesh.argument_allocation
                        .map(|allocation| (allocation, gfx_core::GpuAccess::StorageReadWrite))
                })
                .collect::<Vec<_>>();
            if let Some((faces, templates, arguments, _)) = arena.as_mut() {
                if !writes.is_empty() {
                    faces.register_native_compute_allocations(compute, queue, &writes, &[wait])?;
                }
                if !reads.is_empty() {
                    templates.register_native_compute_allocations(
                        compute,
                        queue,
                        &reads,
                        &[wait],
                    )?;
                }
                if !arguments_used.is_empty() {
                    arguments.register_native_compute_allocations(
                        compute,
                        queue,
                        &arguments_used,
                        &[wait],
                    )?;
                }
            }
            Ok(())
        })()
    } else {
        let result = if let Some(tag) = compute_tag {
            device.dispatch_compute_batch_profiled(&dispatches, tag)
        } else {
            device.dispatch_compute_batch(&dispatches)
        }
        .map_err(anyhow::Error::from);
        if result.is_ok() {
            if let Some(model) = feedback.as_deref_mut() {
                model.accepted(
                    compute_tag.map(|tag| tag.batch_id),
                    super::queue_feedback::ComputePath::Ordered,
                    workgroups,
                    None,
                );
            }
        }
        result
    };
    let dispatch_elapsed = dispatch_started
        .map(|start| start.elapsed())
        .unwrap_or_default();
    let dispatch_ms = dispatch_elapsed.as_secs_f64() * 1000.0;
    drop(dispatches);
    if submitted.is_ok() && dispatch_count != 0 {
        if let Some((_, _, _, backend)) = arena.as_ref() {
            crate::gpu_submission_trace::observe(
                *backend,
                crate::gpu_submission_trace::Phase::GeneratedComputeIssue,
                dispatch_count,
                meshes.len(),
                dispatch_elapsed,
            );
        }
    }
    if let Err(error) = submitted {
        discard_pending_generated(
            device,
            pending,
            arena.as_mut().map(|(faces, templates, arguments, _)| {
                (&mut **faces, &mut **templates, &mut **arguments)
            }),
        );
        return Err(error);
    }
    // All compute reads of the source buffers have been ordered ahead of
    // retiring their scratch allocations. Each Section retains only its
    // generated faces, template table and native draw argument buffer.
    let mut owned_scratch = Vec::new();
    for mesh in &pending {
        for slot in [0usize, 4, 5] {
            if !mesh.shared_scratch[slot] {
                owned_scratch.push(mesh.buffers[slot]);
            }
        }
    }
    if let Err(error) = device.destroy_buffer_batch(&owned_scratch) {
        discard_pending_generated(
            device,
            pending,
            arena.as_mut().map(|(faces, templates, arguments, _)| {
                (&mut **faces, &mut **templates, &mut **arguments)
            }),
        );
        return Err(error.into());
    }
    if let Some(started) = trace_started {
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        if total_ms >= 16.0 {
            log::info!(
                "gpui3d generated_batch backend={:?} meshes={} dispatches={} scratch_buffers={} prepare_ms={:.2} dispatch_ms={:.2} retire_ms={:.2} total_ms={:.2}",
                arena.as_ref().map(|(_, _, _, backend)| *backend),
                meshes.len(),
                dispatch_count,
                owned_scratch.len(),
                prepare_ms,
                dispatch_ms,
                (total_ms - prepare_ms - dispatch_ms).max(0.0),
                total_ms,
            );
        }
    }
    Ok(pending
        .into_iter()
        .map(PendingGenerated::into_resources)
        .collect())
}

#[cfg(test)]
pub(super) fn create(
    device: &mut dyn ExtensionDevice,
    mesh: &Mesh,
    shaders: &Shaders,
) -> gpui::Result<MeshResources> {
    create_many(device, &[mesh], shaders)?
        .pop()
        .ok_or_else(|| anyhow!("missing generated Section output"))
}

#[cfg(test)]
mod material_part_tests {
    use super::*;

    #[test]
    fn template_material_lookup_matches_original_first_part_semantics() {
        let mut source = crate::voxel_mesh::tests::source();
        let mut faces = source.templates.to_vec();
        faces[0].material_slot = 7;
        faces[1].material_slot = 3;
        faces[2].material_slot = 7;
        faces[3].material_slot = 99;
        // Rebuild the source via the public API so material parts are validated.
        source = VoxelMeshSource::new(source.size, source.origin, source.cells.to_vec(), faces)
            .expect("valid source");
        let lookup = material_part_lookup(&source);
        for face in source.templates.iter() {
            assert_eq!(
                lookup.get(&face.material_slot).copied().unwrap_or(0),
                source
                    .parts
                    .iter()
                    .position(|part| part.material_slot() == face.material_slot)
                    .unwrap_or(0),
            );
        }
        assert_eq!(lookup.get(&u32::MAX), None);
    }
}
