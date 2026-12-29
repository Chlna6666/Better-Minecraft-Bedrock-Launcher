//! Buffer-backed, current-camera Hi-Z with conservative opaque-volume rasterization.
use crate::{Aabb, Occluder, Vec3};
use gfx_core::*;
use gpui::ExtensionDevice;

pub(super) const WORDS: usize = 21_845;
const MAX_BOXES: usize = 512;

pub(super) struct HiZ {
    pub(super) depths: BufferId,
    boxes: BufferId,
    levels: BufferId,
    shaders: [Option<ShaderModuleId>; 5],
    // Selected from projected occluder coverage; Shader variants are compiled at build time.
    raster_threads: u32,
    compute_caps: ComputeCapabilities,
    count: usize,
    clear_pending: bool,
    selection_eye: Option<Vec3>,
    selection_forward: Option<Vec3>,
    selection_cutoff: Option<SelectionCutoff>,
    // Last successfully uploaded Hi-Z box header. Tracking the exact encoded
    // bytes avoids a tiny driver upload on otherwise unchanged camera samples.
    uploaded_header: Option<[u8; 16]>,
    words: usize,
    max_boxes: usize,
    shadow: bool,
}

impl HiZ {
    pub(super) fn has_occluders(&self) -> bool {
        self.count != 0
    }

    pub(super) fn create(
        device: &mut dyn ExtensionDevice,
        backend: BackendKind,
    ) -> gpui::Result<Self> {
        Self::create_mode(device, backend, false)
    }

    pub(super) fn create_shadow(
        device: &mut dyn ExtensionDevice,
        backend: BackendKind,
    ) -> gpui::Result<Self> {
        Self::create_mode(device, backend, true)
    }

    fn create_mode(
        device: &mut dyn ExtensionDevice,
        backend: BackendKind,
        shadow: bool,
    ) -> gpui::Result<Self> {
        // Workgroup size is a compiled shader property. Pick only precompiled
        // variants supported by this device, never the largest reported size.
        let compute_caps = device.compute_capabilities();
        let profiles = raster_profiles();
        // Clear/reduce still use 64 threads, regardless of raster variant.
        // Reject unsupported compute up front instead of creating invalid
        // shader modules. Raster variants are independently capability-gated.
        if !compute_caps.supports_kernel(ComputeKernelProfile::one_dimensional(64)) {
            return Err(anyhow::anyhow!("Hi-Z requires a 64-thread compute workgroup"));
        }
        let default_variant = compute_caps.select_precompiled_kernel(&profiles, 64)
            .ok_or_else(|| anyhow::anyhow!("no supported Hi-Z raster workgroup"))?;
        let words = if shadow { 512 * 512 } else { WORDS };
        let max_boxes = if shadow { 2048 } else { MAX_BOXES };
        let mut buffers = Vec::new();
        let mut shaders = Vec::new();
        let result = (|| {
            for (size, usage) in [
                (
                    words * 4,
                    BufferUsage::STORAGE | BufferUsage::STORAGE_WRITE | BufferUsage::COPY_DST,
                ),
                (
                    16 + max_boxes * 32,
                    BufferUsage::STORAGE | BufferUsage::COPY_DST,
                ),
                (5 * 256, BufferUsage::UNIFORM | BufferUsage::COPY_DST),
            ] {
                buffers.push(device.create_buffer(&BufferDescriptor {
                    label: Some("gpui_3d Hi-Z".into()),
                    size: size as u64,
                    usage,
                    memory_location: super::gpu::buffer_memory_location(backend),
                })?);
            }
            for (index, entry) in [
                "cs_hiz_clear",
                if shadow { "cs_shadow_raster_32" } else { "cs_hiz_raster_32" },
                if shadow { "cs_shadow_raster_64" } else { "cs_hiz_raster_64" },
                if shadow { "cs_shadow_raster_128" } else { "cs_hiz_raster_128" },
                "cs_hiz_reduce",
            ].into_iter().enumerate() {
                let supported = match index {
                    0 | 4 => true, // fixed 64-thread kernels were validated above
                    raster => compute_caps.supports_kernel(profiles[raster - 1]),
                };
                shaders.push(if supported {
                    Some(super::generated::create_shader(device, backend, entry)?)
                } else {
                    None
                });
            }
            device.write_buffer(
                buffers[0],
                0,
                &vec![1.0f32.to_bits(); words]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect::<Vec<_>>(),
            )?;
            let mut levels = vec![0u8; 5 * 256];
            for level in 1..5 {
                levels[level * 256..level * 256 + 4].copy_from_slice(&(level as u32).to_le_bytes());
            }
            device.write_buffer(buffers[2], 0, &levels)?;
            Ok(())
        })();
        if let Err(error) = result {
            for shader in shaders.into_iter().flatten() {
                let _ = device.destroy_shader_module(shader);
            }
            for buffer in buffers {
                let _ = device.destroy_buffer(buffer);
            }
            return Err(error);
        }
        Ok(Self {
            depths: buffers[0],
            boxes: buffers[1],
            levels: buffers[2],
            shaders: shaders
                .try_into()
                .map_err(|_| anyhow::anyhow!("missing Hi-Z shaders"))?,
            count: 0,
            raster_threads: profiles[default_variant].invocations(),
            compute_caps,
            clear_pending: false,
            selection_eye: None,
            selection_forward: None,
            selection_cutoff: None,
            uploaded_header: None,
            words,
            max_boxes,
            shadow,
        })
    }

    pub(super) fn update<'a>(
        &mut self,
        device: &mut dyn ExtensionDevice,
        bounds: impl Iterator<Item = &'a Occluder>,
        eye: Vec3,
        forward: Vec3,
        changed: bool,
    ) -> gpui::Result<()> {
        self.upload_selection(device, eye, forward, changed, |limit| {
            select_occluders(
                bounds.filter(|b| {
                    b.faces & 63 != 0 && Aabb::new(b.bounds.min, b.bounds.max).is_some()
                }),
                eye,
                limit,
            )
        })
    }

    /// Compare both sides of a streamed edit against the last uploaded quotas.
    /// The anchor stays fixed until upload_selection refreshes the entire set.
    pub(super) fn affected(&self, prepared: &crate::PreparedScene, nodes: &[crate::NodeId]) -> bool {
        nodes.iter().any(|&id| {
            prepared.occluder_envelope(id).is_some_and(|(bounds, area)| {
                self.selection_cutoff.as_ref().is_none_or(|cutoff| cutoff.may_rank(bounds, area))
            })
        })
    }

    /// World-space proxies were already validated while preparing the scene.
    pub(super) fn update_prepared<'a>(
        &mut self,
        device: &mut dyn ExtensionDevice,
        groups: impl Iterator<Item = (&'a [Occluder], Aabb, f32)>,
        eye: Vec3,
        forward: Vec3,
        changed: bool,
    ) -> gpui::Result<()> {
        // Refresh directional coverage after a turn even at a fixed eye.
        // This is a budget heuristic only: depth is always rasterized with
        // the current projection. Anchor to the last successful selection.
        let direction = forward.normalized();
        let turned = self.selection_forward.zip(direction)
            .is_none_or(|(previous, next)| previous.dot(next) < 0.95);
        self.upload_selection(device, eye, forward, changed || turned, |limit| {
            select_hiz_occluders(groups, eye, limit)
        })
    }

    fn upload_selection<'a>(
        &mut self,
        device: &mut dyn ExtensionDevice,
        eye: Vec3,
        forward: Vec3,
        changed: bool,
        select: impl FnOnce(usize) -> Vec<ScoredOccluder<'a>>,
    ) -> gpui::Result<()> {
        if !changed
            && self
                .selection_eye
                .is_some_and(|previous| (previous - eye).length_squared() < 256.)
        {
            let header = encode_header(self.count, forward);
            if self.uploaded_header != Some(header) {
                device.write_buffer(self.boxes, 0, &header)?;
                self.uploaded_header = Some(header);
            }
            return Ok(());
        }
        let selected = select(self.max_boxes);
        let count = selected.len();
        let cutoff = SelectionCutoff::from_ranked(&selected, eye, self.max_boxes);
        // Estimate tile cost from occluder footprint, not just box count. Shadow
        // uses a 96-unit orthographic view; perspective Hi-Z uses distance to the
        // nearest point on the AABB as a conservative cost proxy. No GPU readback.
        let mut coverage_sum = 0.0_f32;
        for b in selected.iter().map(|entry| entry.occluder) {
            let extent = b.bounds.max - b.bounds.min;
            let span = extent.x.max(extent.y).max(extent.z).max(0.0);
            let denominator = if self.shadow {
                96.0_f32 * 96.0
            } else {
                (eye.max(b.bounds.min).min(b.bounds.max) - eye)
                    .length_squared().max(1.0)
            };
            coverage_sum += (span * span / denominator).min(1.0);
        }
        let desired = if count == 0 { 64 }
            else { choose_raster_threads(coverage_sum / count as f32) };
        let profiles = raster_profiles();
        let choice = self.compute_caps.select_precompiled_kernel(&profiles, desired)
            .ok_or_else(|| anyhow::anyhow!("Hi-Z raster variant exceeds device limits"))?;
        self.raster_threads = profiles[choice].invocations();
        let header = encode_header(count, forward);
        let mut bytes = header.to_vec();
        bytes.reserve(count * 32);
        for b in selected.into_iter().map(|entry| entry.occluder) {
            let bounds = b.bounds;
            for value in [
                bounds.min.x,
                bounds.min.y,
                bounds.min.z,
                0.,
                bounds.max.x,
                bounds.max.y,
                bounds.max.z,
            ] {
                bytes.extend(value.to_le_bytes());
            }
            bytes.extend(u32::from(b.faces & 63).to_le_bytes());
        }
        device.write_buffer(self.boxes, 0, &bytes)?;
        self.uploaded_header = Some(header);
        self.clear_pending |= self.count > 0;
        self.count = count;
        self.selection_eye = Some(eye);
        self.selection_forward = forward.normalized();
        self.selection_cutoff = cutoff;
        Ok(())
    }

    pub(super) fn dispatch(
        &mut self,
        device: &mut dyn ExtensionDevice,
        frame: BufferId,
    ) -> gpui::Result<()> {
        if self.count == 0 && !self.clear_pending {
            return Ok(());
        }
        let depth = binding(
            2,
            self.depths,
            0,
            self.words * 4,
            ComputeBufferAccess::ReadWrite,
        );
        let clear = [depth];
        let raster = [
            binding(
                0,
                frame,
                0,
                super::FRAME_PARAMS_STRIDE,
                ComputeBufferAccess::Uniform,
            ),
            binding(
                1,
                self.boxes,
                0,
                16 + self.count * 32,
                ComputeBufferAccess::ReadOnly,
            ),
            depth,
        ];
        // All four mip reduction bindings are tiny fixed-size arrays. Keep
        // them on the stack and submit their ordered stages as one batch.
        // Vulkan and D3D12 record one native command buffer with inter-stage
        // barriers; D3D11/OpenGL retain the ordered single-dispatch fallback.
        let reduction_bindings: [[ComputeBufferBinding; 2]; 4] =
            std::array::from_fn(|index| {
                let level = index + 1;
                [
                    depth,
                    binding(
                        3,
                        self.levels,
                        level * 256,
                        16,
                        ComputeBufferAccess::Uniform,
                    ),
                ]
            });
        let mut dispatches = Vec::with_capacity(if self.shadow { 2 } else { 6 });
        dispatches.push(ComputeDispatch {
            shader: self.shaders[0]
                .ok_or_else(|| anyhow::anyhow!("Hi-Z clear shader is unavailable"))?,
            bindings: &clear,
            workgroups: [(self.words as u32).div_ceil(64), 1, 1],
        });
        if self.count != 0 {
            dispatches.push(ComputeDispatch {
                shader: self.shaders[match self.raster_threads {
                    32 => 1, 128 => 3, _ => 2,
                }]
                .ok_or_else(|| anyhow::anyhow!("selected Hi-Z raster shader is unavailable"))?,
                bindings: &raster,
                workgroups: [(self.count * 6) as u32, 1, 1],
            });
            if !self.shadow {
                let reduce_shader = self.shaders[4]
                    .ok_or_else(|| anyhow::anyhow!("Hi-Z reduction shader is unavailable"))?;
                for (index, bindings) in reduction_bindings.iter().enumerate() {
                    let size = 128u32 >> (index + 1);
                    dispatches.push(ComputeDispatch {
                        shader: reduce_shader,
                        bindings,
                        workgroups: [(size * size).div_ceil(64), 1, 1],
                    });
                }
            }
        }
        // The last workgroup owns mip 4 through 7. Earlier levels need
        // device-wide ordering, supplied by the dispatch batch.
        super::culling::dispatch_profiled(device, &dispatches, gfx_core::GpuTimestampStage::Occlusion)?;
        self.clear_pending = false;
        Ok(())
    }

    pub(super) fn destroy(self, device: &mut dyn ExtensionDevice) -> gpui::Result<()> {
        for shader in self.shaders.into_iter().flatten() {
            device.destroy_shader_module(shader)?;
        }
        for buffer in [self.depths, self.boxes, self.levels] {
            device.destroy_buffer(buffer)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct ScoredOccluder<'a> {
    occluder: &'a Occluder,
    distance_sq: f32,
    coverage: f32,
}

struct SelectionCutoff {
    eye: Vec3,
    farthest_near: f32,
    least_coverage: f32,
}

impl SelectionCutoff {
    fn from_ranked(selected: &[ScoredOccluder<'_>], eye: Vec3, limit: usize) -> Option<Self> {
        if selected.len() != limit || limit < 2 {
            return None;
        }
        // A scene that fits exactly can take the unranked path. Its
        // zero coverage yields no safe rejection until a full ranking.
        let (near, covered) = selected.split_at((limit / 4).max(1));
        let least_coverage = covered.iter().map(|s| s.coverage).fold(f32::INFINITY, f32::min);
        (least_coverage > 0.0 && least_coverage.is_finite()).then(|| Self {
            eye,
            farthest_near: near.iter().map(|s| s.distance_sq).fold(0.0, f32::max),
            least_coverage,
        })
    }

    fn may_rank(&self, bounds: Aabb, max_face_area: f32) -> bool {
        let distance = distance_squared(bounds, self.eye);
        let coverage = max_face_area / (distance + 16.0);
        !(distance > self.farthest_near && coverage.is_finite() && coverage < self.least_coverage)
    }
}

#[derive(Clone, Copy)]
struct RankedOccluder<'a> {
    score: ScoredOccluder<'a>,
    ordinal: usize,
}

fn keep_ranked<T: Copy>(
    candidates: &mut Vec<T>,
    cutoff: &mut Option<T>,
    entry: T,
    count: usize,
    order: impl Fn(&T, &T) -> std::cmp::Ordering,
) {
    if cutoff.as_ref().is_some_and(|last| !order(&entry, last).is_lt()) {
        return;
    }
    candidates.push(entry);
    if candidates.len() == count * 2 {
        let (_, first_excluded, _) = candidates.select_nth_unstable_by(count, order);
        *cutoff = Some(*first_excluded);
        candidates.truncate(count);
    }
}

/// Keep the nearest quota and enough coverage winners to fill the remainder
/// after removing the nearest duplicates. Even a very large world needs
/// only a bounded scratch table. Scores and the two quotas match the full
/// selector. Input order breaks ties.
fn select_hiz_occluders<'a>(
    mut groups: impl Iterator<Item = (&'a [Occluder], Aabb, f32)>,
    eye: Vec3,
    limit: usize,
) -> Vec<ScoredOccluder<'a>> {
    if limit == 0 {
        return Vec::new();
    }
    let mut prefix: Vec<(&'a [Occluder], Aabb, f32)> = Vec::new();
    let mut prefix_count = 0;
    while prefix_count <= limit {
        let Some(group) = groups.next() else {
            return prefix
                .into_iter()
                .flat_map(|(proxies, _, _)| proxies)
                .map(|occluder| ScoredOccluder {
                    occluder,
                    distance_sq: 0.0,
                    coverage: 0.0,
                })
                .collect();
        };
        prefix_count += group.0.len();
        prefix.push(group);
    }
    let nearest_count = (limit / 4).max(1);
    let mut nearest = Vec::with_capacity(nearest_count * 2);
    let mut covered = Vec::with_capacity(limit * 2);
    let mut near_cutoff: Option<RankedOccluder<'a>> = None;
    let mut coverage_cutoff: Option<RankedOccluder<'a>> = None;
    let by_distance = |a: &RankedOccluder<'_>, b: &RankedOccluder<'_>| {
        a.score.distance_sq.total_cmp(&b.score.distance_sq).then(a.ordinal.cmp(&b.ordinal))
    };
    let by_coverage = |a: &RankedOccluder<'_>, b: &RankedOccluder<'_>| {
        b.score.coverage.total_cmp(&a.score.coverage).then(a.ordinal.cmp(&b.ordinal))
    };
    let mut ordinal = 0;
    for (proxies, envelope, max_face_area) in prefix.into_iter().chain(groups) {
        if proxies.len() > 1
            && let (Some(near), Some(coverage)) = (&near_cutoff, &coverage_cutoff)
        {
            // Every proxy is inside the envelope. Reject the entire group
            // only when neither quota can use any of its proxies. Strict
            // comparisons keep the original ordinal tie break.
            let min_distance = distance_squared(envelope, eye);
            let max_coverage = max_face_area / (min_distance + 16.0);
            if min_distance > near.score.distance_sq
                && max_coverage.is_finite()
                && max_coverage < coverage.score.coverage
            {
                ordinal += proxies.len();
                continue;
            }
        }
        for occluder in proxies {
            let distance_sq = distance_squared(occluder.bounds, eye);
            let entry = RankedOccluder {
                score: ScoredOccluder {
                    occluder,
                    distance_sq,
                    coverage: occluder_priority(occluder, distance_sq),
                },
                ordinal,
            };
            ordinal += 1;
            keep_ranked(&mut nearest, &mut near_cutoff, entry, nearest_count, by_distance);
            keep_ranked(&mut covered, &mut coverage_cutoff, entry, limit, by_coverage);
        }
    }
    if nearest.len() > nearest_count {
        nearest.select_nth_unstable_by(nearest_count, by_distance);
        nearest.truncate(nearest_count);
    }
    nearest.sort_unstable_by_key(|entry| entry.ordinal);
    covered.retain(|entry| nearest.binary_search_by_key(&entry.ordinal, |near| near.ordinal).is_err());
    let remaining = limit - nearest_count;
    if covered.len() > remaining {
        covered.select_nth_unstable_by(remaining, by_coverage);
        covered.truncate(remaining);
    }
    nearest.into_iter().chain(covered).map(|entry| entry.score).collect()
}

fn distance_squared(bounds: Aabb, eye: Vec3) -> f32 {
    (eye.max(bounds.min).min(bounds.max) - eye).length_squared()
}

/// Preserve a nearby occluder quota so the projected-area heuristic cannot
/// starve a close cave wall or narrow tunnel entrance in favor of distant
/// terrain. Fill the remaining budget with large certified surfaces. Both
/// selections are linear-time nth partitions; neither sorts the entire set.
fn select_occluders<'a>(
    bounds: impl Iterator<Item = &'a Occluder>,
    eye: Vec3,
    limit: usize,
) -> Vec<ScoredOccluder<'a>> {
    let mut bounds = bounds.peekable();
    let mut selected: Vec<_> = bounds
        .by_ref()
        .take(limit)
        .map(|occluder| ScoredOccluder {
            occluder,
            distance_sq: 0.0,
            coverage: 0.0,
        })
        .collect();
    if bounds.peek().is_none() {
        return selected;
    }
    // Small scenes need no ranking. For larger scenes, score the remaining
    // proxies as they arrive rather than revisiting the entire table.
    let score = |occluder: &'a Occluder| {
        let distance_sq = distance_squared(occluder.bounds, eye);
        ScoredOccluder {
            occluder,
            distance_sq,
            coverage: occluder_priority(occluder, distance_sq),
        }
    };
    for entry in &mut selected {
        *entry = score(entry.occluder);
    }
    selected.extend(bounds.map(score));
    let near = (limit / 4).max(1);
    selected.select_nth_unstable_by(near, |a, b| a.distance_sq.total_cmp(&b.distance_sq));
    let coverage_count = limit - near;
    if coverage_count > 0 {
        selected[near..].select_nth_unstable_by(coverage_count, |a, b| {
            b.coverage.total_cmp(&a.coverage)
        });
    }
    selected.truncate(limit);
    selected
}

/// Estimated projected coverage for the axis-aligned faces that are actually
/// certified opaque. Uses distance to the nearest point, avoiding center-distance
/// bias against wide planar walls. The stabilizer prevents tiny nearby patches
/// from crowding out all large roofs and cliff faces. This is a selection hint,
/// never a visibility test.
fn occluder_priority(occluder: &Occluder, distance_sq: f32) -> f32 {
    occluder.face_area() / (distance_sq + 16.0)
}

fn encode_header(count: usize, forward: Vec3) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..4].copy_from_slice(&(count as u32).to_le_bytes());
    for (dst, value) in bytes[4..]
        .chunks_exact_mut(4)
        .zip([forward.x, forward.y, forward.z])
    {
        dst.copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn binding(
    binding: u32,
    buffer: BufferId,
    offset: usize,
    size: usize,
    access: ComputeBufferAccess,
) -> ComputeBufferBinding {
    ComputeBufferBinding {
        binding,
        buffer: BufferBinding {
            buffer,
            offset: offset as u64,
            size: size as u64,
            stride: None,
        },
        access,
    }
}

// This is an inexpensive workload heuristic, not a claim of optimal hardware
// occupancy. The 32/64/128 variants stay below Vulkan's guaranteed minimum
// 128 invocations/workgroup; backend-specific wave widths are not yet exposed.
// Four aligned vec3 vertices, two uvec2 bounds and control words, rounded
// upward to 128 bytes to cover workgroup address-space layout padding.
fn raster_profiles() -> [ComputeKernelProfile; 3] {
    [32, 64, 128].map(|threads| ComputeKernelProfile {
        workgroup_size: [threads, 1, 1],
        shared_memory_bytes: 128,
    })
}

fn choose_raster_threads(mean_coverage: f32) -> u32 {
    if !mean_coverage.is_finite() { return 64; }
    if mean_coverage < 0.0025 { 32 }
    else if mean_coverage < 0.04 { 64 }
    else { 128 }
 }

#[cfg(test)]
mod occluder_selection_tests {
    use super::*;

    fn proxy(min: [f32; 3], max: [f32; 3], faces: u8) -> Occluder {
        Occluder {
            bounds: Aabb::new(
                Vec3::new(min[0], min[1], min[2]),
                Vec3::new(max[0], max[1], max[2]),
            ).unwrap(),
            faces,
        }
    }

    #[test]
    fn prioritizes_large_opaque_roofs_and_cliffs_over_nearby_tiny_faces() {
        let small = proxy([0., 0., 2.], [1., 1., 3.], 1 << 4);
        let roof = proxy([-8., 10., -8.], [8., 10., 8.], 1 << 3);
        let wall = proxy([8., -8., -8.], [8., 8., 8.], 1 << 1);
        assert!(occluder_priority(&roof, 100.) > occluder_priority(&small, 4.));
        assert!(occluder_priority(&wall, 64.) > occluder_priority(&small, 4.));
        // Face masks are authoritative: a Y plane without a Y face is
        // not a certified occluder, regardless of its AABB footprint.
        let no_y_face = proxy([-8., 10., -8.], [8., 10., 8.], 1 << 1);
        assert_eq!(occluder_priority(&no_y_face, 100.), 0.0);
    }

    #[test]
    fn selection_keeps_highest_coverage_without_sorting_every_occluder() {
        let eye = Vec3::ZERO;
        let mut proxies = (0..100)
            .map(|i| proxy([i as f32, 0., 1.], [i as f32 + 1., 1., 2.], 1 << 4))
            .collect::<Vec<_>>();
        let roof = proxy([-8., 10., -8.], [8., 10., 8.], 1 << 3);
        proxies.push(roof);
        let selected = select_occluders(proxies.iter(), eye, 8);
        assert_eq!(selected.len(), 8);
        assert!(selected.iter().any(|entry| entry.occluder.bounds == roof.bounds));
        // Retain at least the closest two proxies while using the other six
        // slots to cover larger structures.
        assert!(selected.iter().any(|entry| entry.occluder.bounds.min.x == 0.0));
        assert!(selected.iter().any(|entry| entry.occluder.bounds.min.x == 1.0));
    }

    fn summarize_group(proxies: &[Occluder]) -> (&[Occluder], Aabb, f32) {
        let mut envelope = proxies[0].bounds;
        let mut area = 0.0_f32;
        for proxy in proxies {
            envelope.min = envelope.min.min(proxy.bounds.min);
            envelope.max = envelope.max.max(proxy.bounds.max);
            area = area.max(proxy.face_area());
        }
        (proxies, envelope, area)
    }

    #[test]
    fn grouped_selection_preserves_rank_and_ties_across_camera_positions() {
        let proxies = (0..3072)
            .map(|i| {
                let group = i / 24;
                let x = (group * 37 % 128) as f32 * 16.0;
                let z = (group % 16) as f32 * 16.0;
                let size = (i % 7 + 1) as f32;
                proxy([x, 0., z], [x + size, 0., z + size], 1 << 3)
            })
            .collect::<Vec<_>>();
        for eye in [Vec3::ZERO, Vec3::new(64., 7., 40.), Vec3::new(1520., -8., 224.)] {
            for limit in [0, 1, 64, 512, 4096] {
                let grouped = select_hiz_occluders(
                    proxies.chunks(24).map(summarize_group), eye, limit,
                );
                let flat = select_hiz_occluders(
                    proxies.iter().map(|p| (std::slice::from_ref(p), p.bounds, 0.0)), eye, limit,
                );
                assert_eq!(grouped.len(), flat.len());
                assert!(grouped.iter().zip(&flat).all(|(a, b)| {
                    std::ptr::eq(a.occluder, b.occluder)
                }));
            }
        }
    }

    #[test]
    fn bounded_hiz_selection_keeps_both_ranked_quotas() {
        let eye = Vec3::ZERO;
        let limit = 64;
        let nearby = limit / 4;
        let proxies = (0..3072)
            .map(|i| {
                let x = (i + 1) as f32;
                let width = ((i * 37) % 160 + 1) as f32;
                proxy([x, 2., 0.], [x + 1., 2. + width, width], 1 << 1)
            })
            .collect::<Vec<_>>();
        let mut expected = (nearby..proxies.len()).collect::<Vec<_>>();
        expected.sort_unstable_by(|&a, &b| {
            let priority = |index: usize| {
                occluder_priority(&proxies[index], distance_squared(proxies[index].bounds, eye))
            };
            priority(b).total_cmp(&priority(a)).then(a.cmp(&b))
        });
        expected.truncate(limit - nearby);
        expected.extend(0..nearby);
        expected.sort_unstable();
        let selected = select_hiz_occluders(
            proxies.chunks(24).map(summarize_group), eye, limit,
        );
        let cutoff = SelectionCutoff::from_ranked(&selected, eye, limit).unwrap();
        for winner in &selected {
            let b = winner.occluder;
            assert!(cutoff.may_rank(b.bounds, b.face_area()));
        }
        let far = proxy([10000., 0., 0.], [10001., 1., 1.], 1);
        assert!(!cutoff.may_rank(far.bounds, far.face_area()));
        assert!(cutoff.may_rank(far.bounds, f32::INFINITY));
        assert!(SelectionCutoff::from_ranked(&selected[..limit-1], eye, limit).is_none());
        let mut actual = selected
            .iter()
            .map(|entry| entry.occluder.bounds.min.x as usize - 1)
            .collect::<Vec<_>>();
        actual.sort_unstable();
        assert_eq!(actual, expected);
    }
}

#[cfg(test)]
mod adaptive_raster_tests {
    use super::choose_raster_threads;

    #[test]
    fn picks_safe_precompiled_sizes_for_estimated_pixel_cost() {
        assert_eq!(choose_raster_threads(0.0001), 32);
        assert_eq!(choose_raster_threads(0.01), 64);
        assert_eq!(choose_raster_threads(0.25), 128);
        assert_eq!(choose_raster_threads(f32::NAN), 64);
        let profiles = super::raster_profiles();
        let caps = gfx_core::ComputeCapabilities {
            max_workgroups: [65535; 3],
            max_invocations_per_workgroup: 64,
            max_workgroup_size: [64, 64, 64],
            max_workgroup_shared_memory_bytes: 1024,
            indirect_draw: true,
        };
        assert_eq!(caps.select_precompiled_kernel(&profiles, 128), Some(1));
        assert_eq!(caps.select_precompiled_kernel(&profiles, 32), Some(0));
        assert!(!caps.supports_kernel(profiles[2]),
            "128-thread shader must not be created on a 64-thread device");
    }
 }
