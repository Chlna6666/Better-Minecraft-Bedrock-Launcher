//! Object-safe resource and pipeline access for renderer-owned extensions.
//!
//! GPUI hands this facade to [`RendererExtension`](super::RendererExtension)
//! implementations. It excludes swapchain presentation and native queue ownership,
//! but forwards gfx-core's generic OffscreenSubmissionDevice: a renderer
//! submits its own native GPU passes without GPUI re-encoding any 3D work.
//! The extension never owns the swapchain or physical native queue.
//! Ordered compute remains GPU-owner-controlled and requires no CPU fence wait.

use gfx_core::{
    BindGroupDescriptor, BindGroupId, BindGroupLayoutDescriptor, BindGroupLayoutId,
    BufferDescriptor, BufferId, BufferUploadStats, BufferWrite, GpuTimestampSample,
    GpuTimestampTag, OffscreenQueuePreference, OffscreenSubmissionDevice, PipelineDevice,
    PipelineLayoutDescriptor, PipelineLayoutId, RenderPassDescriptor, RenderPassId,
    RenderPipelineDescriptor, RenderPipelineId, ResourceDevice, Result, SamplerDescriptor,
    SamplerId, ShaderModuleDescriptor, ShaderModuleId, TextureDescriptor, TextureId,
    TextureViewDescriptor, TextureViewId, TextureWrite, TextureWriteDescriptor,
};

/// Object-safe resource and pipeline access for renderer-owned extensions.
///
/// Implemented for every device that provides [`ResourceDevice`] and
/// [`PipelineDevice`], so a renderer can pass `&mut dyn ExtensionDevice` without
/// knowing the concrete nova-gfx backend type.
pub trait ExtensionDevice {
    /// Directly submits native offscreen graphics work on the owning GPU device.
    ///
    /// This is the public, renderer-agnostic producer path for 3D engines,
    /// image processing and other offscreen clients. The caller owns pass
    /// construction; GPUI never converts its draw commands to 2D primitives.
    /// SubmissionId is handed back to the host for nonblocking fence tracking.
    /// Independent queues must provide GPU-side producer/consumer ordering.
    ///
    /// No CPU fence wait and no swapchain operation is permitted here.
    fn submit_offscreen_graphics(
        &mut self,
        _passes: &[gfx_core::RenderPassCommands<'_>],
        _tags: &[Option<GpuTimestampTag>],
        _queue: OffscreenQueuePreference,
    ) -> Result<Option<gfx_core::SubmissionId>> {
        Err(gfx_core::Error::Unavailable(
            "native offscreen graphics submission is unsupported".into(),
        ))
    }

    /// Ordered submission retaining the immutable producer command identity.
    fn submit_owned_offscreen_batch(
        &mut self, passes: &[gfx_core::RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[gfx_core::RenderCommand]>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<gfx_core::SubmissionId>> {
        if passes.len() != owners.len() || passes.len() != tags.len()
            || (!tables.is_empty() && tables.len() != passes.len())
            || passes.iter().zip(owners).any(|(pass, owner)| !std::ptr::eq(pass.commands, owner.as_ref()))
        {
            return Err(gfx_core::Error::InvalidInput("owned draw stream metadata mismatch".into()));
        }
        if tables.iter().any(Option::is_some) {
            self.submit_sampled_offscreen_batch(passes, tables, &[], tags)
        } else {
            self.submit_offscreen_graphics(passes, tags, OffscreenQueuePreference::OrderedGraphics)
        }
    }

    /// Maximum compact representative span supported by the native owner.
    fn compact_draw_run_limit(&self) -> u32 { 0 }

    /// Submit compact native runs without expanding logical draws.
    fn submit_run_offscreen_batch(
        &mut self, passes: &[gfx_core::RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[gfx_core::RenderCommand]>],
        plans: &[Option<std::sync::Arc<gfx_core::DrawRunPlan>>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<gfx_core::SubmissionId>> {
        if plans.len() != passes.len() || plans.iter().any(Option::is_some) {
            return Err(gfx_core::Error::Unavailable("compact draw runs unsupported".into()));
        }
        self.submit_owned_offscreen_batch(passes, owners, tables, tags)
    }

    /// Optional native GPU draw-count limit for an ordered offscreen pass.
    fn counted_offscreen_limit(&self) -> Option<u32> { None }

    /// Ordered GPU-generated argument/count submission, with no CPU readback.
    fn submit_counted_offscreen_pass(
        &mut self, _pass: &gfx_core::RenderPassCommands<'_>,
        _counts: &[gfx_core::IndirectCountBinding],
    ) -> Result<()> {
        Err(gfx_core::Error::Unavailable("counted offscreen graphics is unsupported".into()))
    }

    /// Ordered counted pass with optional native hardware draw-loop timing.
    fn submit_counted_offscreen_profiled(
        &mut self, pass: &gfx_core::RenderPassCommands<'_>,
        counts: &[gfx_core::IndirectCountBinding], _tag: Option<GpuTimestampTag>,
    ) -> Result<()> {
        self.submit_counted_offscreen_pass(pass, counts)
    }

    /// Submit ordered counted offscreen passes as one native batch.
    fn submit_counted_offscreen_batch(
        &mut self, _passes: &[gfx_core::RenderPassCommands<'_>],
        _counts: &[&[gfx_core::IndirectCountBinding]], _tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<gfx_core::SubmissionId>> {
        Err(gfx_core::Error::Unavailable("batched counted drawing is unsupported".into()))
    }

    /// Ordered native batch with one optional sampled table per pass.
    fn submit_sampled_offscreen_batch(
        &mut self, _passes: &[gfx_core::RenderPassCommands<'_>], _tables: &[Option<BindGroupId>],
        _counts: &[&[gfx_core::IndirectCountBinding]], _tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<gfx_core::SubmissionId>> {
        Err(gfx_core::Error::Unavailable("pass-level sampled tables are unsupported".into()))
    }

    /// Generic native queue lookup, with no GPUI-specific scheduling policy.
    /// A physical queue handle alone does not guarantee that the backend can
    /// submit the requested command type or transition its resources safely.
    fn native_queue_for(&self, _stage: gfx_core::GpuWorkStage) -> Option<gfx_core::GpuQueueId> {
        None
    }

    /// Submit actual Compute commands on the exact native queue and return a
    /// producer fence. Never replace this with a checkpoint on an idle queue.
    /// When `timestamp_tag` is set the backend must record the tag in the
    /// exact producer command list; a missing hardware clock does not permit
    /// inventing a sample.
    fn submit_compute(
        &mut self,
        _submit: gfx_core::ComputeSubmit<'_>,
    ) -> Result<gfx_core::SubmissionId> {
        Err(gfx_core::Error::Unavailable(
            "native queue compute dispatch is unsupported".into(),
        ))
    }

    /// Execute GPU->GPU buffer relocation on a real native Transfer queue.
    /// Returned fence is scoped to that physical queue; the caller must
    /// preserve read/write retirement dependencies until GPU completion.
    fn submit_buffer_copies_on_queue(
        &mut self,
        _queue: gfx_core::GpuQueueId,
        _copies: &[gfx_core::GpuBufferCopy],
    ) -> Result<gfx_core::SubmissionId> {
        Err(gfx_core::Error::Unavailable(
            "native typed Transfer queue submission is unsupported".into(),
        ))
    }

    /// Encode a GPU-side cross-queue wait, returning backend-issued proof.
    fn enqueue_gpu_queue_wait(
        &mut self,
        _target: gfx_core::GpuQueueId,
        _producer: gfx_core::SubmissionId,
    ) -> Result<gfx_core::GpuNativeWaitProof> {
        Err(gfx_core::Error::Unavailable(
            "native GPU queue wait is unsupported".into(),
        ))
    }

    /// Queue an asynchronous native completion checkpoint for the exact queue.
    fn checkpoint_gpu_queue(
        &mut self,
        _queue: gfx_core::GpuQueueId,
    ) -> Result<gfx_core::SubmissionId> {
        Err(gfx_core::Error::Unavailable(
            "native GPU queue checkpoint is unsupported".into(),
        ))
    }

    /// Whether the device actually supports independent, GPU-synchronized
    /// native graphics queue submission. False still permits the ordered
    /// primary graphics queue and never forces a CPU wait.
    fn independent_graphics_queue_available(&self) -> bool {
        false
    }

    /// Physical array-texture limits and end-to-end layered sampling support.
    /// Extensions can plan resource sizes without hard-coding any backend.
    fn texture_array_capabilities(&self) -> gfx_core::TextureArrayCapabilities {
        gfx_core::TextureArrayCapabilities::default()
    }
    /// True 3D texture limits for sampled and writable Froxel volumes.
    fn texture_volume_capabilities(&self) -> gfx_core::TextureVolumeCapabilities {
        gfx_core::TextureVolumeCapabilities::default()
    }

    /// Device-specific uniform/storage buffer offsets and per-binding ranges.
    /// The host forwards the active native device's limits; renderer
    /// extensions must not infer these from a backend name or fixed constants.
    fn buffer_binding_limits(&self) -> gfx_core::BufferBindingLimits {
        gfx_core::BufferBindingLimits::default()
    }

    /// Multisampling and stencil capabilities of the active device.
    ///
    /// Extensions use this single unified query to decide whether to enable
    /// MSAA and stencil paths, independent of the concrete backend.
    fn multisample_capabilities(&self) -> gfx_core::MultisampleCapabilities {
        gfx_core::MultisampleCapabilities::default()
    }

    /// Known native sample-zero location within a top-left-origin pixel.
    fn sample_zero_position(&self, sample_count: u32) -> Option<[f32; 2]> {
        (sample_count == 1).then_some([0.5, 0.5])
    }

    /// Returns the device's optional ordered compute/indirect capabilities.
    fn compute_capabilities(&self) -> gfx_core::ComputeCapabilities {
        gfx_core::ComputeCapabilities::default()
    }

    /// Resource kinds supported by compute bind-group dispatch on this device.
    fn compute_bind_group_capabilities(&self) -> gfx_core::ComputeBindGroupCapabilities {
        gfx_core::ComputeBindGroupCapabilities::default()
    }

    /// Queues GPU buffer compute before subsequent extension draws, without waiting.
    ///
    /// # Errors
    /// Returns `Unavailable` when unsupported, or the backend's validation/dispatch error.
    fn dispatch_compute(&mut self, _dispatch: &gfx_core::ComputeDispatch<'_>) -> Result<()> {
        Err(gfx_core::Error::Unavailable(
            "ordered buffer compute is unsupported".into(),
        ))
    }
    /// Queues ordered compute stages; backends may combine their native submissions.
    /// # Errors
    /// Returns the first backend error; preceding stages may already be queued.
    fn dispatch_compute_batch(
        &mut self,
        dispatches: &[gfx_core::ComputeDispatch<'_>],
    ) -> Result<()> {
        for dispatch in dispatches {
            self.dispatch_compute(dispatch)?;
        }
        Ok(())
    }

    /// Dispatches a compute shader with a native resource set on the GPU owner.
    /// Unsupported texture/sampler bindings return Unavailable rather than
    /// executing a buffer-only shader with incomplete bindings.
    fn dispatch_compute_bind_group(
        &mut self,
        _dispatch: &gfx_core::ComputeBindGroupDispatch,
    ) -> Result<()> {
        Err(gfx_core::Error::Unavailable(
            "compute resource-set dispatch is unsupported".into(),
        ))
    }

    /// Whether the native backend can capture GPU work timestamps without
    /// inserting an additional queue submission or a CPU wait.
    fn gpu_work_timestamps_supported(&self) -> bool {
        false
    }

    /// Tags a compute batch for hardware time measurement when supported.
    fn dispatch_compute_batch_profiled(
        &mut self,
        dispatches: &[gfx_core::ComputeDispatch<'_>],
        _tag: GpuTimestampTag,
    ) -> Result<()> {
        self.dispatch_compute_batch(dispatches)
    }

    /// Submit ordered dispatches with optional independent per-dispatch GPU timing.
    /// Backends may combine submissions; untagged dispatches retain their order.
    fn dispatch_compute_batch_tagged(
        &mut self,
        dispatches: &[gfx_core::ComputeDispatch<'_>],
        tags: &[Option<GpuTimestampTag>],
    ) -> Result<()> {
        if dispatches.len() != tags.len() {
            return Err(gfx_core::Error::InvalidInput("compute tag count mismatch".into()));
        }
        if tags.iter().all(Option::is_none) {
            return self.dispatch_compute_batch(dispatches);
        }
        let mut start = 0;
        for (index, &tag) in tags.iter().enumerate() {
            if let Some(tag) = tag {
                if start < index { self.dispatch_compute_batch(&dispatches[start..index])?; }
                self.dispatch_compute_batch_profiled(&dispatches[index..index + 1], tag)?;
                start = index + 1;
            }
        }
        if start < dispatches.len() { self.dispatch_compute_batch(&dispatches[start..])?; }
        Ok(())
    }

    /// Tags an upload batch for hardware time measurement when supported.
    fn write_buffer_batch_profiled(
        &mut self,
        writes: &[BufferWrite<'_>],
        _tag: GpuTimestampTag,
    ) -> Result<BufferUploadStats> {
        self.write_buffer_batch(writes)
    }

    /// Polls the already-completed native hardware probes; never waits.
    fn drain_gpu_work_timestamps(&mut self, _samples: &mut Vec<GpuTimestampSample>) -> Result<()> {
        Ok(())
    }

    /// Creates a GPU buffer.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the descriptor is invalid or native allocation fails.
    fn create_buffer(&mut self, desc: &BufferDescriptor) -> Result<BufferId>;

    /// Writes bytes to a live GPU buffer.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the buffer is invalid, the write is out of bounds, or upload fails.
    fn write_buffer(&mut self, buffer: BufferId, offset: u64, data: &[u8]) -> Result<()>;

    /// Writes an ordered buffer batch, returning destination upload accounting.
    ///
    /// # Errors
    ///
    /// Returns the first validation or upload error; earlier writes may already have taken effect.
    fn write_buffer_batch(&mut self, writes: &[BufferWrite<'_>]) -> Result<BufferUploadStats>;

    /// Creates a GPU texture.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the descriptor is invalid or native allocation fails.
    fn create_texture(&mut self, desc: &TextureDescriptor) -> Result<TextureId>;

    /// Writes pixels to a live GPU texture.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the texture, region, or data is invalid, or upload fails.
    fn write_texture(&mut self, desc: TextureWriteDescriptor, data: &[u8]) -> Result<()>;

    /// Upload one array-texture layer and mip in native submission order.
    fn write_texture_array_layer(
        &mut self,
        _desc: gfx_core::TextureArrayLayerWriteDescriptor,
        _data: &[u8],
    ) -> Result<()> {
        Err(gfx_core::Error::Unavailable(
            "layered texture uploads are unsupported".into(),
        ))
    }

    /// Upload array slices in order. Earlier writes may take effect on error.
    ///
    /// # Errors
    ///
    /// Returns the first validation or upload error.
    fn write_texture_array_batch(
        &mut self,
        writes: &[(gfx_core::TextureArrayLayerWriteDescriptor, &[u8])],
    ) -> Result<()> {
        for &(desc, data) in writes {
            self.write_texture_array_layer(desc, data)?;
        }
        Ok(())
    }

    /// Writes several texture subresources as one backend upload batch.
    ///
    /// # Errors
    ///
    /// Returns the first error reported by the backend. Earlier writes may have taken effect.
    fn write_texture_batch(&mut self, writes: &[TextureWrite<'_>]) -> Result<()>;

    /// Creates a texture view.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the texture is invalid or the view is unsupported.
    fn create_texture_view(&mut self, desc: &TextureViewDescriptor) -> Result<TextureViewId>;

    /// Creates a sampler.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the sampler descriptor is unsupported.
    fn create_sampler(&mut self, desc: &SamplerDescriptor) -> Result<SamplerId>;

    /// Creates a bind-group layout.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the layout is invalid or unsupported.
    fn create_bind_group_layout(
        &mut self,
        desc: &BindGroupLayoutDescriptor,
    ) -> Result<BindGroupLayoutId>;

    /// Creates a bind group.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the layout or any bound resource is invalid.
    fn create_bind_group(&mut self, desc: &BindGroupDescriptor) -> Result<BindGroupId>;

    /// Native non-uniform sampled-image table capacity. Zero selects the
    /// existing per-material binding path on unsupported backends.
    fn sampled_texture_table_capacity(&self) -> u32 { 0 }

    /// Create a fragment-visible sampled descriptor array layout.
    fn create_sampled_texture_table_layout(&mut self, _capacity: u32) -> Result<BindGroupLayoutId> {
        Err(gfx_core::Error::Unavailable("sampled texture tables are unsupported".into()))
    }

    /// Publish a fully populated immutable descriptor snapshot.
    fn create_sampled_texture_table(&mut self, _layout: BindGroupLayoutId, _views: &[TextureViewId]) -> Result<BindGroupId> {
        Err(gfx_core::Error::Unavailable("sampled texture tables are unsupported".into()))
    }

    /// Fork the current snapshot without modifying pending GPU readers.
    fn fork_sampled_texture_table(&mut self, _source: BindGroupId, _changes: &[(u32, TextureViewId)]) -> Result<BindGroupId> {
        Err(gfx_core::Error::Unavailable("sampled texture tables are unsupported".into()))
    }

    /// Creates a pipeline layout.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the descriptor is invalid or references stale layouts.
    fn create_pipeline_layout(
        &mut self,
        desc: &PipelineLayoutDescriptor,
    ) -> Result<PipelineLayoutId>;

    /// Creates a shader module.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the source is invalid or unsupported by the backend.
    fn create_shader_module(&mut self, desc: &ShaderModuleDescriptor) -> Result<ShaderModuleId>;

    /// Creates a render pass layout.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the descriptor is unsupported.
    fn create_render_pass(&mut self, desc: &RenderPassDescriptor) -> Result<RenderPassId>;

    /// Creates a render pipeline for a viewport extent.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if a referenced handle is invalid or pipeline creation fails.
    fn create_render_pipeline(
        &mut self,
        desc: &RenderPipelineDescriptor,
        viewport_extent: gfx_core::Extent2d,
    ) -> Result<RenderPipelineId>;

    /// Destroys a buffer.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or cannot be retired safely.
    fn destroy_buffer(&mut self, buffer: BufferId) -> Result<()>;

    /// Retires buffers together when the backend supports shared cleanup submissions.
    /// # Errors
    /// Returns the first retirement error; earlier handles may already be invalidated.
    fn destroy_buffer_batch(&mut self, buffers: &[BufferId]) -> Result<()> {
        for &buffer in buffers {
            self.destroy_buffer(buffer)?;
        }
        Ok(())
    }

    /// Destroys a texture.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or cannot be retired safely.
    fn destroy_texture(&mut self, texture: TextureId) -> Result<()>;

    /// Destroys a texture view.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or invalid.
    fn destroy_texture_view(&mut self, view: TextureViewId) -> Result<()>;

    /// Destroys a sampler.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or invalid.
    fn destroy_sampler(&mut self, sampler: SamplerId) -> Result<()>;

    /// Destroys a bind-group layout.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or invalid.
    fn destroy_bind_group_layout(&mut self, layout: BindGroupLayoutId) -> Result<()>;

    /// Destroys a bind group.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or invalid.
    fn destroy_bind_group(&mut self, bind_group: BindGroupId) -> Result<()>;

    /// Destroys a pipeline layout.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or invalid.
    fn destroy_pipeline_layout(&mut self, layout: PipelineLayoutId) -> Result<()>;

    /// Destroys a shader module.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or invalid.
    fn destroy_shader_module(&mut self, shader: ShaderModuleId) -> Result<()>;

    /// Destroys a render pass layout.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or invalid.
    fn destroy_render_pass(&mut self, render_pass: RenderPassId) -> Result<()>;

    /// Destroys a render pipeline.
    ///
    /// # Errors
    ///
    /// Returns [`gfx_core::Error`] if the handle is stale or invalid.
    fn destroy_render_pipeline(&mut self, pipeline: RenderPipelineId) -> Result<()>;
}

impl<T> ExtensionDevice for T
where
    T: ResourceDevice + PipelineDevice + OffscreenSubmissionDevice + gfx_core::SubmissionDevice,
{
    fn submit_offscreen_graphics(
        &mut self,
        passes: &[gfx_core::RenderPassCommands<'_>],
        tags: &[Option<GpuTimestampTag>],
        queue: OffscreenQueuePreference,
    ) -> Result<Option<gfx_core::SubmissionId>> {
        OffscreenSubmissionDevice::submit_offscreen_graphics(self, passes, tags, queue)
    }

    fn submit_owned_offscreen_batch(
        &mut self, passes: &[gfx_core::RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[gfx_core::RenderCommand]>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<gfx_core::SubmissionId>> {
        OffscreenSubmissionDevice::submit_owned_offscreen_batch(self, passes, owners, tables, tags)
    }

    fn compact_draw_run_limit(&self) -> u32 {
        OffscreenSubmissionDevice::compact_draw_run_limit(self)
    }

    fn submit_run_offscreen_batch(
        &mut self, passes: &[gfx_core::RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[gfx_core::RenderCommand]>],
        plans: &[Option<std::sync::Arc<gfx_core::DrawRunPlan>>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<gfx_core::SubmissionId>> {
        OffscreenSubmissionDevice::submit_run_offscreen_batch(self, passes, owners, plans, tables, tags)
    }

    fn counted_offscreen_limit(&self) -> Option<u32> {
        OffscreenSubmissionDevice::counted_offscreen_limit(self)
    }

    fn submit_counted_offscreen_pass(
        &mut self, pass: &gfx_core::RenderPassCommands<'_>,
        counts: &[gfx_core::IndirectCountBinding],
    ) -> Result<()> {
        OffscreenSubmissionDevice::submit_counted_offscreen_pass(self, pass, counts)
    }

    fn submit_counted_offscreen_profiled(
        &mut self, pass: &gfx_core::RenderPassCommands<'_>,
        counts: &[gfx_core::IndirectCountBinding], tag: Option<GpuTimestampTag>,
    ) -> Result<()> {
        OffscreenSubmissionDevice::submit_counted_offscreen_profiled(self, pass, counts, tag)
    }

    fn submit_counted_offscreen_batch(
        &mut self, passes: &[gfx_core::RenderPassCommands<'_>],
        counts: &[&[gfx_core::IndirectCountBinding]], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<gfx_core::SubmissionId>> {
        OffscreenSubmissionDevice::submit_counted_offscreen_batch(self, passes, counts, tags)
    }

    fn submit_sampled_offscreen_batch(
        &mut self, passes: &[gfx_core::RenderPassCommands<'_>], tables: &[Option<BindGroupId>],
        counts: &[&[gfx_core::IndirectCountBinding]], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<gfx_core::SubmissionId>> {
        OffscreenSubmissionDevice::submit_sampled_offscreen_batch(self, passes, tables, counts, tags)
    }

    fn independent_graphics_queue_available(&self) -> bool {
        OffscreenSubmissionDevice::supports_independent_offscreen_graphics(self)
    }

    fn native_queue_for(&self, stage: gfx_core::GpuWorkStage) -> Option<gfx_core::GpuQueueId> {
        gfx_core::SubmissionDevice::independent_queue(self, stage)
    }

    fn submit_compute(
        &mut self,
        submit: gfx_core::ComputeSubmit<'_>,
    ) -> Result<gfx_core::SubmissionId> {
        gfx_core::SubmissionDevice::submit_compute(self, submit)
    }

    fn submit_buffer_copies_on_queue(
        &mut self,
        queue: gfx_core::GpuQueueId,
        copies: &[gfx_core::GpuBufferCopy],
    ) -> Result<gfx_core::SubmissionId> {
        gfx_core::SubmissionDevice::submit_buffer_copies_on_queue(self, queue, copies)
    }

    fn enqueue_gpu_queue_wait(
        &mut self,
        target: gfx_core::GpuQueueId,
        producer: gfx_core::SubmissionId,
    ) -> Result<gfx_core::GpuNativeWaitProof> {
        gfx_core::SubmissionDevice::enqueue_gpu_queue_wait(self, target, producer)
    }

    fn checkpoint_gpu_queue(
        &mut self,
        queue: gfx_core::GpuQueueId,
    ) -> Result<gfx_core::SubmissionId> {
        gfx_core::SubmissionDevice::checkpoint_gpu_queue(self, queue)
    }

    fn texture_array_capabilities(&self) -> gfx_core::TextureArrayCapabilities {
        ResourceDevice::texture_array_capabilities(self)
    }
    fn texture_volume_capabilities(&self) -> gfx_core::TextureVolumeCapabilities {
        ResourceDevice::texture_volume_capabilities(self)
    }

    fn buffer_binding_limits(&self) -> gfx_core::BufferBindingLimits {
        ResourceDevice::buffer_binding_limits(self)
    }

    fn multisample_capabilities(&self) -> gfx_core::MultisampleCapabilities {
        ResourceDevice::multisample_capabilities(self)
    }

    fn sample_zero_position(&self, sample_count: u32) -> Option<[f32; 2]> {
        ResourceDevice::sample_zero_position(self, sample_count)
    }

    fn compute_capabilities(&self) -> gfx_core::ComputeCapabilities {
        ResourceDevice::compute_capabilities(self)
    }

    fn compute_bind_group_capabilities(&self) -> gfx_core::ComputeBindGroupCapabilities {
        ResourceDevice::compute_bind_group_capabilities(self)
    }

    fn dispatch_compute(&mut self, dispatch: &gfx_core::ComputeDispatch<'_>) -> Result<()> {
        ResourceDevice::dispatch_compute(self, dispatch)
    }
    fn dispatch_compute_batch(
        &mut self,
        dispatches: &[gfx_core::ComputeDispatch<'_>],
    ) -> Result<()> {
        ResourceDevice::dispatch_compute_batch(self, dispatches)
    }
    fn dispatch_compute_bind_group(
        &mut self,
        dispatch: &gfx_core::ComputeBindGroupDispatch,
    ) -> Result<()> {
        ResourceDevice::dispatch_compute_bind_group(self, dispatch)
    }
    fn gpu_work_timestamps_supported(&self) -> bool {
        ResourceDevice::gpu_work_timestamps_supported(self)
    }
    fn dispatch_compute_batch_profiled(
        &mut self,
        dispatches: &[gfx_core::ComputeDispatch<'_>],
        tag: GpuTimestampTag,
    ) -> Result<()> {
        ResourceDevice::dispatch_compute_batch_profiled(self, dispatches, tag)
    }
    fn dispatch_compute_batch_tagged(
        &mut self, dispatches: &[gfx_core::ComputeDispatch<'_>],
        tags: &[Option<GpuTimestampTag>],
    ) -> Result<()> {
        ResourceDevice::dispatch_compute_batch_tagged(self, dispatches, tags)
    }
    fn write_buffer_batch_profiled(
        &mut self,
        writes: &[BufferWrite<'_>],
        tag: GpuTimestampTag,
    ) -> Result<BufferUploadStats> {
        ResourceDevice::write_buffer_batch_profiled(self, writes.iter().copied(), tag)
    }
    fn drain_gpu_work_timestamps(&mut self, samples: &mut Vec<GpuTimestampSample>) -> Result<()> {
        ResourceDevice::drain_gpu_work_timestamps(self, samples)
    }
    fn create_buffer(&mut self, desc: &BufferDescriptor) -> Result<BufferId> {
        ResourceDevice::create_buffer(self, desc)
    }

    fn write_buffer(&mut self, buffer: BufferId, offset: u64, data: &[u8]) -> Result<()> {
        ResourceDevice::write_buffer(self, buffer, offset, data)
    }

    fn write_buffer_batch(&mut self, writes: &[BufferWrite<'_>]) -> Result<BufferUploadStats> {
        ResourceDevice::write_buffer_batch(self, writes.iter().copied())
    }

    fn create_texture(&mut self, desc: &TextureDescriptor) -> Result<TextureId> {
        ResourceDevice::create_texture(self, desc)
    }

    fn write_texture(&mut self, desc: TextureWriteDescriptor, data: &[u8]) -> Result<()> {
        ResourceDevice::write_texture(self, desc, data)
    }

    fn write_texture_array_layer(
        &mut self,
        desc: gfx_core::TextureArrayLayerWriteDescriptor,
        data: &[u8],
    ) -> Result<()> {
        ResourceDevice::write_texture_array_layer(self, desc, data)
    }

    fn write_texture_array_batch(
        &mut self,
        writes: &[(gfx_core::TextureArrayLayerWriteDescriptor, &[u8])],
    ) -> Result<()> {
        ResourceDevice::write_texture_array_batch(self, writes)
    }

    fn write_texture_batch(&mut self, writes: &[TextureWrite<'_>]) -> Result<()> {
        ResourceDevice::write_texture_batch(self, writes.iter().copied())
    }

    fn create_texture_view(&mut self, desc: &TextureViewDescriptor) -> Result<TextureViewId> {
        ResourceDevice::create_texture_view(self, desc)
    }

    fn create_sampler(&mut self, desc: &SamplerDescriptor) -> Result<SamplerId> {
        ResourceDevice::create_sampler(self, desc)
    }

    fn create_bind_group_layout(
        &mut self,
        desc: &BindGroupLayoutDescriptor,
    ) -> Result<BindGroupLayoutId> {
        ResourceDevice::create_bind_group_layout(self, desc)
    }

    fn create_bind_group(&mut self, desc: &BindGroupDescriptor) -> Result<BindGroupId> {
        ResourceDevice::create_bind_group(self, desc)
    }

    fn sampled_texture_table_capacity(&self) -> u32 {
        ResourceDevice::sampled_texture_table_capacity(self)
    }

    fn create_sampled_texture_table_layout(&mut self, capacity: u32) -> Result<BindGroupLayoutId> {
        ResourceDevice::create_sampled_texture_table_layout(self, capacity)
    }

    fn create_sampled_texture_table(&mut self, layout: BindGroupLayoutId, views: &[TextureViewId]) -> Result<BindGroupId> {
        ResourceDevice::create_sampled_texture_table(self, layout, views)
    }

    fn fork_sampled_texture_table(&mut self, source: BindGroupId, changes: &[(u32, TextureViewId)]) -> Result<BindGroupId> {
        ResourceDevice::fork_sampled_texture_table(self, source, changes)
    }

    fn create_pipeline_layout(
        &mut self,
        desc: &PipelineLayoutDescriptor,
    ) -> Result<PipelineLayoutId> {
        PipelineDevice::create_pipeline_layout(self, desc)
    }

    fn create_shader_module(&mut self, desc: &ShaderModuleDescriptor) -> Result<ShaderModuleId> {
        PipelineDevice::create_shader_module(self, desc)
    }

    fn create_render_pass(&mut self, desc: &RenderPassDescriptor) -> Result<RenderPassId> {
        PipelineDevice::create_render_pass(self, desc)
    }

    fn create_render_pipeline(
        &mut self,
        desc: &RenderPipelineDescriptor,
        viewport_extent: gfx_core::Extent2d,
    ) -> Result<RenderPipelineId> {
        PipelineDevice::create_render_pipeline(self, desc, viewport_extent)
    }

    fn destroy_buffer(&mut self, buffer: BufferId) -> Result<()> {
        ResourceDevice::destroy_buffer(self, buffer)
    }

    fn destroy_buffer_batch(&mut self, buffers: &[BufferId]) -> Result<()> {
        ResourceDevice::destroy_buffer_batch(self, buffers)
    }

    fn destroy_texture(&mut self, texture: TextureId) -> Result<()> {
        ResourceDevice::destroy_texture(self, texture)
    }

    fn destroy_texture_view(&mut self, view: TextureViewId) -> Result<()> {
        ResourceDevice::destroy_texture_view(self, view)
    }

    fn destroy_sampler(&mut self, sampler: SamplerId) -> Result<()> {
        ResourceDevice::destroy_sampler(self, sampler)
    }

    fn destroy_bind_group_layout(&mut self, layout: BindGroupLayoutId) -> Result<()> {
        ResourceDevice::destroy_bind_group_layout(self, layout)
    }

    fn destroy_bind_group(&mut self, bind_group: BindGroupId) -> Result<()> {
        ResourceDevice::destroy_bind_group(self, bind_group)
    }

    fn destroy_pipeline_layout(&mut self, layout: PipelineLayoutId) -> Result<()> {
        PipelineDevice::destroy_pipeline_layout(self, layout)
    }

    fn destroy_shader_module(&mut self, shader: ShaderModuleId) -> Result<()> {
        PipelineDevice::destroy_shader_module(self, shader)
    }

    fn destroy_render_pass(&mut self, render_pass: RenderPassId) -> Result<()> {
        PipelineDevice::destroy_render_pass(self, render_pass)
    }

    fn destroy_render_pipeline(&mut self, pipeline: RenderPipelineId) -> Result<()> {
        PipelineDevice::destroy_render_pipeline(self, pipeline)
    }
}
