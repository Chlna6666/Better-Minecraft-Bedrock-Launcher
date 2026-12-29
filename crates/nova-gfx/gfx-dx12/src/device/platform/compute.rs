//! Ordered buffer compute and GPU-side expansion of the portable indirect ABI.

use super::*;
use gfx_core::{ComputeBufferAccess, ComputeCapabilities, ComputeDispatch};
use std::collections::HashMap;
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::DXGI_FORMAT_R32_TYPELESS};

// The shader compiler runs in build.rs; production devices only load DXBC.
mod indirect_artifacts {
    include!(concat!(env!("OUT_DIR"), "/shaders_bytes.rs"));
}

#[cfg(test)]
mod tests;

pub(super) struct State {
    programs: HashMap<ShaderModuleId, Arc<Program>>,
    resource_set_programs: HashMap<(ShaderModuleId, BindGroupLayoutId), Arc<Program>>,
    indirect_pack: NativeIndirectPack,
    indirect_buffers: Vec<Indirect>,
}
struct NativeIndirectPack {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

struct Program {
    signature: Vec<(u32, u8)>,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}
// Indirect argument buffers retire through the frame fence just like command
// encoders; this pool bound is independent of the device's encoder tuning.
const DEFAULT_INDIRECT_BUFFER_POOL_CAPACITY: usize = 16;

type ViewKey = (BufferId, u64, u64, u8);
pub(super) struct Resources {
    slots: Vec<DescriptorSlot>,
    owned_slots: Vec<DescriptorSlot>,
    program: Arc<Program>,
}
impl Resources {
    pub(super) fn release(self, heap: &mut DescriptorHeapAllocator) {
        for slot in self.owned_slots {
            heap.free(slot);
        }
    }
}

pub(super) struct Indirect {
    buffer: ID3D12Resource,
    capacity: u64,
    state: D3D12_RESOURCE_STATES,
    signatures: Vec<(usize, ID3D12CommandSignature)>,
    record_count: usize,
}

pub(super) fn capabilities() -> ComputeCapabilities {
    ComputeCapabilities {
        // D3D12 feature-level 11.0 guaranteed compute minimums; hardware may
        // report larger optional limits, which this struct does not model yet.
        max_workgroups: [65535; 3],
        // D3D12_CS_THREAD_GROUP_MAX_THREADS_PER_GROUP.
        max_invocations_per_workgroup: 1024,
        max_workgroup_size: [1024, 1024, 64],
        max_workgroup_shared_memory_bytes: 32 * 1024,
        // ExecuteIndirect tier 1.0 is guaranteed above feature level 11.0.
        indirect_draw: true,
    }
}

impl State {
    pub(super) fn new(device: &ID3D12Device) -> Result<Self> {
        let indirect_pack = create_native_indirect_pack(device)?;
        Ok(Self {
            programs: HashMap::new(),
            resource_set_programs: HashMap::new(),
            indirect_pack,
            indirect_buffers: Vec::new(),
        })
    }
    pub(super) fn remove_shader(&mut self, id: ShaderModuleId) {
        self.programs.remove(&id);
        self.resource_set_programs
            .retain(|(shader, _), _| *shader != id);
    }

    pub(super) fn recycle_indirect(&mut self, mut resource: Indirect, submitted: bool) {
        if submitted {
            resource.state = D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT;
        }
        resource.signatures.clear();
        resource.record_count = 0;
        if self.indirect_buffers.len() < DEFAULT_INDIRECT_BUFFER_POOL_CAPACITY {
            self.indirect_buffers.push(resource);
        }
    }

    pub(super) fn trim_indirect(&mut self) {
        self.indirect_buffers.clear();
    }

    pub(super) fn indirect_bytes(&self) -> u64 {
        self.indirect_buffers
            .iter()
            .map(|resource| resource.capacity)
            .sum()
    }

    fn acquire_indirect(&mut self, device: &ID3D12Device, size: u64) -> Result<Indirect> {
        let reusable = self
            .indirect_buffers
            .iter()
            .enumerate()
            .filter(|(_, resource)| resource.capacity >= size)
            .min_by_key(|(_, resource)| resource.capacity)
            .map(|(index, _)| index);
        if let Some(index) = reusable {
            return Ok(self.indirect_buffers.swap_remove(index));
        }
        let capacity = size
            .checked_next_power_of_two()
            .ok_or_else(|| Error::InvalidInput("indirect capacity overflow".into()))?;
        let buffer = create_buffer_resource(
            device,
            &BufferDescriptor {
                label: None,
                size: capacity,
                usage: BufferUsage::STORAGE | BufferUsage::STORAGE_WRITE | BufferUsage::INDIRECT,
                memory_location: MemoryLocation::GpuOnly,
            },
        )?;
        Ok(Indirect {
            buffer,
            capacity,
            state: D3D12_RESOURCE_STATE_COPY_DEST,
            signatures: Vec::new(),
            record_count: 0,
        })
    }
}

fn dx_error(error: windows::core::Error) -> Error {
    Error::Backend(error.to_string())
}

impl Dx12Device {
    /// Full native compute resource-set submission. Generated Mesh/Hi-Z keep
    /// their optimized buffer-only dispatch path without an extra bind group.
    pub(super) fn dispatch_resource_set(
        &mut self,
        dispatch: &gfx_core::ComputeBindGroupDispatch,
    ) -> Result<()> {
        self.dispatch_resource_set_profiled(dispatch, None)
    }

    pub(super) fn dispatch_resource_set_profiled(
        &mut self,
        dispatch: &gfx_core::ComputeBindGroupDispatch,
        tag: Option<gfx_core::GpuTimestampTag>,
    ) -> Result<()> {
        dispatch.validate(self.compute_capabilities())?;
        let set = self.bind_groups.get(dispatch.bind_group)?.clone();
        let layout = self.bind_group_layouts.get(set.layout)?.desc.clone();
        set.desc.validate_against(&layout)?;
        let mut buffers = Vec::new();
        let mut images = Vec::<(TextureId, bool)>::new();
        for entry in &layout.entries {
            if !entry.stages.contains(ShaderStages::COMPUTE) {
                return Err(Error::InvalidInput(
                    "DX12 compute resource is not visible to compute".into(),
                ));
            }
            let resource = set
                .desc
                .entries
                .iter()
                .find(|binding| binding.binding == entry.binding)
                .ok_or_else(|| Error::InvalidInput("missing compute resource binding".into()))?;
            match (entry.binding_type, resource.resource) {
                (BindingType::UniformBuffer, BindingResource::Buffer(buffer))
                | (BindingType::StorageBuffer, BindingResource::Buffer(buffer))
                | (BindingType::StorageBufferReadWrite, BindingResource::Buffer(buffer)) => {
                    let access = match entry.binding_type {
                        BindingType::UniformBuffer => ComputeBufferAccess::Uniform,
                        BindingType::StorageBuffer => ComputeBufferAccess::ReadOnly,
                        _ => ComputeBufferAccess::ReadWrite,
                    };
                    buffers.push(gfx_core::ComputeBufferBinding {
                        binding: entry.binding,
                        buffer,
                        access,
                    });
                }
                (BindingType::SampledTexture, BindingResource::Texture(view))
                | (BindingType::StorageTexture { .. }, BindingResource::Texture(view)) => {
                    let id = self.texture_views.get(view.texture_view)?.texture;
                    let writable = matches!(entry.binding_type, BindingType::StorageTexture { .. });
                    if let Some((_, prior_write)) = images.iter().find(|(image, _)| *image == id) {
                        if writable || *prior_write {
                            return Err(Error::InvalidInput(
                                "DX12 compute writable image aliases another binding".into(),
                            ));
                        }
                    } else {
                        images.push((id, writable));
                    }
                }
                (BindingType::Sampler, BindingResource::Sampler(_)) => {}
                _ => {
                    return Err(Error::InvalidInput(
                        "DX12 compute resource type mismatch".into(),
                    ));
                }
            }
        }
        ComputeDispatch {
            shader: dispatch.shader,
            bindings: &buffers,
            workgroups: dispatch.workgroups,
        }
        .validate_dispatch(self.compute_capabilities(), self.buffer_binding_limits())?;
        let key = (dispatch.shader, set.layout);
        let program = if let Some(cached) = self.compute.resource_set_programs.get(&key) {
            cached.clone()
        } else {
            let shader = self.shader_modules.get(dispatch.shader)?;
            let program = Arc::new(create_resource_set_program(&self.device, shader, &layout)?);
            self.compute
                .resource_set_programs
                .insert(key, program.clone());
            program
        };

        let encoder = self.acquire_direct_encoder(false)?;
        self.command_encoders
            .get_mut(encoder)?
            .compute_resources
            .push(Resources {
                slots: Vec::new(),
                owned_slots: Vec::new(),
                program: program.clone(),
            });
        let mut final_buffers = Vec::<BufferId>::new();
        let result = (|| -> Result<()> {
            self.begin_texture_command_encoder(encoder, None)?;
            let command = self
                .command_encoders
                .get(encoder)?
                .command_list
                .as_ref()
                .ok_or_else(|| Error::Backend("DX12 compute command list is missing".into()))?
                .clone();
            let queries = if tag.is_some() {
                self.command_encoders
                    .get(encoder)?
                    .timestamps
                    .as_ref()
                    .map(|queries| (queries.heap.clone(), queries.readback.clone()))
            } else {
                None
            };
            let has_sampler = layout
                .entries
                .iter()
                .any(|e| e.binding_type == BindingType::Sampler);
            let heaps = if has_sampler {
                vec![
                    Some(self.resource_heap.heap.clone()),
                    Some(self.sampler_heap.heap.clone()),
                ]
            } else {
                vec![Some(self.resource_heap.heap.clone())]
            };
            // SAFETY: root signature/PSO and both shader-visible heaps stay owned
            // by the device; the encoder holds a PSO reference through its fence.
            unsafe {
                command.SetDescriptorHeaps(&heaps);
                command.SetComputeRootSignature(&program.root);
                command.SetPipelineState(&program.pipeline);
            }
            let mut slot = 0u32;
            let mut sampler_emitted = false;
            for entry in &layout.entries {
                if entry.binding_type == BindingType::Sampler {
                    if sampler_emitted {
                        continue;
                    }
                    sampler_emitted = true;
                    let indices = set.sampler_index_table.as_ref().ok_or_else(|| {
                        Error::InvalidInput(
                            "DX12 compute sampler index descriptor is missing".into(),
                        )
                    })?;
                    unsafe {
                        command.SetComputeRootDescriptorTable(slot, self.sampler_heap.gpu_start());
                        command.SetComputeRootDescriptorTable(slot + 1, indices.gpu_handle);
                    }
                    slot += 2;
                    continue;
                }
                let table = set
                    .resource_tables
                    .iter()
                    .find(|table| table.binding == entry.binding)
                    .ok_or_else(|| Error::InvalidInput("missing DX12 compute root table".into()))?;
                unsafe { command.SetComputeRootDescriptorTable(slot, table.gpu_handle) };
                slot += 1;
            }
            let constants = draw_step_constants_root_index(std::slice::from_ref(&layout))?;
            if constants != slot {
                return Err(Error::Backend(
                    "DX12 compute root layout ABI mismatch".into(),
                ));
            }
            unsafe {
                command.SetComputeRoot32BitConstants(
                    constants,
                    3,
                    dispatch.workgroups.as_ptr().cast(),
                    0,
                );
            }
            for binding in &buffers {
                // Multiple read-only descriptors may reference the same physical
                // buffer. Emit exactly one transition per native resource:
                // repeating the original StateBefore after the first barrier
                // would make the second transition invalid in this command list.
                if final_buffers.contains(&binding.buffer.buffer) {
                    continue;
                }
                let buffer = self.buffers.get(binding.buffer.buffer)?;
                let resource = buffer.resource.as_ref().ok_or_else(|| {
                    Error::Backend("missing DX12 compute storage resource".into())
                })?;
                let target = if binding.access == ComputeBufferAccess::ReadWrite {
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                } else {
                    D3D12_RESOURCE_STATE_GENERIC_READ
                };
                if buffer.state != target {
                    record_transition_barrier(&command, resource, buffer.state, target);
                }
                final_buffers.push(binding.buffer.buffer);
            }
            for &(id, writable) in &images {
                let texture = self.textures.get(id)?;
                let resource = texture
                    .resource
                    .as_ref()
                    .ok_or_else(|| Error::Backend("missing DX12 compute image".into()))?;
                let target = if writable {
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                } else {
                    D3D12_RESOURCE_STATE_GENERIC_READ
                };
                if texture.state != target {
                    record_transition_barrier(&command, resource, texture.state, target);
                }
            }
            // Measure the native kernel interval, excluding CPU recording and
            // the resource state transitions before and after the dispatch.
            // Timestamp queries are retrieved only after the encoder fence
            // completes; never wait for them on the GPU owner.
            unsafe {
                if let Some((heap, _)) = &queries {
                    command.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                }
                command.Dispatch(
                    dispatch.workgroups[0],
                    dispatch.workgroups[1],
                    dispatch.workgroups[2],
                );
                if let Some((heap, _)) = &queries {
                    command.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                }
            }
            // Writable UAV images must leave the UAV state before a later
            // shader samples them. Sampled-only images can remain GENERIC_READ,
            // which already includes both pixel and non-pixel shader reads.
            // Avoid forcing every compute sample through a redundant
            // GENERIC_READ -> PIXEL_SHADER_RESOURCE round trip.
            for &(id, storage) in &images {
                if !storage {
                    continue;
                }
                let texture = self.textures.get(id)?;
                let resource = texture
                    .resource
                    .as_ref()
                    .ok_or_else(|| Error::Backend("missing DX12 compute image".into()))?;
                record_transition_barrier(
                    &command,
                    resource,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                );
            }
            for binding in &buffers {
                if binding.access == ComputeBufferAccess::ReadWrite {
                    let resource = self
                        .buffers
                        .get(binding.buffer.buffer)?
                        .resource
                        .as_ref()
                        .ok_or_else(|| {
                            Error::Backend("missing writable compute resource".into())
                        })?;
                    record_transition_barrier(
                        &command,
                        resource,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                    );
                }
            }
            if let Some((heap, readback)) = &queries {
                unsafe {
                    command.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, readback, 0);
                }
                self.command_encoders.get_mut(encoder)?.gpu_work_tag = tag;
            }
            self.finish_texture_command_encoder(encoder)?;
            let fence_value = self.submit_without_wait(encoder)?;
            let submitted = self.command_encoders.take(encoder)?;
            self.deferred_command_encoders
                .push(DeferredDx12CommandEncoder {
                    fence_value,
                    _encoder: submitted,
                });
            self.poll_cleanup();
            Ok(())
        })();
        let was_submitted = self
            .command_encoders
            .get(encoder)
            .is_ok_and(|pending| pending.submitted);
        if result.is_ok() || was_submitted {
            for id in final_buffers {
                self.buffers.get_mut(id)?.state = D3D12_RESOURCE_STATE_GENERIC_READ;
            }
            for (id, storage) in images {
                self.textures.get_mut(id)?.state = if storage {
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
                } else {
                    D3D12_RESOURCE_STATE_GENERIC_READ
                };
            }
        }
        if result.is_err() {
            let _ = self.release_temporary_encoder(encoder);
        }
        result
    }

    pub(super) fn dispatch_buffers(&mut self, dispatch: &ComputeDispatch<'_>) -> Result<()> {
        self.dispatch_buffer_batch(std::slice::from_ref(dispatch))
    }
    fn prepare_dispatch(
        &mut self,
        dispatch: &ComputeDispatch<'_>,
        views: &mut HashMap<ViewKey, DescriptorSlot>,
    ) -> Result<Option<Resources>> {
        let limits = self.buffer_binding_limits();
        dispatch.validate_dispatch(capabilities(), limits)?;
        let shader = self.shader_modules.get(dispatch.shader)?;
        if shader.stage != ShaderStage::Compute {
            return Err(Error::InvalidInput(
                "DX12 dispatch requires a compute shader".into(),
            ));
        }
        let mut signature = Vec::with_capacity(dispatch.bindings.len());
        for binding in dispatch.bindings {
            let buffer = self.buffers.get(binding.buffer.buffer)?;
            let uniform = binding.access == ComputeBufferAccess::Uniform;
            let writable = binding.access == ComputeBufferAccess::ReadWrite;
            if !buffer.desc.usage.contains(if uniform {
                BufferUsage::UNIFORM
            } else {
                BufferUsage::STORAGE
            }) || (writable
                && (!buffer.desc.usage.contains(BufferUsage::STORAGE_WRITE)
                    || buffer.desc.memory_location != MemoryLocation::GpuOnly))
                || buffer.desc.memory_location == MemoryLocation::GpuToCpu
                || binding.buffer.size == 0
                || binding.buffer.offset
                    % if uniform {
                        limits.uniform_offset_alignment.max(1)
                    } else {
                        limits.storage_offset_alignment.max(1)
                    }
                    != 0
                || (!uniform && binding.buffer.size % 4 != 0)
                || (uniform && binding.buffer.size > limits.max_uniform_binding_bytes)
                || binding
                    .buffer
                    .offset
                    .checked_add(binding.buffer.size)
                    .is_none_or(|end| end > buffer.desc.size)
            {
                return Err(Error::InvalidInput(
                    "invalid DX12 compute buffer range or usage".into(),
                ));
            }
            signature.push((
                binding.binding,
                if uniform {
                    0
                } else if writable {
                    2
                } else {
                    1
                },
            ));
        }
        if signature.len() > 61 {
            return Err(Error::InvalidInput(
                "DX12 compute exceeds root parameter capacity".into(),
            ));
        }
        if dispatch.workgroups.contains(&0) {
            return Ok(None);
        }
        signature.sort_unstable();
        let program = if let Some(program) = self
            .compute
            .programs
            .get(&dispatch.shader)
            .filter(|p| p.signature == signature)
        {
            program.clone()
        } else {
            let program = Arc::new(create_program(&self.device, shader, signature)?);
            self.compute
                .programs
                .insert(dispatch.shader, program.clone());
            program
        };
        let mut resources = Resources {
            slots: Vec::new(),
            owned_slots: Vec::new(),
            program,
        };
        let prepare = (|| {
            for &(number, kind) in &resources.program.signature {
                let binding = dispatch
                    .bindings
                    .iter()
                    .find(|b| b.binding == number)
                    .ok_or_else(|| Error::InvalidInput("missing compute binding".into()))?;
                let buffer = self.buffers.get(binding.buffer.buffer)?;
                let resource = buffer
                    .resource
                    .as_ref()
                    .ok_or_else(|| Error::Backend("compute buffer has no resource".into()))?;
                let key = (
                    binding.buffer.buffer,
                    binding.buffer.offset,
                    binding.buffer.size,
                    kind,
                );
                if let Some(&slot) = views.get(&key) {
                    resources.slots.push(slot);
                    continue;
                }
                let slot = self.resource_heap.allocate()?;
                resources.slots.push(slot);
                resources.owned_slots.push(slot);
                // SAFETY: descriptors address validated ranges in live resources and allocated heap slots.
                unsafe {
                    if kind == 0 {
                        self.device.CreateConstantBufferView(
                            Some(&D3D12_CONSTANT_BUFFER_VIEW_DESC {
                                BufferLocation: resource.GetGPUVirtualAddress()
                                    + binding.buffer.offset,
                                SizeInBytes: align_to_u32(binding.buffer.size, 256)?,
                            }),
                            slot.cpu_handle,
                        );
                    } else if kind == 2 {
                        self.device.CreateUnorderedAccessView(
                            resource,
                            None,
                            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                Format: DXGI_FORMAT_R32_TYPELESS,
                                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                    Buffer: D3D12_BUFFER_UAV {
                                        FirstElement: binding.buffer.offset / 4,
                                        NumElements: u32::try_from(binding.buffer.size / 4)
                                            .map_err(|e| Error::InvalidInput(e.to_string()))?,
                                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                        ..Default::default()
                                    },
                                },
                            }),
                            slot.cpu_handle,
                        );
                    } else {
                        self.device.CreateShaderResourceView(
                            resource,
                            Some(&raw_buffer_srv_desc(
                                binding.buffer.offset / 4,
                                u32::try_from(binding.buffer.size / 4)
                                    .map_err(|e| Error::InvalidInput(e.to_string()))?,
                            )),
                            slot.cpu_handle,
                        );
                    }
                }
                views.insert(key, slot);
            }
            Ok(())
        })();
        if let Err(error) = prepare {
            resources.release(&mut self.resource_heap);
            return Err(error);
        }
        Ok(Some(resources))
    }
    fn record_dispatch(
        &self,
        encoder: CommandEncoderId,
        call_index: usize,
        dispatch: &ComputeDispatch<'_>,
        states: &mut HashMap<BufferId, D3D12_RESOURCE_STATES>,
        compute_only: bool,
    ) -> Result<()> {
        let command = self
            .command_encoders
            .get(encoder)?
            .command_list
            .as_ref()
            .ok_or_else(|| Error::Backend("missing compute command list".into()))?
            .clone();
        let resources = &self.command_encoders.get(encoder)?.compute_resources[call_index];
        // SAFETY: this list is open; descriptors/program stay owned by its fence-retired encoder.
        unsafe {
            command.SetDescriptorHeaps(&[Some(self.resource_heap.heap.clone())]);
            command.SetComputeRootSignature(&resources.program.root);
            command.SetPipelineState(&resources.program.pipeline);
            for (index, slot) in resources.slots.iter().enumerate() {
                command.SetComputeRootDescriptorTable(index as u32, slot.gpu_handle);
            }
            command.SetComputeRoot32BitConstants(
                resources.slots.len() as u32,
                3,
                dispatch.workgroups.as_ptr().cast(),
                0,
            );
        }
        for (index, binding) in dispatch.bindings.iter().enumerate() {
            if dispatch.bindings[..index]
                .iter()
                .any(|previous| previous.buffer.buffer == binding.buffer.buffer)
            {
                continue;
            }
            let buffer = self.buffers.get(binding.buffer.buffer)?;
            let next_state = if binding.access == ComputeBufferAccess::ReadWrite {
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS
            } else if compute_only && buffer.desc.memory_location == MemoryLocation::CpuToGpu {
                // UPLOAD heaps are permanently GENERIC_READ; transitioning
                // one to COMMON would violate the D3D12 heap contract.
                D3D12_RESOURCE_STATE_GENERIC_READ
            } else if compute_only && binding.access == ComputeBufferAccess::Uniform {
                D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
            } else if compute_only {
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            } else {
                D3D12_RESOURCE_STATE_GENERIC_READ
            };
            let state = *states.get(&binding.buffer.buffer).unwrap_or(&buffer.state);
            if state != next_state {
                record_transition_barrier(
                    &command,
                    buffer
                        .resource
                        .as_ref()
                        .ok_or_else(|| Error::Backend("missing compute resource".into()))?,
                    state,
                    next_state,
                );
            }
        }
        // SAFETY: dispatch limits and all resource bindings were validated above.
        unsafe {
            command.Dispatch(
                dispatch.workgroups[0],
                dispatch.workgroups[1],
                dispatch.workgroups[2],
            );
        }
        for (index, binding) in dispatch.bindings.iter().enumerate() {
            if dispatch.bindings[..index]
                .iter()
                .any(|previous| previous.buffer.buffer == binding.buffer.buffer)
            {
                continue;
            }
            let buffer = self.buffers.get(binding.buffer.buffer)?;
            let upload = buffer.desc.memory_location == MemoryLocation::CpuToGpu;
            let from = if binding.access == ComputeBufferAccess::ReadWrite {
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS
            } else if compute_only && upload {
                D3D12_RESOURCE_STATE_GENERIC_READ
            } else if compute_only && binding.access == ComputeBufferAccess::Uniform {
                D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
            } else if compute_only {
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            } else {
                D3D12_RESOURCE_STATE_GENERIC_READ
            };
            let to = if compute_only && !upload {
                D3D12_RESOURCE_STATE_COMMON
            } else {
                D3D12_RESOURCE_STATE_GENERIC_READ
            };
            if from != to {
                record_transition_barrier(
                    &command,
                    buffer
                        .resource
                        .as_ref()
                        .ok_or_else(|| Error::Backend("missing compute resource".into()))?,
                    from,
                    to,
                );
            }
            states.insert(binding.buffer.buffer, to);
        }
        Ok(())
    }
    pub(super) fn dispatch_buffer_batch(
        &mut self,
        dispatches: &[ComputeDispatch<'_>],
    ) -> Result<()> {
        self.dispatch_buffer_batch_profiled(dispatches, None)
    }

    /// Deduplicate touched resource handles; a PRIMARY direct command list
    /// performs the graphics-state -> COMMON transition only when required.
    /// Native typed COMPUTE then GPU-waits for that exact release fence.
    fn prepare_dedicated_compute_buffers(
        &mut self,
        dispatches: &[ComputeDispatch<'_>],
    ) -> Result<()> {
        let mut buffers = Vec::new();
        for dispatch in dispatches {
            if dispatch.workgroups.contains(&0) {
                continue;
            }
            for binding in dispatch.bindings {
                let resource = self.buffers.get(binding.buffer.buffer)?;
                if resource.desc.memory_location == MemoryLocation::CpuToGpu
                    && binding.access == ComputeBufferAccess::ReadWrite
                {
                    return Err(Error::InvalidInput(
                        "DX12 UPLOAD buffers cannot be writable Compute UAVs".into(),
                    ));
                }
                if resource.desc.memory_location != MemoryLocation::CpuToGpu
                    && binding.access == ComputeBufferAccess::Uniform
                {
                    // D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER is not
                    // a legal transition state for COMPUTE-only queues. A
                    // GPU-only CBV cannot use this typed barrier path; callers
                    // may submit the same workload on the independent DIRECT
                    // queue instead, without pretending COMPUTE is safe.
                    return Err(Error::Unavailable(
                        "DX12 dedicated COMPUTE needs CPUToGpu CBV or storage/SRV bindings".into(),
                    ));
                }
                buffers.push(binding.buffer.buffer);
            }
        }
        self.prepare_native_queue_buffers(buffers)
    }

    pub(super) fn dispatch_buffer_batch_profiled(
        &mut self,
        dispatches: &[ComputeDispatch<'_>],
        tag: Option<gfx_core::GpuTimestampTag>,
    ) -> Result<()> {
        self.dispatch_buffer_batch_on_queue(dispatches, tag, None)
            .map(|_| ())
    }

    /// Optional native tracked dispatch: a second DIRECT queue can execute
    /// validated Compute command lists. A dedicated COMPUTE queue requires
    /// type-matched COMPUTE allocators and explicit resource-state handoff,
    /// so it is not silently substituted for this already verified path.
    pub(super) fn dispatch_buffer_batch_on_queue(
        &mut self,
        dispatches: &[ComputeDispatch<'_>],
        tag: Option<gfx_core::GpuTimestampTag>,
        native_queue: Option<gfx_core::GpuQueueId>,
    ) -> Result<Option<gfx_core::SubmissionId>> {
        self.dispatch_buffer_batch_impl(dispatches, tag, native_queue, &[])
    }

    pub(super) fn dispatch_buffer_batch_impl(
        &mut self,
        dispatches: &[ComputeDispatch<'_>],
        tag: Option<gfx_core::GpuTimestampTag>,
        native_queue: Option<gfx_core::GpuQueueId>,
        tags: &[Option<gfx_core::GpuTimestampTag>],
    ) -> Result<Option<gfx_core::SubmissionId>> {
        let mut prepared: Vec<Resources> = Vec::new();
        let mut indices: Vec<usize> = Vec::new();
        let mut descriptors = HashMap::<ViewKey, DescriptorSlot>::new();
        for (index, dispatch) in dispatches.iter().enumerate() {
            match self.prepare_dispatch(dispatch, &mut descriptors) {
                Ok(Some(resources)) => {
                    prepared.push(resources);
                    indices.push(index);
                }
                Ok(None) => {}
                Err(error) => {
                    for resources in prepared {
                        resources.release(&mut self.resource_heap);
                    }
                    return Err(error);
                }
            }
        }
        if prepared.is_empty() {
            return if native_queue.is_some() {
                Err(Error::InvalidInput(
                    "tracked Compute batch has no executable dispatches".into(),
                ))
            } else {
                Ok(None)
            };
        }
        let dedicated_compute = native_queue
            == Some(gfx_core::GpuQueueId {
                family: 0,
                index: 2,
            });
        if dedicated_compute {
            if let Err(error) = self.prepare_dedicated_compute_buffers(dispatches) {
                for resources in prepared {
                    resources.release(&mut self.resource_heap);
                }
                return Err(error);
            }
        }
        let encoder = match if dedicated_compute {
            self.create_compute_command_encoder()
        } else {
            self.acquire_direct_encoder(false)
        } {
            Ok(encoder) => encoder,
            Err(error) => {
                for resources in prepared {
                    resources.release(&mut self.resource_heap);
                }
                return Err(error);
            }
        };
        self.command_encoders
            .get_mut(encoder)?
            .compute_resources
            .extend(prepared);
        if tag.is_some() {
            // Each native Command Queue may report a different timestamp
            // frequency. Never decode dedicated COMPUTE ticks using the
            // graphics queue's clock. Unsupported query clocks simply
            // produce no sample; they do not prevent GPU execution.
            let frequency = if dedicated_compute {
                self.async_compute
                    .as_ref()
                    .and_then(|q| q.timestamp_frequency_hz)
            } else if native_queue
                == Some(gfx_core::GpuQueueId {
                    family: 0,
                    index: 1,
                })
            {
                self.sidecar_queue
                    .as_ref()
                    .and_then(|q| unsafe { q.GetTimestampFrequency() }.ok())
            } else {
                self.timestamp_frequency
            }
            .filter(|hz| *hz > 0);
            if dedicated_compute && frequency.is_some() {
                // An independent COMPUTE encoder is deliberately not allowed
                // in the DIRECT allocator pool. Reuse completed timestamp
                // probes instead of allocating a Query Heap per Section.
                let probe = self.gpu_draw_query_pool.pop().or_else(|| {
                    create_dx12_timestamp_queries(
                        &self.device,
                        "nova-gfx native COMPUTE timestamps",
                    )
                    .ok()
                });
                self.command_encoders.get_mut(encoder)?.timestamps = probe;
            }
            self.command_encoders
                .get_mut(encoder)?
                .gpu_work_frequency_hz = frequency;
        }
        if dedicated_compute {
            // A partial typed-queue Signal failure may outlive the logical
            // buffer registry. Preserve every D3D12 resource referenced by
            // the actual native COMPUTE command list until the join fence,
            // or until device teardown if no valid join could be encoded.
            let owned = (|| -> Result<Vec<ID3D12Resource>> {
                let mut owned = Vec::new();
                for dispatch in dispatches {
                    if dispatch.workgroups.contains(&0) {
                        continue;
                    }
                    for binding in dispatch.bindings {
                        let buffer = self.buffers.get(binding.buffer.buffer)?;
                        owned.push(
                            buffer
                                .resource
                                .as_ref()
                                .ok_or_else(|| {
                                    Error::Backend(
                                        "DX12 typed Compute buffer allocation missing".into(),
                                    )
                                })?
                                .clone(),
                        );
                    }
                }
                Ok(owned)
            })();
            match owned {
                Ok(owned) => self.command_encoders.get_mut(encoder)?.native_buffer_owners = owned,
                Err(error) => {
                    let _ = self.release_temporary_encoder(encoder);
                    return Err(error);
                }
            }
        }
        let mut states = HashMap::new();
        let result = (|| {
            self.begin_texture_command_encoder(encoder, None)?;
            let queries = if tag.is_some() {
                self.command_encoders
                    .get(encoder)?
                    .timestamps
                    .as_ref()
                    .map(|queries| (queries.heap.clone(), queries.readback.clone()))
            } else {
                None
            };
            if let Some((heap, _)) = &queries {
                let command = self
                    .command_encoders
                    .get(encoder)?
                    .command_list
                    .as_ref()
                    .ok_or_else(|| Error::Backend("missing DX12 compute command list".into()))?;
                // SAFETY: The timestamp query is from the executing native
                // queue's own command list and its two slots are exclusive.
                unsafe { command.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0) };
            }
            for (call_index, &index) in indices.iter().enumerate() {
                let probe = if self.timestamp_frequency.is_some() {
                    tags.get(index).copied().flatten().and_then(|tag| {
                        self.gpu_draw_query_pool.pop().or_else(|| {
                            create_dx12_timestamp_queries(&self.device, "nova-gfx compute dispatch timestamps").ok()
                        }).map(|queries| (tag, queries))
                    })
                } else { None };
                if let Some((_, queries)) = &probe {
                    let command = self.command_encoders.get(encoder)?.command_list.as_ref()
                        .ok_or_else(|| Error::Backend("missing DX12 compute command list".into()))?;
                    // SAFETY: private query slots, recorded on the primary DIRECT list.
                    unsafe { command.EndQuery(&queries.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0); }
                }
                self.record_dispatch(
                    encoder,
                    call_index,
                    &dispatches[index],
                    &mut states,
                    native_queue
                        == Some(gfx_core::GpuQueueId {
                            family: 0,
                            index: 2,
                        }),
                )?;
                if let Some((tag, queries)) = probe {
                    let command = self.command_encoders.get(encoder)?.command_list.as_ref()
                        .ok_or_else(|| Error::Backend("missing DX12 compute command list".into()))?;
                    // SAFETY: both query slots remain owned until the submission fence.
                    unsafe { command.EndQuery(&queries.heap, D3D12_QUERY_TYPE_TIMESTAMP, 1); }
                    self.command_encoders.get_mut(encoder)?.gpu_draw_queries.push((tag, queries));
                }
            }
            if !tags.is_empty() {
                let record = self.command_encoders.get(encoder)?;
                let command = record.command_list.as_ref()
                    .ok_or_else(|| Error::Backend("missing DX12 compute command list".into()))?;
                // Resolve after all timed intervals; readback copies are not
                // part of any individual dispatch's measurement.
                for (_, queries) in &record.gpu_draw_queries {
                    // SAFETY: private completed query pairs on this same
                    // recording list, with fence-retained readback resources.
                    unsafe {
                        command.ResolveQueryData(&queries.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &queries.readback, 0);
                    }
                }
            }
            if let Some((heap, readback)) = &queries {
                let command = self
                    .command_encoders
                    .get(encoder)?
                    .command_list
                    .as_ref()
                    .ok_or_else(|| Error::Backend("missing DX12 compute command list".into()))?;
                // SAFETY: Both timestamp queries belong to this encoder and resolve into 16 readback bytes.
                unsafe {
                    command.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    command.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, readback, 0);
                }
                self.command_encoders.get_mut(encoder)?.gpu_work_tag = tag;
            }
            self.finish_texture_command_encoder(encoder)?;
            match native_queue {
                None => {
                    let fence_value = self.submit_without_wait(encoder)?;
                    let completed = self.command_encoders.take(encoder)?;
                    self.deferred_command_encoders
                        .push(DeferredDx12CommandEncoder {
                            fence_value,
                            _encoder: completed,
                        });
                    self.poll_cleanup();
                    Ok(None)
                }
                Some(q) if q == gfx_core::GpuQueueId::PRIMARY => {
                    self.submit_deferred(encoder).map(Some)
                }
                Some(q)
                    if q == (gfx_core::GpuQueueId {
                        family: 0,
                        index: 1,
                    }) =>
                {
                    self.submit_sidecar_deferred_native(encoder, true).map(Some)
                }
                Some(q)
                    if q == (gfx_core::GpuQueueId {
                        family: 0,
                        index: 2,
                    }) =>
                {
                    self.submit_dedicated_compute_deferred(encoder).map(Some)
                }
                Some(_) => Err(Error::Unavailable(
                    "DX12 requested native Compute queue is unavailable".into(),
                )),
            }
        })();
        if result.is_ok()
            || self
                .command_encoders
                .get(encoder)
                .is_ok_and(|encoder| encoder.submitted)
        {
            for (buffer, state) in states {
                self.buffers.get_mut(buffer)?.state = state;
            }
        }
        if result.is_err() {
            let _ = self.release_temporary_encoder(encoder);
        }
        result
    }

    pub(super) fn stage_indirect(
        &mut self,
        encoder: CommandEncoderId,
        command: &ID3D12GraphicsCommandList,
        steps: &[RenderCommand],
        counts: &[gfx_core::IndirectCountBinding],
        plan: Option<&gfx_core::DrawRunPlan>,
    ) -> Result<Option<usize>> {
        let compact = plan.filter(|plan| plan.is_compressed());
        // Each traversal has its own cursor into the validated sorted table.
        // This remains allocation-free even for thousands of counted runs.
        let portable_steps = || {
            let mut remaining = counts;
            steps.iter().enumerate().filter_map(move |(index, step)| {
                if remaining.first().is_some_and(|count| count.command_index == index) {
                    remaining = &remaining[1..];
                    None
                } else {
                    Some((step, compact.map_or(1, |plan| plan.runs()[index])))
                }
            })
        };
        // A large generated Section scene can have tens of thousands of
        // indirect draws. Count and validate in the SAME pass rather than
        // scanning the entire command table twice before the actual GPU
        // packing pass. Keep validation before acquiring transient storage.
        // Buffer bindings are immutable during staging. Keep validation
        // local to this pass and include format and offset in the key.
        let mut validated_index = None;
        let mut count = 0usize;
        for (step, length) in portable_steps() {
            let (arguments, offset, stride) = match step {
                RenderCommand::DrawIndirect(draw) => (draw.arguments, draw.offset, 16),
                RenderCommand::DrawIndexedIndirect(draw) => {
                    if validated_index != Some(draw.index_buffer) {
                        self.index_buffer_view(draw.index_buffer, 0, 1)?;
                        validated_index = Some(draw.index_buffer);
                    }
                    (draw.arguments, draw.offset, 20)
                }
                _ => continue,
            };
            {
                let buffer = self.buffers.get(arguments)?;
                if !buffer.desc.usage.contains(BufferUsage::INDIRECT)
                    || offset % 4 != 0
                    || offset
                        .checked_add(u64::from(length) * stride)
                        .is_none_or(|end| end > buffer.desc.size)
                {
                    return Err(Error::InvalidInput(
                        "invalid DX12 indirect argument range or usage".into(),
                    ));
                }
                count = count.checked_add(length as usize)
                    .ok_or_else(|| Error::InvalidInput("DX12 staged record count overflow".into()))?;
            }
        }
        if count == 0 {
            return Ok(None);
        }
        let size = (count as u64)
            .checked_mul(32)
            .ok_or_else(|| Error::InvalidInput("indirect size overflow".into()))?;
        let mut indirect = self.compute.acquire_indirect(&self.device, size)?;
        if indirect.state != D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
            record_transition_barrier(
                command,
                &indirect.buffer,
                indirect.state,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
        }
        let mut index = 0;
        // Most voxel draws read adjacent 16-byte records from the SAME GPU
        // culling argument buffer and use the same native pipeline signature.
        // Cache the last native handles to avoid per-draw arena lookup, COM
        // reference clone and redundant state tracking. Changing either ID
        // still goes through the full validation and transition path.
        let mut last_source: Option<(BufferId, ID3D12Resource)> = None;
        let mut last_signature: Option<(RenderPipelineId, bool, ID3D12CommandSignature)> = None;
        // One compute dispatch per contiguous source span, not three
        // CopyBufferRegion commands per DrawIndirect.
        let mut pending: Option<(BufferId, ID3D12Resource, u64, usize, u32, bool)> = None;
        for (step, run_length) in portable_steps() {
            let (arguments, offset, pipeline_id, indexed) = match step {
                RenderCommand::DrawIndirect(draw) => (draw.arguments, draw.offset, draw.pipeline, false),
                RenderCommand::DrawIndexedIndirect(draw) => {
                    let id = draw.index_buffer.buffer;
                    let buffer = self.buffers.get(id)?;
                    if buffer.state != D3D12_RESOURCE_STATE_GENERIC_READ {
                        let resource = buffer.resource.as_ref().ok_or_else(|| Error::Backend("missing index resource".into()))?.clone();
                        let state = buffer.state;
                        self.command_encoders.get_mut(encoder)?.buffer_states.entry(id).or_insert(state);
                        record_transition_barrier(command, &resource, state, D3D12_RESOURCE_STATE_GENERIC_READ);
                        self.buffers.get_mut(id)?.state = D3D12_RESOURCE_STATE_GENERIC_READ;
                    }
                    (draw.arguments, draw.offset, draw.pipeline, true)
                }
                _ => continue,
            };
            if last_source
                .as_ref()
                .is_none_or(|(id, _)| *id != arguments)
            {
                let buffer = self.buffers.get(arguments)?;
                let source = buffer
                    .resource
                    .as_ref()
                    .ok_or_else(|| Error::Backend("missing indirect argument buffer".into()))?
                    .clone();
                if buffer.state != D3D12_RESOURCE_STATE_GENERIC_READ {
                    self.command_encoders
                        .get_mut(encoder)?
                        .buffer_states
                        .entry(arguments)
                        .or_insert(buffer.state);
                    record_transition_barrier(
                        command,
                        &source,
                        buffer.state,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                    );
                    self.buffers.get_mut(arguments)?.state = D3D12_RESOURCE_STATE_GENERIC_READ;
                }
                last_source = Some((arguments, source));
            }
            let source = &last_source
                .as_ref()
                .expect("validated indirect source must be cached")
                .1;
            if !last_signature.as_ref().is_some_and(|(id, was_indexed, _)|
                *id == pipeline_id && *was_indexed == indexed)
            {
                let pipeline = self.render_pipelines.get(pipeline_id)?;
                let signature = if indexed { &pipeline.indirect_signature_indexed } else { &pipeline.indirect_signature }
                    .as_ref()
                    .ok_or_else(|| Error::Backend("missing indirect command signature".into()))?
                    .clone();
                indirect.signatures.push((index, signature.clone()));
                last_signature = Some((pipeline_id, indexed, signature));
            }
            let contiguous =
                pending
                    .as_ref()
                    .is_some_and(|(buffer, _, source_offset, _, length, was_indexed)| {
                        *buffer == arguments && *was_indexed == indexed
                    && source_offset.checked_add(u64::from(*length) * if indexed { 20 } else { 16 }) == Some(offset)
                    // The compiled 64-thread kernel uses one dispatch grid.
                    && length.checked_add(run_length).is_some_and(|total| total <= 65535 * 64)
                    });
            if !contiguous {
                if let Some((_, resource, source_offset, target, length, was_indexed)) = pending.take() {
                    self.pack_native_indirect_run(
                        command,
                        &resource,
                        &indirect.buffer,
                        source_offset,
                        target,
                        length,
                        was_indexed,
                    )?;
                }
                pending = Some((
                    arguments,
                    source.clone(),
                    offset,
                    index,
                    run_length,
                    indexed,
                ));
            } else if let Some((_, _, _, _, length, _)) = pending.as_mut() {
                *length += run_length;
            }
            index += run_length as usize;
        }
        if let Some((_, resource, source_offset, target, length, was_indexed)) = pending.take() {
            self.pack_native_indirect_run(
                command,
                &resource,
                &indirect.buffer,
                source_offset,
                target,
                length,
                was_indexed,
            )?;
        }
        record_transition_barrier(
            command,
            &indirect.buffer,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        );
        indirect.record_count = count;
        let resources = &mut self.command_encoders.get_mut(encoder)?.indirect_resources;
        let slot = resources.len();
        resources.push(indirect);
        Ok(Some(slot))
    }

    fn pack_native_indirect_run(
        &self,
        command: &ID3D12GraphicsCommandList,
        source: &ID3D12Resource,
        target: &ID3D12Resource,
        source_offset: u64,
        first_target: usize,
        count: u32,
        indexed: bool,
    ) -> Result<()> {
        let first_word = u32::try_from(source_offset / 4).map_err(|_| {
            Error::InvalidInput("DX12 indirect input offset exceeds shader address range".into())
        })?;
        let target_word = first_target
            .checked_mul(8)
            .and_then(|word| u32::try_from(word).ok())
            .ok_or_else(|| {
                Error::InvalidInput(
                    "DX12 indirect output offset exceeds shader address range".into(),
                )
            })?;
        let input_end = count
            .checked_mul(if indexed { 5 } else { 4 })
            .and_then(|len| first_word.checked_add(len))
            .ok_or_else(|| {
                Error::InvalidInput("DX12 indirect input span exceeds shader address range".into())
            })?;
        let output_end = count
            .checked_mul(8)
            .and_then(|len| target_word.checked_add(len))
            .ok_or_else(|| {
                Error::InvalidInput("DX12 indirect output span exceeds shader address range".into())
            })?;
        debug_assert!(input_end > first_word && output_end > target_word);
        let words = [first_word, target_word, count, u32::from(indexed)];
        // SAFETY: command list is recording on its graphics queue; source is
        // transitioned to GENERIC_READ, target is UAV, and all writes target
        // disjoint 32-byte records. The UAV->INDIRECT transition follows the
        // final dispatch before ExecuteIndirect.
        unsafe {
            command.SetComputeRootSignature(&self.compute.indirect_pack.root);
            command.SetPipelineState(&self.compute.indirect_pack.pipeline);
            command.SetComputeRootShaderResourceView(0, source.GetGPUVirtualAddress());
            command.SetComputeRootUnorderedAccessView(1, target.GetGPUVirtualAddress());
            command.SetComputeRoot32BitConstants(2, 4, words.as_ptr().cast(), 0);
            command.Dispatch(count.div_ceil(64), 1, 1);
        }
        Ok(())
    }

    pub(super) fn execute_indirect(
        &self,
        command: &ID3D12GraphicsCommandList,
        encoder: CommandEncoderId,
        slot: usize,
        index: usize,
        count: usize,
    ) -> Result<()> {
        let indirect = &self.command_encoders.get(encoder)?.indirect_resources[slot];
        let end = index
            .checked_add(count)
            .ok_or_else(|| Error::InvalidInput("indirect draw range overflow".into()))?;
        if count == 0 || end > indirect.record_count {
            return Err(Error::InvalidInput(
                "invalid staged indirect draw range".into(),
            ));
        }
        let native_count = u32::try_from(count)
            .map_err(|_| Error::InvalidInput("indirect draw count exceeds u32".into()))?;
        let position = indirect.signatures.partition_point(|(start, _)| *start <= index);
        let (_, signature) = indirect.signatures.get(position.checked_sub(1)
            .ok_or_else(|| Error::InvalidInput("missing staged indirect signature".into()))?)
            .ok_or_else(|| Error::InvalidInput("invalid staged indirect index".into()))?;
        if indirect.signatures.get(position).is_some_and(|(next, _)| end > *next) {
            return Err(Error::InvalidInput("staged draw run crosses native signature boundary".into()));
        }
        // SAFETY: scratch and signature are retained by the submitting encoder until its fence.
        unsafe {
            command.ExecuteIndirect(
                signature,
                native_count,
                &indirect.buffer,
                index as u64 * 32,
                None,
                0,
            );
        }
        Ok(())
    }
}

fn create_native_indirect_pack(device: &ID3D12Device) -> Result<NativeIndirectPack> {
    let artifact = indirect_artifacts::native_indirect_dx12_shader("cs_pack_native_indirect")
        .ok_or_else(|| Error::Shader("missing offline DX12 indirect pack shader".into()))?;
    let gfx_core::EmbeddedShader::DxBytecode(bytecode) = artifact else {
        return Err(Error::Shader(
            "DX12 native indirect pack must be precompiled".into(),
        ));
    };
    let parameters = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 2,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let root = serialize_root_signature(device, &parameters)?;
    let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC::default();
    desc.pRootSignature = core::mem::ManuallyDrop::new(Some(root.clone()));
    desc.CS = shader_bytecode(bytecode);
    // SAFETY: offline bytecode is static and the root signature remains live.
    let result = unsafe { device.CreateComputePipelineState(&desc) };
    // SAFETY: descriptor owns one temporary COM reference.
    unsafe { core::mem::ManuallyDrop::drop(&mut desc.pRootSignature) };
    Ok(NativeIndirectPack {
        root,
        pipeline: result.map_err(dx_error)?,
    })
}

/// Build a compute PSO from the exact resource-set layout. This native path
/// handles sampled textures, UAV images and samplers, including Naga's sampler
/// index buffer ABI; it does not alter the buffer-only compute fast path.
fn create_resource_set_program(
    device: &ID3D12Device,
    shader: &Dx12ShaderModule,
    layout: &BindGroupLayoutDescriptor,
) -> Result<Program> {
    if shader.stage != ShaderStage::Compute {
        return Err(Error::InvalidInput(
            "resource set requires a compute shader".into(),
        ));
    }
    let root = create_root_signature(device, std::slice::from_ref(layout))?;
    let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC::default();
    desc.pRootSignature = core::mem::ManuallyDrop::new(Some(root.clone()));
    desc.CS = shader_bytecode(shader.bytecode.as_slice());
    let result = unsafe { device.CreateComputePipelineState(&desc) };
    unsafe { core::mem::ManuallyDrop::drop(&mut desc.pRootSignature) };
    Ok(Program {
        signature: Vec::new(),
        root,
        pipeline: result.map_err(dx_error)?,
    })
}

fn create_program(
    device: &ID3D12Device,
    shader: &Dx12ShaderModule,
    signature: Vec<(u32, u8)>,
) -> Result<Program> {
    let ranges = signature
        .iter()
        .map(|&(binding, kind)| D3D12_DESCRIPTOR_RANGE {
            RangeType: if kind == 0 {
                D3D12_DESCRIPTOR_RANGE_TYPE_CBV
            } else if kind == 2 {
                D3D12_DESCRIPTOR_RANGE_TYPE_UAV
            } else {
                D3D12_DESCRIPTOR_RANGE_TYPE_SRV
            },
            NumDescriptors: 1,
            BaseShaderRegister: binding,
            RegisterSpace: PHASE1_RESOURCE_SET_SPACE,
            OffsetInDescriptorsFromTableStart: 0,
        })
        .collect::<Vec<_>>();
    let mut parameters = ranges
        .iter()
        .map(|range| D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        })
        .collect::<Vec<_>>();
    parameters.push(draw_step_constants_parameter());
    let root = serialize_root_signature(device, &parameters)?;
    let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC::default();
    desc.pRootSignature = core::mem::ManuallyDrop::new(Some(root.clone()));
    desc.CS = shader_bytecode(shader.bytecode.as_slice());
    // SAFETY: root and bytecode remain live for the synchronous native pipeline creation.
    let result = unsafe { device.CreateComputePipelineState(&desc) };
    // SAFETY: release the temporary COM reference owned by the descriptor exactly once.
    unsafe {
        core::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
    }
    Ok(Program {
        signature,
        root,
        pipeline: result.map_err(dx_error)?,
    })
}

pub(super) fn create_indirect_signature(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    constants: u32,
    indexed: bool,
) -> Result<ID3D12CommandSignature> {
    let arguments = [
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                    RootParameterIndex: constants,
                    DestOffsetIn32BitValues: 0,
                    Num32BitValuesToSet: 2,
                },
            },
        },
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: if indexed {
                D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED
            } else {
                D3D12_INDIRECT_ARGUMENT_TYPE_DRAW
            },
            ..Default::default()
        },
    ];
    // SAFETY: signature consumes 24 (draw) or 28 (indexed) initialized bytes
    // per 32B record; the first two words are Naga draw-offset root constants.
    let mut signature = None;
    unsafe {
        device.CreateCommandSignature(
            &D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: 32,
                NumArgumentDescs: arguments.len() as u32,
                pArgumentDescs: arguments.as_ptr(),
                NodeMask: 0,
            },
            root,
            &mut signature,
        )
    }
    .map_err(dx_error)?;
    signature.ok_or_else(|| Error::Backend("DX12 returned no indirect signature".into()))
}

fn raw_buffer_srv_desc(first: u64, count: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    }
}
