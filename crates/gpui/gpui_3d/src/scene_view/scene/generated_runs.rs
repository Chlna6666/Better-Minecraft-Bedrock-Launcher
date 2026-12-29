//! GPU-ordered generated geometry with one command per compatible run.
//! The resident scene already owns the binding and raster state for every
//! logical row. Never expand it into a second full list of RenderCommands.
use super::*;
use gfx_core::{DrawRunPlan, FrontFace, RenderPipelineId};

// Preserve the existing vertex shader's six-lane ABI. Both triangles
// reference the same vertices for corners 0 and 2. The fourth corner
// remains lane 5, including its light samples and wireframe coordinates.
const INDEX_COUNT: u32 = 131_072 * 6;
const INDEXED: u32 = 1 << 29;
const END: u32 = u32::MAX;
const STATES: usize = 6; // opaque/masked × disabled/CCW/CW culling

struct Group {
    binding: BindGroupId,
    first: u32,
    last: u32,
    rank: u8,
}

#[derive(Default)]
pub(super) struct GeneratedRuns {
    key: Option<(u64, u64, BufferId)>,
    commands: Arc<[RenderCommand]>,
    lengths: Vec<u32>,
    // Dense DX12 runs can span several consecutive indexed records.
    segments: Vec<u32>,
    plan: Option<Arc<DrawRunPlan>>,
    // A different view (sun cascade) can use the same page groups with
    // its own frame constants, cull results and indirect output.
    pub(super) casters: Vec<usize>,
    pub(super) indices_buffer: Option<IndexBufferBinding>,
    pub(super) opaque_revision: u64,
    opaque_commands: usize,
    opaque_bytes: usize,
    opaque_work: usize,
    work: usize,
    rows: Vec<u8>,
    // Reused scratch, indexed by native binding slot and raster state.
    indices: Vec<[u32; STATES]>,
    groups: Vec<Group>,
    links: Vec<u32>,
    pub(super) blend_frustum: Option<CommandFrustum>,
    visible_blends: Vec<usize>,
    order: [Vec<usize>; STATES],
}

impl SceneResources {
    pub(super) fn gpu_run_base(&self, renderer: &RendererResources) -> Option<usize> {
        renderer.generated_runs_shader?;
        let culling = self.culling.as_ref()?;
        if self.sampled_bindings
            || self.batches.len() < 4096
            || self.shared_draw_slots != Some(culling.slot_binding())
            || self.native_command_sources.len() != self.batches.len()
            || self.draw_resource_keys.len() != self.batches.len()
            || !native_command_pruning_enabled()
        {
            return None;
        }
        #[cfg(debug_assertions)]
        if super::super::renderer::grouping_disabled() {
            return None;
        }
        culling.run_base()
    }

    pub(in crate::scene_view) fn generated_submission(
        &mut self,
        device: &mut dyn ExtensionDevice,
        renderer: &RendererResources,
        compact_limit: u32,
    ) -> gpui::Result<Option<(Arc<[RenderCommand]>, Option<Arc<DrawRunPlan>>)>> {
        let multi = self.backend == BackendKind::Dx12;
        if multi && compact_limit < 2 {
            return Ok(None);
        }
        let Some(shader) = renderer.generated_runs_shader else {
            return Ok(None);
        };
        let Some(base) = self.gpu_run_base(renderer) else {
            return Ok(None);
        };
        if self.generated_singleton_command_count().is_none() {
            return Ok(None);
        }
        let arguments = self.culling.as_ref().expect("validated culler").arguments;
        // Camera motion cannot invalidate opaque group membership.
        let key = (self.command_revision, renderer.pipeline_revision, arguments);
        let mut upload = None;
        // Keep a coarse guard band so translation does not force a new
        // CPU permutation every frame. GPU culling remains exact.
        let frustum = self.prepared.command_frustum(16.0);
        let same_stream = self.generated_runs.key == Some(key);
        if !same_stream || (!self.blended_order().is_empty()
            && self.generated_runs.blend_frustum.as_ref().is_none_or(|old| !old.covers(&frustum)))
        {
            let mut runs = std::mem::take(&mut self.generated_runs);
            // Only consecutive revisions can use the delta. A skipped
            // capture or a new pipeline needs a complete regroup.
            let blends_only = same_stream || (self.blend_only_command_change
                && runs.key == Some((key.0.wrapping_sub(1), key.1, key.2)));
            runs.blend_frustum = Some(frustum);
            runs.key = None;
            let result = runs.rebuild(device, self, renderer, arguments, base, blends_only, compact_limit);
            self.generated_runs = runs;
            if !result? {
                return Ok(None);
            }
            // Only the header and transparent suffix can change when the
            // camera moves. Keep the opaque permutation resident.
            upload = Some(if blends_only {
                self.generated_runs.opaque_bytes
            } else {
                0
            });
        }
        // Even a cached plan must gather the current camera's GPU cull counts.
        let runs = &self.generated_runs;
        if runs.rows.len() > 16 {
            let culling = self.culling.as_mut().expect("validated culler");
            if let Some(prefix) = upload {
                culling.upload_runs(device, &runs.rows, prefix)?;
            }
            culling.pack_runs(device, shader, runs.rows.len(), runs.work, None)?;
        }
        let output = (runs.commands.clone(), runs.plan.clone());
        self.generated_runs.key = Some(key);
        Ok(Some(output))
    }
}

// Each draw carries its own array indices. A missing channel is never
// sampled, so it need not break an otherwise identical texture-page run.
fn compatible_layers(scene: &SceneResources, head: usize, next: usize) -> bool {
    let a = scene.draw_resource_keys[head];
    let b = scene.draw_resource_keys[next];
    if a.mesh != b.mesh || a.shadow != b.shadow || a.visible_instances != b.visible_instances {
        return false;
    }
    let (Some(bound), Some(required)) = (a.layers, b.layers) else { return false };
    let material = &scene.prepared.draws[next].material;
    (bound[0] == required[0] || material.albedo_texture.is_none())
        && (bound[1] == required[1] || material.normal_texture.is_none())
        && (bound[2] == required[2] || material.metallic_roughness_texture.is_none())
}

fn raster_state(source: NativeCommandSource) -> usize {
    let face = match source.face {
        None => 0,
        Some(FrontFace::Ccw) => 1,
        Some(FrontFace::Cw) => 2,
    };
    face + 3 * usize::from(source.mode == AlphaMode::Mask)
}

fn create_quad_indices(
    device: &mut dyn ExtensionDevice,
    backend: BackendKind,
) -> gpui::Result<IndexBufferBinding> {
    let size = u64::from(INDEX_COUNT) * 4;
    let buffer = device.create_buffer(&BufferDescriptor {
        label: Some("gpui_3d shared quad indices".into()),
        size,
        usage: BufferUsage::INDEX | BufferUsage::COPY_DST,
        memory_location: buffer_memory_location(backend),
    })?;
    let mut bytes = Vec::with_capacity(size as usize);
    for start in (0..INDEX_COUNT).step_by(6) {
        for lane in [0, 1, 2, 0, 2, 5] {
            bytes.extend_from_slice(&(start + lane).to_le_bytes());
        }
    }
    if let Err(error) = device.write_buffer(buffer, 0, &bytes) {
        device.destroy_buffer(buffer)?;
        return Err(error.into());
    }
    Ok(IndexBufferBinding {
        buffer,
        format: gfx_core::IndexFormat::Uint32,
        offset: 0,
    })
}

fn command(
    pipeline: RenderPipelineId,
    binding: BindGroupId,
    arguments: BufferId,
    slot: usize,
    base: usize,
    multi: bool,
    indices: Option<IndexBufferBinding>,
) -> RenderCommand {
    let bind_groups = bind_group_list([binding]);
    let offset = if multi {
        base as u64 * ARGUMENT_STRIDE + (slot - base) as u64 * 32
    } else {
        slot as u64 * ARGUMENT_STRIDE
    };
    if let Some(index_buffer) = indices {
        RenderCommand::DrawIndexedIndirect(gfx_core::DrawIndexedIndirectCommand {
            pipeline,
            bind_groups,
            arguments,
            offset,
            index_buffer,
            scissor: None,
        })
    } else {
        RenderCommand::DrawIndirect(DrawIndirectCommand {
            pipeline,
            bind_groups,
            arguments,
            offset,
            scissor: None,
        })
    }
}

impl GeneratedRuns {
    // Reuse the geometry command's exact ABI and offset, substituting only
    // the cascade's bindings, pipeline and private argument buffer.
    pub(super) fn shadow_command(
        &self,
        index: usize,
        pipeline: RenderPipelineId,
        binding: BindGroupId,
        arguments: BufferId,
    ) -> RenderCommand {
        let bind_groups = bind_group_list([binding]);
        match &self.commands[index] {
            RenderCommand::DrawIndexedIndirect(draw) => {
                RenderCommand::DrawIndexedIndirect(gfx_core::DrawIndexedIndirectCommand {
                    pipeline,
                    bind_groups,
                    arguments,
                    offset: draw.offset,
                    index_buffer: draw.index_buffer,
                    scissor: None,
                })
            }
            RenderCommand::DrawIndirect(draw) => RenderCommand::DrawIndirect(DrawIndirectCommand {
                pipeline,
                bind_groups,
                arguments,
                offset: draw.offset,
                scissor: None,
            }),
            _ => unreachable!("generated draws are indirect"),
        }
    }

    pub(super) fn shadow_rows(&self, revision: u64, arguments: BufferId) -> Option<(usize, usize)> {
        let (current, _, buffer) = self.key?;
        (current == revision && buffer == arguments && !self.casters.is_empty())
            .then_some((self.rows.len(), self.opaque_work))
    }

    pub(super) fn shadow_plan(
        &self,
        commands: &Arc<[RenderCommand]>,
        limit: u32,
    ) -> gpui::Result<Option<Arc<DrawRunPlan>>> {
        if self.plan.is_none() {
            return Ok(None);
        }
        Ok(Some(Arc::new(DrawRunPlan::from_dx12_records(
            commands,
            self.native_lengths(self.opaque_commands),
            limit,
        )?)))
    }

    fn native_lengths(&self, count: usize) -> Vec<u32> {
        if self.rows[8] == 0 {
            vec![1; count]
        } else if self.segments.is_empty() {
            self.lengths[..count].to_vec()
        } else {
            self.segments[..count].iter().map(|word| word >> 20).collect()
        }
    }

    fn rebuild(
        &mut self,
        device: &mut dyn ExtensionDevice,
        scene: &SceneResources,
        renderer: &RendererResources,
        arguments: BufferId,
        base: usize,
        blends_only: bool,
        compact_limit: u32,
    ) -> gpui::Result<bool> {
        let multi = scene.backend == BackendKind::Dx12;
        let count = scene.batches.len();
        let opaque = scene.first_blended_batch_index().unwrap_or(count);
        let blends = scene.blended_order();
        if blends.len() != count - opaque {
            return Ok(false);
        }
        // A rejected row cannot contribute to the image but can split a
        // compatible run on either side. Keep the exact relative order of
        // survivors. The GPU still tests the current view and occlusion.
        let frustum = self.blend_frustum.as_ref().expect("anchored view");
        self.visible_blends.clear();
        self.visible_blends.extend(blends.iter().copied().filter(|&index| {
            let draw = &scene.prepared.draws[opaque + index];
            draw.pixel_offset != crate::Vec2::ZERO || draw.depth_bias != 0.0
                || frustum.includes(draw.bounds)
        }));
        let mut commands = Vec::with_capacity(self.commands.len().max(self.groups.len()));
        self.links.resize(opaque, END);
        let sources = &scene.native_command_sources;
        // Keep one draw kind for the entire native stream. Splitting
        // after gathering lets a single large mesh retain indexed rendering.
        let mode = if !multi {
            0
        } else if blends_only {
            self.rows[8]
        } else {
            let mode = ordered_mode(sources.iter().map(|s| s.max_indices), base, compact_limit);
            // Large deferred captures reuse the same plan for shadow cascades.
            // Above 64K rows, staging additional indexed records cost more
            // than vertex reuse saved in paired MRT/cascade measurements.
            if mode == 2 && renderer.deferred() && count > 65_536 { 0 } else { mode }
        };
        let indexed_stream = mode == 1;
        let segmented = mode == 2;
        let dense = multi && !indexed_stream;
        let limit = if indexed_stream { compact_limit as usize } else { MAX_RUN };
        if (!multi || mode != 0) && self.indices_buffer.is_none() {
            self.indices_buffer = Some(create_quad_indices(device, scene.backend)?);
        }
        self.segments.truncate(if blends_only { self.opaque_commands } else { 0 });
        if blends_only {
            self.rows.truncate(self.opaque_bytes);
            if multi {
                self.lengths.truncate(self.opaque_commands);
            }
            commands.extend_from_slice(&self.commands[..self.opaque_commands]);
        } else {
            self.lengths.clear();
            self.casters.clear();
            self.opaque_revision = self.opaque_revision.wrapping_add(1);
            self.groups.clear();
            self.indices.fill([END; STATES]);
            for order in &mut self.order {
                order.clear();
            }
            let mut pipelines = Vec::with_capacity(STATES);
            // Group by raster state and binding, independently of visibility.
            for i in 0..opaque {
                let binding = scene.draw_resources[i];
                let slot = binding.index() as usize;
                // A backend can expose sparse IDs. Use the canonical path if a
                // dense lookup would exceed twice the resident slot capacity.
                if slot >= 2 * base {
                    return Ok(false);
                }
                if slot >= self.indices.len() {
                    self.indices
                        .resize((slot + 1).next_power_of_two(), [END; STATES]);
                }
                let source = scene.native_command_sources[i];
                let state = raster_state(source);
                let index = &mut self.indices[slot][state];
                if *index == END {
                    if self.order[state].is_empty() {
                        pipelines.push((
                            state,
                            renderer.generated_pipeline(source.mode, source.face)?,
                        ));
                    }
                    *index = self.groups.len() as u32;
                    self.order[state].push(self.groups.len());
                    self.groups.push(Group {
                        binding,
                        first: END,
                        last: END,
                        rank: scene.opaque_batch_rank(i),
                    });
                }
                let group = &mut self.groups[*index as usize];
                if binding != group.binding {
                    return Ok(false);
                }
                if group.first == END {
                    group.first = i as u32;
                } else {
                    self.links[group.last as usize] = i as u32;
                }
                group.last = i as u32;
                self.links[i] = END;
            }
            for order in &mut self.order {
                order.sort_by_key(|&i| self.groups[i].rank);
            }
            pipelines.sort_by_key(|&(state, _)| self.groups[self.order[state][0]].rank);
            self.rows.clear();
            self.rows.resize(16, 0);
            for (state, pipeline) in pipelines {
                for &i in &self.order[state] {
                    let group = &self.groups[i];
                    let mut next = group.first;
                    while next != END {
                        let first = next as usize;
                        let (slot, indexed) = if multi {
                            (
                                take_ordered(
                                    &self.links,
                                    &mut next,
                                    &mut self.rows,
                                    &mut self.lengths,
                                    base,
                                    limit,
                                ),
                                indexed_stream,
                            )
                        } else {
                            take_opaque_run(&self.links, &mut next, &mut self.rows, base, |i| {
                                sources[i].max_indices
                            })
                        };
                        self.casters.push(first);
                        commands.push(command(
                            pipeline,
                            group.binding,
                            arguments,
                            if segmented {
                                segment_slot(&self.rows, slot, base, sources, &mut self.segments)
                            } else if dense {
                                base + commands.len()
                            } else {
                                slot
                            },
                            base,
                            multi,
                            self.indices_buffer.filter(|_| indexed || segmented),
                        ));
                    }
                }
            }
            self.opaque_commands = commands.len();
            self.opaque_bytes = self.rows.len();
            self.opaque_work = if dense {
                self.opaque_commands
            } else if multi {
                (self.opaque_bytes - 16) / 4
            } else {
                self.opaque_bytes / 16 - 1
            };
        }
        // Only adjacent equal-state translucent rows can share a draw.
        // Stable GPU compaction preserves the painter permutation.
        let count = opaque + self.visible_blends.len();
        let mut tail = self.visible_blends.as_slice();
        let mut transparent_pipelines = [None; 3];
        while let Some(&head) = tail.first() {
            let first = opaque + head;
            let source = sources[first];
            let binding = scene.draw_resources[first];
            let state = raster_state(source);
            let pipeline = match transparent_pipelines[state] {
                Some(pipeline) => pipeline,
                None => {
                    let pipeline = renderer.generated_pipeline(source.mode, source.face)?;
                    transparent_pipelines[state] = Some(pipeline);
                    pipeline
                }
            };
            let mut length = 1;
            while length < tail.len().min(limit) {
                let i = opaque + tail[length];
                if sources[i].face != source.face || (scene.draw_resources[i] != binding
                    && !compatible_layers(scene, first, i)) {
                    break;
                }
                length += 1;
            }
            let ids = tail[..length].iter().map(|&id| (opaque + id) as u32);
            let (slot, indexed) = if multi {
                let slot = base + (self.rows.len() - 16) / 4;
                self.lengths.push(length as u32);
                for id in ids {
                    self.rows.extend_from_slice(&id.to_le_bytes());
                }
                (slot, indexed_stream)
            } else if length == 1 {
                (first, false)
            } else {
                take_run(ids, &mut self.rows, base, |i| sources[i].max_indices)
            };
            commands.push(command(
                pipeline,
                binding,
                arguments,
                if segmented {
                    segment_slot(&self.rows, slot, base, sources, &mut self.segments)
                } else if dense {
                    base + commands.len()
                } else {
                    slot
                },
                base,
                multi,
                self.indices_buffer.filter(|_| indexed || segmented),
            ));
            tail = &tail[length..];
        }
        let count = if multi {
            debug_assert_eq!(self.rows.len(), 16 + count * 4);
            self.rows[8] = mode;
            self.rows[4..8].copy_from_slice(&(base as u32).to_le_bytes());
            if dense {
                self.rows[12..16].copy_from_slice(&(count as u32).to_le_bytes());
                append_run_ranges(&mut self.rows, &self.lengths);
                for word in &self.segments {
                    self.rows.extend_from_slice(&word.to_le_bytes());
                }
            }
            self.rows.resize(self.rows.len().next_multiple_of(16), 0);
            if dense { commands.len() as u32 } else { count as u32 }
        } else {
            (self.rows.len() / 16 - 1) as u32
        };
        self.work = count as usize;
        self.rows[..4].copy_from_slice(&count.to_le_bytes());
        if trace_timings() {
            eprintln!(
                "gpui3d generated_runs input={} groups={count} submitted={} opaque={} translucent={} indexed={}",
                scene.batches.len(),
                commands.len(),
                self.opaque_commands,
                commands.len() - self.opaque_commands,
                commands
                    .iter()
                    .filter(|c| matches!(c, RenderCommand::DrawIndexedIndirect(_)))
                    .count(),
            );
        }
        self.commands = commands.into();
        self.plan = if multi {
            Some(Arc::new(DrawRunPlan::from_dx12_records(
                &self.commands,
                self.native_lengths(self.commands.len()),
                compact_limit,
            )?))
        } else {
            None
        };
        Ok(true)
    }
}

// Mode 1 has one indexed record per mesh. For larger meshes reserve
// enough room even for a camera permutation of all singletons. Combining
// adjacent rows can only lower the sum of rounded-up record counts.
fn ordered_mode(capacities: impl Iterator<Item = u32>, base: usize, limit: u32) -> u8 {
    let mut records = 0usize;
    let mut largest = 0;
    for capacity in capacities {
        largest = largest.max(capacity);
        records += capacity.div_ceil(INDEX_COUNT).max(1) as usize;
    }
    if largest <= INDEX_COUNT {
        1
    } else if records <= base
        && largest <= i32::MAX as u32 / MAX_RUN as u32
        && (largest * MAX_RUN as u32).div_ceil(INDEX_COUNT) <= limit
    {
        2
    } else {
        0
    }
}

// The culler reserves at most 262144 output records. Each run spans at
// most ceil(i32::MAX / INDEX_COUNT) records, fitting the upper 12 bits.
fn segment_slot(
    rows: &[u8],
    slot: usize,
    base: usize,
    sources: &[NativeCommandSource],
    segments: &mut Vec<u32>,
) -> usize {
    let first = segments.last().map_or(0, |word| (word & 0xfffff) + (word >> 20));
    let capacity = rows[16 + (slot - base) * 4..].as_chunks::<4>().0.iter()
        .map(|&id| sources[u32::from_le_bytes(id) as usize].max_indices)
        .sum::<u32>();
    let count = capacity.div_ceil(INDEX_COUNT).max(1);
    debug_assert!(first + count <= base as u32 && count < 4096);
    segments.push(first | (count << 20));
    base + first as usize
}

// One word per command follows the logical IDs. The low 24 bits hold
// the first ID's offset and the high byte holds length minus one.
fn append_run_ranges(rows: &mut Vec<u8>, lengths: &[u32]) {
    let mut first = 0u32;
    for &length in lengths {
        debug_assert!((1..=MAX_RUN as u32).contains(&length));
        debug_assert!(first < 1 << 24);
        rows.extend_from_slice(&(first | ((length - 1) << 24)).to_le_bytes());
        first += length;
    }
}

// The compute pass gathers scattered source records into this exact order.
// The backend can then issue adjacent records without repacking them.
fn take_ordered(
    links: &[u32],
    next: &mut u32,
    rows: &mut Vec<u8>,
    lengths: &mut Vec<u32>,
    base: usize,
    limit: usize,
) -> usize {
    let offset = rows.len();
    while *next != END && (rows.len() - offset) / 4 < limit {
        rows.extend_from_slice(&next.to_le_bytes());
        *next = links[*next as usize];
    }
    lengths.push(((rows.len() - offset) / 4) as u32);
    base + (offset - 16) / 4
}

// Four logical IDs per row. Bits 24..28 on the head count additional
// rows. Bit 31 marks a continuation so only one GPU thread owns each
// output range. The DX11 pool has at most 131072 logical slots.
const MAX_RUN: usize = 128;
const CONTINUATION: u32 = 1 << 31;

// DX11 needs a continuation row for the fifth indexed argument word.
// Once a run is indexable, close it before the next mesh would force the
// entire prefix back to six independent vertex invocations per quad.
fn take_opaque_run(
    links: &[u32],
    next: &mut u32,
    rows: &mut Vec<u8>,
    base: usize,
    capacity: impl Fn(usize) -> u32,
) -> (usize, bool) {
    let mut count = 0;
    let mut total = 0u32;
    let ids = std::iter::from_fn(|| {
        if *next == END {
            return None;
        }
        let id = *next;
        let sum = total.saturating_add(capacity(id as usize));
        if count >= 5 && total <= INDEX_COUNT && sum > INDEX_COUNT {
            return None;
        }
        *next = links[id as usize];
        total = sum;
        count += 1;
        Some(id)
    });
    take_run(ids, rows, base, &capacity)
}

fn take_run(
    ids: impl Iterator<Item = u32>,
    rows: &mut Vec<u8>,
    base: usize,
    capacity: impl Fn(usize) -> u32,
) -> (usize, bool) {
    let offset = rows.len();
    let mut max_indices = 0u32;
    for (i, id) in ids.take(MAX_RUN).enumerate() {
        max_indices = max_indices.saturating_add(capacity(id as usize));
        let word = if i != 0 && i % 4 == 0 {
            id | CONTINUATION
        } else {
            id
        };
        rows.extend_from_slice(&word.to_le_bytes());
    }
    if rows.len() == offset + 4 {
        let first = u32::from_le_bytes(rows[offset..].try_into().unwrap());
        rows.truncate(offset);
        return (first as usize, false);
    }
    rows.resize(rows.len().next_multiple_of(16), 0xff);
    let chunks = (rows.len() - offset) / 16;
    // The fifth argument word sits in a continuation row. Its invocation
    // skips output, so adjacent runs can never alias this write.
    let indexed = chunks > 1 && max_indices <= INDEX_COUNT;
    rows[offset + 3] |= (chunks - 1) as u8 | if indexed { (INDEXED >> 24) as u8 } else { 0 };
    (base + offset / 16 - 1, indexed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_mesh_keeps_indexing_only_with_room_for_every_segment() {
        let capacities = [6, INDEX_COUNT + 6, INDEX_COUNT * 2];
        assert_eq!(ordered_mode(capacities.into_iter(), 5, 1024), 2);
        assert_eq!(ordered_mode(capacities.into_iter(), 4, 1024), 0);
        assert_eq!(ordered_mode(capacities.into_iter(), 5, 2), 0);
        assert_eq!(ordered_mode([INDEX_COUNT].into_iter(), 1, 1024), 1);
        assert_eq!(ordered_mode([u32::MAX].into_iter(), 65536, 65536), 0);
    }

    #[test]
    fn dense_draws_keep_source_order_and_disjoint_span_storage() {
        let mut rows = Vec::new();
        let lengths = [1, 2, 3, 4, 5, 1, 127, 128, 2];
        append_run_ranges(&mut rows, &lengths);
        let mut cursor = 0;
        let mut end = 0;
        for (bytes, len) in rows.chunks_exact(4).zip(lengths) {
            let word = u32::from_le_bytes(bytes.try_into().unwrap());
            assert_eq!(word & 0xffffff, cursor);
            assert_eq!((word >> 24) + 1, len);
            if len > 1 {
                assert!(cursor / 2 >= end);
                end = cursor / 2 + len.div_ceil(4);
            }
            cursor += len;
        }
        assert!(end <= cursor / 2);
    }

    #[test]
    fn ordered_draws_keep_disjoint_contiguous_ranges_across_run_limits() {
        let links = [3, END, 0, 1];
        let mut rows = vec![0; 16];
        let mut lengths = Vec::new();
        let mut next = 2;
        assert_eq!(
            take_ordered(&links, &mut next, &mut rows, &mut lengths, 4096, 3),
            4096
        );
        assert_eq!(
            take_ordered(&links, &mut next, &mut rows, &mut lengths, 4096, 3),
            4099
        );
        assert_eq!(next, END);
        assert_eq!(lengths, [3, 1]);
        assert_eq!(rows[16..], [2u32, 0, 3, 1].map(u32::to_le_bytes).concat());
    }

    #[test]
    fn opaque_runs_preserve_the_first_mesh_after_an_index_split() {
        let links = [1, 2, 3, 4, 5, 6, END];
        let mut rows = vec![0; 16];
        let mut next = 0;
        let capacity = |i| if i == 5 { INDEX_COUNT } else { 6 };
        assert_eq!(take_opaque_run(&links, &mut next, &mut rows, 4096, capacity), (4096, true));
        assert_eq!(next, 5);
        assert_eq!(take_opaque_run(&links, &mut next, &mut rows, 4096, capacity), (4098, false));
        assert_eq!(next, END);
    }

    #[test]
    fn runs_keep_logical_order_and_disjoint_gpu_output_ranges() {
        let mut rows = vec![0; 16];
        let mut ids = 0..129;
        assert_eq!(take_run(&mut ids, &mut rows, 4096, |_| 6), (4096, true));
        assert_eq!(take_run(&mut ids, &mut rows, 4096, |_| 6), (128, false));
        assert_eq!(
            take_run(124..129, &mut rows, 4096, |_| INDEX_COUNT),
            (4128, false)
        );
        let words = rows[16..]
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(words[0], INDEXED | (31 << 24));
        for i in 1..128 {
            assert_eq!(
                words[i],
                i as u32 | if i % 4 == 0 { CONTINUATION } else { 0 }
            );
        }
        assert_eq!(
            &words[128..],
            &[
                124 | (1 << 24),
                125,
                126,
                127,
                128 | CONTINUATION,
                END,
                END,
                END
            ]
        );
    }
}
