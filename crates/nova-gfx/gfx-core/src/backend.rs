//! Backend capability traits for nova-gfx.
//!
//! These traits are the public contract implemented by concrete nova-gfx
//! backends. They keep backend users generic over Direct3D 11/12, Vulkan, OpenGL,
//! and Metal while preserving static dispatch for hot rendering paths.

use std::time::Duration;

use crate::{
    AsyncCapabilities, BackendKind, BindGroupDescriptor, BindGroupId, BindGroupLayoutDescriptor,
    BindGroupLayoutId, BufferDescriptor, BufferId, BufferUploadStats, BufferWrite,
    CommandEncoderDescriptor, CommandEncoderId, CompositeAlphaMode, DeviceMemoryBudget,
    DrawDescriptor, Error, Extent2d, GpuTimestampSample, GpuTimestampTag, MemoryArchitecture,
    PipelineLayoutDescriptor, PipelineLayoutId, PresentFrameDescriptor, RenderPassCommands,
    RenderPassDescriptor, RenderPassId, RenderPipelineDescriptor, RenderPipelineId, ResourceStats,
    Result, SamplerDescriptor, SamplerId, ShaderModuleDescriptor, ShaderModuleId, SubmissionId,
    SubmissionStatus, SurfaceCapabilities, SurfaceConfig, SurfaceDescriptor, SurfaceId,
    SwapchainId, TextureDescriptor, TextureId, TextureReadback, TextureViewDescriptor,
    TextureViewId, TextureWrite, TextureWriteDescriptor,
};

/// Identifies the graphics API implemented by a backend type.
///
/// Implementors should use this associated constant for diagnostics, adapter
/// selection, and logs. It must describe the concrete backend used by the
/// implementing type.
pub trait Backend {
    /// Graphics API exposed by this backend implementation.
    const BACKEND_KIND: BackendKind;

    /// Returns the adapter name selected when this device was created.
    fn adapter_name(&self) -> &str;
}

/// Complete device contract for a nova-gfx backend.
///
/// This is a convenience trait for call sites that need the full backend API.
/// Prefer narrower traits such as [`ResourceDevice`] or [`PipelineDevice`]
/// on helper functions that only need part of the device surface.
pub trait Device:
    Backend
    + SurfaceDevice
    + ResourceDevice
    + PipelineDevice
    + CommandDevice
    + SubmissionDevice
    + PresentationDevice
    + DiagnosticsDevice
{
}

impl<T> Device for T where
    T: Backend
        + SurfaceDevice
        + ResourceDevice
        + PipelineDevice
        + CommandDevice
        + SubmissionDevice
        + PresentationDevice
        + DiagnosticsDevice
{
}

/// Creates and destroys native window surfaces and swapchains.
///
/// Surface and swapchain handles are owned by the device that created them.
/// Passing a handle to another device, or reusing it after destruction, must
/// return [`Error::InvalidInput`].
pub trait SurfaceDevice {
    /// Backend-defined native presentation target.
    ///
    /// `gfx-core` deliberately does not define the window-handle ABI. Backend
    /// crates or platform adapters choose the concrete target type they support.
    type SurfaceTarget: ?Sized;

    /// Creates a backend surface for a native window.
    ///
    /// The target must be a valid native presentation target for the backend.
    /// The surface does not own that target; callers must keep it alive until
    /// all swapchains and the surface are destroyed.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the target handles are invalid, the platform is
    /// unsupported, or the backend cannot create a presentable surface.
    fn create_surface(
        &mut self,
        target: &Self::SurfaceTarget,
        desc: &SurfaceDescriptor,
    ) -> Result<SurfaceId>;

    /// Creates a swapchain for an existing surface.
    ///
    /// The `surface` handle must have been created by this device and must not
    /// already be destroyed. The returned swapchain is tied to that surface.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the surface handle is invalid, the configuration
    /// is unsupported, or the backend cannot allocate swapchain images.
    fn create_swapchain(
        &mut self,
        surface: SurfaceId,
        config: SurfaceConfig,
    ) -> Result<SwapchainId>;

    /// Polls a retirement point for this swapchain's current native buffers.
    ///
    /// The first call may enqueue a fence/query after earlier rendering and Present work;
    /// subsequent calls reuse it. Returns `false` while that work is pending, without waiting
    /// on the CPU. Later work for another swapchain must not move this retirement point.
    /// Rendering or presenting to this swapchain invalidates the preparation. A successful
    /// resize consumes it; destruction also releases it. This does not resize buffers, publish
    /// geometry, or establish physical scanout completion. Callers must still use matching
    /// scene geometry and serialize native resize/submit/destroy operations on the device owner.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] when nonblocking resize preparation is unsupported,
    /// [`Error::InvalidInput`] for a stale/foreign handle, or a backend error on query failure.
    fn prepare_swapchain_resize(&mut self, _swapchain: SwapchainId) -> Result<bool> {
        Err(Error::Unavailable(
            "nonblocking swapchain resize preparation is unsupported".into(),
        ))
    }

    /// Resizes a swapchain in place, preserving its format, present mode, and alpha mode.
    ///
    /// The new size must be nonzero and within the backend's surface limits. Backends that
    /// cannot resize in place return [`Error::Unavailable`]; callers then recreate the swapchain.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the swapchain is stale or the native resize fails.
    fn resize_swapchain(&mut self, _swapchain: SwapchainId, _size: Extent2d) -> Result<()> {
        Err(Error::Unavailable(
            "in-place swapchain resize is not supported by this backend".into(),
        ))
    }

    /// Recreates a swapchain with a new configuration.
    ///
    /// Returns the handle that owns the new native images. Backends that reconfigure in place
    /// return `swapchain`; backends that replace the native swapchain return a new handle and
    /// retire the old one. The default resizes the native images and keeps the configuration.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the swapchain is stale or the configuration is unsupported.
    fn recreate_swapchain(
        &mut self,
        swapchain: SwapchainId,
        config: SurfaceConfig,
    ) -> Result<SwapchainId> {
        self.resize_swapchain(swapchain, config.size)?;
        Ok(swapchain)
    }

    /// Returns the current native swapchain extent.
    ///
    /// This can differ from the configured extent when the platform window system resolves a
    /// different physical size. Backends without a native extent query return [`Error::Unavailable`].
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the swapchain is stale or the query fails.
    fn swapchain_extent(&self, _swapchain: SwapchainId) -> Result<Extent2d> {
        Err(Error::Unavailable(
            "native swapchain extent query is not supported by this backend".into(),
        ))
    }

    /// Resolves a requested composite alpha mode for this surface.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the surface is stale or capability querying fails.
    fn resolve_composite_alpha(
        &self,
        _surface: SurfaceId,
        requested: CompositeAlphaMode,
    ) -> Result<CompositeAlphaMode> {
        Ok(requested)
    }

    /// Selects the active render viewport and top-left source rectangle used by the next
    /// swapchain presentation.
    ///
    /// This lets a backend retain a larger allocation during live resize while presenting the
    /// current client-sized region at native pixel scale. Backends must render into this active
    /// extent even when their attachment allocation is larger. The extent must be nonzero and no
    /// larger than the configured swapchain extent. Backends that naturally present the active
    /// native surface region may keep the default implementation.
    ///
    /// The selected extent is presented one-to-one when the surface matches the client area. A
    /// native client area that grew ahead of this extent may transiently be covered by the
    /// platform compositor scaling the last presented frame; that is a surface fallback, not a
    /// change to the scene geometry.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the swapchain is stale, the extent is outside its allocation, or the
    /// backend cannot select the requested source region.
    fn set_swapchain_source_extent(
        &mut self,
        _swapchain: SwapchainId,
        _extent: Extent2d,
    ) -> Result<()> {
        Ok(())
    }

    /// Destroys a swapchain created by this device.
    ///
    /// After this call succeeds, the handle must not be used again. Destroying a
    /// surface before its swapchain is backend-invalid and should be rejected.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale, invalid, or still in use by
    /// backend work that cannot be retired.
    fn destroy_swapchain(&mut self, swapchain: SwapchainId) -> Result<()>;

    /// Destroys a surface created by this device.
    ///
    /// After this call succeeds, the handle must not be used again.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale, invalid, or still owns live
    /// swapchain resources.
    fn destroy_surface(&mut self, surface: SurfaceId) -> Result<()>;
}

/// Creates, updates, and destroys GPU resource objects.
///
/// All handles passed to these methods must belong to the same device. Backends
/// should validate descriptors before creating native resources and report bad
/// inputs with [`Error::InvalidInput`].
pub trait ResourceDevice {
    /// Physical limits and *implemented* resource/shader capabilities for
    /// array textures. A limit alone must not enable a rendering path.
    fn texture_array_capabilities(&self) -> crate::TextureArrayCapabilities {
        crate::TextureArrayCapabilities::default()
    }

    /// Native 3D image limits plus implemented sampled/storage descriptor ABI.
    /// Defaults to unsupported. A backend must enable this only when its
    /// create_texture, create_texture_view and bind-group paths are wired.
    fn texture_volume_capabilities(&self) -> crate::TextureVolumeCapabilities {
        crate::TextureVolumeCapabilities::default()
    }

    /// Native buffer binding limits used to plan storage/uniform suballocations.
    /// Backends that cannot report limits return zeros; callers must fail
    /// validation rather than assume a fictional hardware capability.
    fn buffer_binding_limits(&self) -> crate::BufferBindingLimits {
        crate::BufferBindingLimits::default()
    }

    /// Returns optional ordered buffer-compute and indirect-draw support.
    fn compute_capabilities(&self) -> crate::ComputeCapabilities {
        crate::ComputeCapabilities::default()
    }

    /// Advertises which compute resource-set binding kinds are implemented.
    #[must_use]
    fn compute_bind_group_capabilities(&self) -> crate::ComputeBindGroupCapabilities {
        crate::ComputeBindGroupCapabilities::default()
    }

    /// Number of color attachments one render pass may use.
    ///
    /// The trait default is one. Backends that support MRT report their native
    /// limit; callers must also respect [`crate::MAX_COLOR_ATTACHMENTS`].
    #[must_use]
    fn max_color_attachments(&self) -> u32 {
        1
    }

    /// Multisampling and stencil capabilities of the device.
    ///
    /// The trait default reports single-sampling with stencil support. Backends
    /// that support MSAA query and report their native maximum sample count.
    #[must_use]
    fn multisample_capabilities(&self) -> crate::MultisampleCapabilities {
        crate::MultisampleCapabilities::default()
    }

    /// Position of sample zero in top-left-origin pixel coordinates, when known.
    /// A multisampled depth value must be unprojected at this position, not at
    /// the pixel center. Unknown native patterns must not be reported as standard.
    #[must_use]
    fn sample_zero_position(&self, sample_count: u32) -> Option<[f32; 2]> {
        (sample_count == 1).then_some([0.5, 0.5])
    }

    /// Queues buffer compute in device order without waiting or reading results to the CPU.
    /// Writes must be visible to subsequent device operations, including indirect draws.
    ///
    /// # Errors
    /// Returns `Unavailable` when unsupported, `InvalidInput` for invalid bindings/dispatch
    /// sizes, or a backend error. A failed dispatch must not be treated as completed work.
    fn dispatch_compute(&mut self, _dispatch: &crate::ComputeDispatch<'_>) -> Result<()> {
        Err(Error::Unavailable(
            "ordered buffer compute is unsupported".into(),
        ))
    }

    /// Queues one compute dispatch that binds a full resource set. When
    /// [`ComputeBindGroupDispatch::gpu_work_tag`] is set, the backend samples a
    /// native GPU timestamp for the dispatch; it may return no sample if
    /// hardware queries are unsupported, but must execute the dispatch exactly
    /// once rather than estimating host time.
    ///
    /// The default reports `Unavailable`: a backend must opt in once it can bind a compute
    /// resource set, so a caller never silently loses its texture bindings.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] when unsupported, or a validation/backend error.
    fn dispatch_compute_bind_group(
        &mut self,
        _dispatch: &crate::ComputeBindGroupDispatch,
    ) -> Result<()> {
        Err(Error::Unavailable(
            "compute resource-set dispatches are not implemented by this backend".into(),
        ))
    }

    /// Queues ordered compute stages; each stage observes preceding writes.
    /// Backends may record the stages in one native submission. No CPU wait is implied.
    /// # Errors
    /// Returns a validation or backend error; earlier stages may already have been queued.
    fn dispatch_compute_batch(&mut self, dispatches: &[crate::ComputeDispatch<'_>]) -> Result<()> {
        for dispatch in dispatches {
            self.dispatch_compute(dispatch)?;
        }
        Ok(())
    }

    /// Hardware GPU timestamp capability for explicitly tagged native work.
    ///
    /// True means a backend can record timestamps inside the actual GPU
    /// submission, not that a CPU-side API duration is available.
    #[must_use]
    fn gpu_work_timestamps_supported(&self) -> bool {
        false
    }

    /// Dispatches a tagged compute batch. The default performs the work
    /// without claiming a GPU timestamp result.
    ///
    /// # Errors
    /// Propagates a dispatch error. Successful submission is not GPU completion.
    fn dispatch_compute_batch_profiled(
        &mut self,
        dispatches: &[crate::ComputeDispatch<'_>],
        _tag: GpuTimestampTag,
    ) -> Result<()> {
        self.dispatch_compute_batch(dispatches)
    }

    /// Submit ordered dispatches with optional independent per-dispatch GPU timing.
    /// Backends may combine submissions; untagged dispatches retain their order.
    fn dispatch_compute_batch_tagged(
        &mut self,
        dispatches: &[crate::ComputeDispatch<'_>],
        tags: &[Option<GpuTimestampTag>],
    ) -> Result<()> {
        if dispatches.len() != tags.len() {
            return Err(crate::Error::InvalidInput("compute tag count mismatch".into()));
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

    /// Copies a tagged buffer batch. Hardware-capable backends attach
    /// timestamp probes to their existing native upload command list.
    ///
    /// # Errors
    /// Propagates an upload error. The CPU input is consumed before return.
    fn write_buffer_batch_profiled<'a>(
        &mut self,
        writes: impl IntoIterator<Item = BufferWrite<'a>>,
        _tag: GpuTimestampTag,
    ) -> Result<BufferUploadStats> {
        self.write_buffer_batch(writes)
    }

    /// Drains only fence-complete native GPU work samples. Never waits on a
    /// GPU fence or requests a synchronous timestamp readback.
    ///
    /// # Errors
    /// Returns a backend error when querying completed hardware probes fails.
    fn drain_gpu_work_timestamps(&mut self, _output: &mut Vec<GpuTimestampSample>) -> Result<()> {
        Ok(())
    }

    /// Queues GPU pixel copies, ordered before subsequent draws on this device.
    /// Source/destination lifetimes must cover completion; destruction obeys normal submission
    /// retirement. This method does not imply GPU completion and never reads pixels to the CPU.
    /// All rectangles are validated before recording the batch.
    ///
    /// # Errors
    /// Returns InvalidInput for invalid handles/rectangles, Backend for recording failure, or
    /// Unavailable when native texture copying is not implemented.
    /// Alignment the device requires for buffer <-> texture copies.
    ///
    /// The default is tightly packed; backends whose native API pads rows or offsets report
    /// their requirement instead of the caller assuming one.
    fn texture_copy_limits(&self) -> crate::TextureCopyLimits {
        crate::TextureCopyLimits::default()
    }

    /// Queues buffer <-> texture copies in order, without a CPU wait.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] when the backend cannot copy between buffers and
    /// textures, or a validation/backend error.
    fn copy_texture_buffer_batch(&mut self, copies: &[crate::TextureBufferCopy]) -> Result<()> {
        let _ = copies;
        Err(Error::Unavailable(
            "buffer <-> texture copies are not implemented by this backend".into(),
        ))
    }

    /// Queues texture-to-texture copies in order.
    ///
    /// # Errors
    /// Returns the first validation or backend error; earlier copies may already be queued.
    fn copy_texture_batch(&mut self, copies: &[crate::TextureCopy]) -> Result<()> {
        if copies.is_empty() {
            return Ok(());
        }
        Err(Error::Unavailable(
            "GPU texture copy is not implemented".into(),
        ))
    }
    /// Creates a buffer resource.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the descriptor is invalid or native allocation
    /// fails.
    fn create_buffer(&mut self, desc: &BufferDescriptor) -> Result<BufferId>;

    /// Writes bytes into a buffer.
    ///
    /// `buffer` must identify a live CPU-visible or upload-compatible buffer
    /// created by this device. `offset + data.len()` must fit inside the buffer.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is invalid, the write is out of bounds,
    /// or the backend cannot map or stage the upload.
    fn write_buffer(&mut self, buffer: BufferId, offset: u64, data: &[u8]) -> Result<()>;

    /// Writes borrowed buffer updates in order on the device's owning thread.
    ///
    /// Empty writes are ignored. Before returning successfully, source bytes must have been
    /// consumed or copied into backend-owned staging, and uploads must be ordered before
    /// subsequent draws using those destinations. This does not mean GPU work has completed:
    /// destination/staging retirement remains governed by the backend's submission fences.
    /// It does not permit overwriting a buffer still read by an earlier submission; callers
    /// must use the existing resource-slot/fence rules. The default uses the single-write path;
    /// backends may batch native work and must account for any expanded destination writes.
    ///
    /// # Errors
    ///
    /// Returns the first validation or upload error. The operation is not transactional:
    /// earlier writes may have taken effect, so a failed plan must not be marked resident.
    fn write_buffer_batch<'a>(
        &mut self,
        writes: impl IntoIterator<Item = BufferWrite<'a>>,
    ) -> Result<BufferUploadStats> {
        crate::buffer_upload::execute_buffer_batch(writes, |write| {
            self.write_buffer(write.descriptor.buffer, write.descriptor.offset, write.data)?;
            Ok(BufferUploadStats {
                calls: 1,
                bytes: write.data.len() as u64,
            })
        })
    }

    /// Creates a texture resource.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the descriptor is invalid or native allocation
    /// fails.
    fn create_texture(&mut self, desc: &TextureDescriptor) -> Result<TextureId>;

    /// Writes pixel bytes into a texture.
    ///
    /// `desc.texture` must identify a live texture created by this device. The
    /// data layout and source byte slice must cover the requested upload region.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is invalid, the layout is invalid, the
    /// data slice is too short, or the backend cannot stage the upload.
    fn write_texture(&mut self, desc: TextureWriteDescriptor, data: &[u8]) -> Result<()>;

    /// Upload one validated mip slice into a native 2D texture array.
    /// Backends without complete layered resource support fail explicitly.
    fn write_texture_array_layer(
        &mut self,
        _desc: crate::TextureArrayLayerWriteDescriptor,
        _data: &[u8],
    ) -> Result<()> {
        Err(Error::Unavailable(
            "layered array uploads are not implemented".into(),
        ))
    }

    /// Upload array slices in order. Earlier writes may take effect on error.
    ///
    /// # Errors
    ///
    /// Returns the first validation or upload error.
    fn write_texture_array_batch(
        &mut self,
        writes: &[(crate::TextureArrayLayerWriteDescriptor, &[u8])],
    ) -> Result<()> {
        for &(desc, data) in writes {
            self.write_texture_array_layer(desc, data)?;
        }
        Ok(())
    }

    /// Writes a batch of texture uploads in order.
    ///
    /// # Errors
    ///
    /// Returns the first [`Error`] reported by [`Self::write_texture`], or a
    /// backend-specific batch upload error. This operation is not transactional; earlier writes
    /// may have taken effect when a later write fails.
    fn write_texture_batch<'a>(
        &mut self,
        writes: impl IntoIterator<Item = TextureWrite<'a>>,
    ) -> Result<()> {
        for write in writes {
            self.write_texture(write.descriptor, write.data)?;
        }
        Ok(())
    }

    /// Creates a texture view.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the source texture handle is invalid or the view
    /// descriptor is incompatible with the texture.
    fn create_texture_view(&mut self, desc: &TextureViewDescriptor) -> Result<TextureViewId>;

    /// Creates a sampler.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the sampler descriptor is unsupported by the
    /// backend.
    fn create_sampler(&mut self, desc: &SamplerDescriptor) -> Result<SamplerId>;

    /// Creates a bind group layout.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the layout descriptor is invalid or unsupported.
    fn create_bind_group_layout(
        &mut self,
        desc: &BindGroupLayoutDescriptor,
    ) -> Result<BindGroupLayoutId>;

    /// Creates a bind group from live resources.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the layout or any bound resource handle is invalid,
    /// or if bindings do not match the layout.
    fn create_bind_group(&mut self, desc: &BindGroupDescriptor) -> Result<BindGroupId>;

    /// Upper bound for a fragment-visible, non-uniformly indexed sampled
    /// texture descriptor table. Zero means the backend does not support it.
    /// Other resources in the pipeline consume part of this limit.
    fn sampled_texture_table_capacity(&self) -> u32 { 0 }

    /// Create a fragment-only sampled texture array at binding zero.
    /// This is an array of independent D2 images, not a D2Array texture.
    fn create_sampled_texture_table_layout(&mut self, _capacity: u32) -> Result<BindGroupLayoutId> {
        Err(Error::Unavailable("sampled texture descriptor tables are unsupported".into()))
    }

    /// Allocate an immutable table snapshot. Every entry must name a live
    /// sampled color D2 view, including fallback views for unoccupied slots.
    /// The caller retains these resources until all GPU readers complete.
    /// Retire old snapshots using destroy_bind_group; never update a live set.
    fn create_sampled_texture_table(
        &mut self, _layout: BindGroupLayoutId, _views: &[TextureViewId],
    ) -> Result<BindGroupId> {
        Err(Error::Unavailable("sampled texture descriptor tables are unsupported".into()))
    }

    /// Create a new immutable snapshot from an existing table. Changes are
    /// strictly increasing slot indices; unchanged slots preserve their view.
    /// The old set remains live and must be retired separately by the caller.
    fn fork_sampled_texture_table(
        &mut self, _source: BindGroupId, _changes: &[(u32, TextureViewId)],
    ) -> Result<BindGroupId> {
        Err(Error::Unavailable("sampled texture descriptor tables are unsupported".into()))
    }

    /// Destroys a buffer.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale, invalid, or cannot be safely
    /// retired yet.
    fn destroy_buffer(&mut self, buffer: BufferId) -> Result<()>;

    /// Retires buffers after their preceding GPU uses. Backends may share cleanup submissions.
    ///
    /// # Errors
    /// Returns the first retirement error; preceding handles may already be invalidated.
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
    /// Returns [`Error`] if the handle is stale, invalid, or cannot be safely
    /// retired yet.
    fn destroy_texture(&mut self, texture: TextureId) -> Result<()>;

    /// Destroys a texture view.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale or invalid.
    fn destroy_texture_view(&mut self, view: TextureViewId) -> Result<()>;

    /// Destroys a sampler.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale or invalid.
    fn destroy_sampler(&mut self, sampler: SamplerId) -> Result<()>;

    /// Destroys a bind group layout.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale or invalid.
    fn destroy_bind_group_layout(&mut self, layout: BindGroupLayoutId) -> Result<()>;

    /// Destroys a bind group.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale or invalid.
    fn destroy_bind_group(&mut self, bind_group: BindGroupId) -> Result<()>;
}

/// Synchronizes and inspects native texture transfers.
///
/// This capability is separate from [`ResourceDevice`]: rendering can submit uploads without
/// requiring synchronous readback or timestamp support from every backend.
pub trait TextureTransferDevice: ResourceDevice {
    /// Returns whether native GPU timestamp queries are available for texture transfers.
    #[must_use]
    fn supports_transfer_timestamps(&self) -> bool;

    /// Waits until texture transfers submitted before this call have completed.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the backend wait or completion processing fails.
    fn wait_texture_transfers(&mut self) -> Result<()>;

    /// Returns the most recently completed native texture-transfer GPU duration.
    #[must_use]
    fn last_texture_transfer_time(&self) -> Option<Duration>;

    /// Copies mip level zero into tightly packed CPU memory.
    ///
    /// The texture must have [`crate::TextureUsage::COPY_SRC`]. This method waits for earlier
    /// writes before recording the readback copy.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the texture is invalid, lacks copy-source usage, synchronization
    /// fails, or the backend cannot map the readback allocation.
    fn read_texture(&mut self, texture: TextureId) -> Result<TextureReadback>;
}

/// Creates and destroys shader and pipeline objects.
///
/// Pipeline handles and layout handles are device-local. Callers must keep
/// dependent shader modules, render passes, and layouts alive while creating
/// pipelines that reference them.
pub trait PipelineDevice {
    /// Creates a pipeline layout.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the descriptor is invalid or references stale
    /// bind group layouts.
    fn create_pipeline_layout(
        &mut self,
        desc: &PipelineLayoutDescriptor,
    ) -> Result<PipelineLayoutId>;

    /// Creates a shader module.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if shader code is empty or not compatible with the
    /// backend.
    fn create_shader_module(&mut self, desc: &ShaderModuleDescriptor) -> Result<ShaderModuleId>;

    /// Creates a render pass.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the render pass descriptor is unsupported.
    fn create_render_pass(&mut self, desc: &RenderPassDescriptor) -> Result<RenderPassId>;

    /// Creates a render pipeline.
    ///
    /// `viewport_extent` is the size used for fixed-function viewport and
    /// scissor state in backends that bake it into the pipeline.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if any referenced handle is invalid, shader stages do
    /// not match, or the backend cannot create the native pipeline.
    fn create_render_pipeline(
        &mut self,
        desc: &RenderPipelineDescriptor,
        viewport_extent: crate::Extent2d,
    ) -> Result<RenderPipelineId>;

    /// Destroys a pipeline layout.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale or invalid.
    fn destroy_pipeline_layout(&mut self, layout: PipelineLayoutId) -> Result<()>;

    /// Destroys a shader module.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale or invalid.
    fn destroy_shader_module(&mut self, shader: ShaderModuleId) -> Result<()>;

    /// Destroys a render pass.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale or invalid.
    fn destroy_render_pass(&mut self, render_pass: RenderPassId) -> Result<()>;

    /// Destroys a render pipeline.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale or invalid.
    fn destroy_render_pipeline(&mut self, pipeline: RenderPipelineId) -> Result<()>;
}

/// Records and submits explicit command encoder work.
pub trait CommandDevice {
    /// Creates a command encoder.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the backend cannot allocate command recording
    /// resources.
    fn create_command_encoder(
        &mut self,
        desc: &CommandEncoderDescriptor,
    ) -> Result<CommandEncoderId>;

    /// Records one draw pass into a command encoder.
    ///
    /// All handles referenced by `draw` must be live and belong to this device.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the encoder or any referenced resource is invalid,
    /// or if the backend rejects the draw state.
    fn record_draw_desc(&mut self, encoder: CommandEncoderId, draw: DrawDescriptor) -> Result<()>;

    /// Submits a command encoder for execution.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the encoder handle is invalid or queue submission
    /// fails.
    fn submit(&mut self, encoder: CommandEncoderId) -> Result<()>;

    /// Destroys a command encoder.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the handle is stale, invalid, or cannot be safely
    /// retired yet.
    fn destroy_command_encoder(&mut self, encoder: CommandEncoderId) -> Result<()>;
}

/// Tracks deferred GPU submissions.
pub trait SubmissionDevice {
    /// Query a real additional native queue suitable for the requested work
    /// class, if one is independently owned by this device.
    ///
    /// A queue is not exposed merely because an API defines Compute/Transfer
    /// stages: backends must have created the physical queue and its completion
    /// fence. Queue availability does not imply that arbitrary resources can be
    /// shared without transition/ownership barriers.
    fn independent_queue(&self, _stage: crate::GpuWorkStage) -> Option<crate::GpuQueueId> {
        None
    }

    /// GPU-side signal checkpoint on one actual native queue. It proves that
    /// queue's earlier native work finished and does not block the CPU.
    /// Implementations must not submit a checkpoint to some other queue as a
    /// fake completion proof for Compute or Copy.
    fn checkpoint_gpu_queue(&mut self, queue: crate::GpuQueueId) -> Result<SubmissionId> {
        if queue == crate::GpuQueueId::PRIMARY {
            self.checkpoint_ordered_queue(crate::GpuWorkStage::Graphics)
        } else {
            Err(Error::Unavailable(
                "native checkpoint on the requested independent queue is unsupported".into(),
            ))
        }
    }

    /// Submit a nonempty Compute batch on the exact requested NATIVE queue,
    /// returning the native completion submission for that queue. Unlike a
    /// checkpoint this must actually encode and execute each
    /// [`ComputeSubmit::dispatches`] on the requested queue; it must not run
    /// work on PRIMARY and signal another queue.
    ///
    /// When [`ComputeSubmit::timestamp_tag`] is set, the tag is recorded
    /// inside the exact native command list executed on that queue; backends
    /// that cannot measure it run the batch normally, without inventing
    /// CPU-side GPU timing. The returned fence always identifies the actual
    /// producer queue.
    ///
    /// Resource transitions and GPU-side waits remain backend obligations:
    /// callers must not reuse allocations until the returned submission
    /// completes, and a later Graphics consumer requires a real queue wait.
    /// Backends without safe typed command allocators and ownership barriers
    /// return Unavailable instead of silently falling back to PRIMARY.
    fn submit_compute(&mut self, _submit: crate::ComputeSubmit<'_>) -> Result<SubmissionId> {
        Err(Error::Unavailable(
            "native compute command submission on this queue is unavailable".into(),
        ))
    }

    /// Submit actual GPU buffer copies on exactly this native physical
    /// queue. The returned SubmissionId must fence the GPU operations, NOT
    /// a checkpoint on a different queue. The caller declares both CopyRead
    /// and CopyWrite regions for retirement. Backends must perform legal
    /// native state transitions and queue handoffs without a CPU fence wait.
    fn submit_buffer_copies_on_queue(
        &mut self,
        _queue: crate::GpuQueueId,
        _copies: &[crate::GpuBufferCopy],
    ) -> Result<SubmissionId> {
        Err(Error::Unavailable(
            "native GPU-to-GPU transfer queue is unsupported".into(),
        ))
    }

    /// Enqueue an actual device-side wait for a previously accepted producer
    /// submission on a distinct physical queue. This operation must return a
    /// proof only after the backend has successfully encoded the wait on
    /// `target_queue`; a host wait, host order, barrier or fence ID alone is
    /// never sufficient. The producer's completion primitive must remain
    /// valid until the GPU no longer needs the wait.
    ///
    /// Backends that expose no independently synchronized queue MUST return
    /// Unavailable, not a simulated wait. The native consumer submission is
    /// still separate and needs its own completion handle.
    fn enqueue_gpu_queue_wait(
        &mut self,
        _target_queue: crate::GpuQueueId,
        _producer: SubmissionId,
    ) -> Result<crate::GpuNativeWaitProof> {
        Err(Error::Unavailable(
            "explicit GPU-side cross-queue wait is unsupported".into(),
        ))
    }

    /// Enqueue a nonblocking native completion checkpoint AFTER work in the
    /// specified domain has already entered the ordered primary GPU queue.
    ///
    /// The returned SubmissionId proves completion of *all preceding work on
    /// that queue*, not merely command acceptance. It does NOT make any
    /// independent Compute/Transfer queues wait: cross-queue dependencies
    /// require an explicit native semaphore/fence wait and must not use this
    /// method as a substitute. A backend without a real fence returns
    /// Unavailable instead of fabricating a completed submission.
    ///
    /// A caller should checkpoint once per useful batch/retirement epoch,
    /// not per resource or dispatch; no CPU waiting is permitted here.
    fn checkpoint_ordered_queue(&mut self, _stage: crate::GpuWorkStage) -> Result<SubmissionId> {
        Err(Error::Unavailable(
            "native ordered queue checkpoint is unsupported".into(),
        ))
    }

    /// Blocks until all earlier work on this device's graphics queue has completed on the GPU.
    ///
    /// This is a coarse synchronization point for rare operations such as memory reclamation;
    /// normal frame pacing should use submission polling instead. Returning `Ok` must prove GPU
    /// completion, not merely that commands were submitted.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] when the backend cannot prove queue completion, or an error
    /// if the native queue or device fails.
    fn wait_queue_idle(&mut self) -> Result<()> {
        Err(Error::Unavailable(
            "GPU queue completion is not implemented".into(),
        ))
    }

    /// Returns async and threading capabilities for this device.
    #[must_use]
    fn async_capabilities(&self) -> AsyncCapabilities {
        AsyncCapabilities::default()
    }

    /// Submits a command encoder without waiting for GPU completion.
    /// The backend must track a real GPU completion primitive and must not
    /// return a fabricated already-complete submission identifier.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the encoder is invalid, the backend cannot submit
    /// it, or the backend cannot track a deferred submission.
    fn submit_deferred(&mut self, _encoder: CommandEncoderId) -> Result<SubmissionId>
    where
        Self: CommandDevice,
    {
        // Queuing a command buffer cannot prove GPU completion. Only backends
        // with native fence/query tracking may return a SubmissionId.
        Err(Error::Unavailable(
            "deferred GPU submission tracking is not implemented".into(),
        ))
    }

    /// Polls a previously returned submission.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when `submission` is not known to this device.
    fn poll_submission(&mut self, _submission: SubmissionId) -> Result<SubmissionStatus> {
        Err(Error::Unavailable(
            "deferred GPU submission polling is not implemented".into(),
        ))
    }

    /// Poll a specific submission and return its completed frame GPU probe, if any.
    /// Never wait or substitute a different submission's sample. Offscreen and
    /// unsupported submissions return None. A completed probe is consumed once.
    /// # Errors
    /// Returns an error when submission polling fails.
    fn poll_submission_with_frame_timestamps(
        &mut self,
        submission: SubmissionId,
    ) -> Result<(SubmissionStatus, Option<FrameGpuTimestamps>)> {
        Ok((self.poll_submission(submission)?, None))
    }

    /// Registers a one-shot wake for an exact GPU submission, not a swapchain
    /// presentation credit. A wake is a hint to poll the submission's status.
    /// The callback may run before this method returns; it must only enqueue work.
    /// Unsupported backends return false and do not invoke it.
    /// # Errors
    /// Returns an error for an invalid submission or failed native registration.
    fn request_submission_ready(
        &mut self,
        _submission: SubmissionId,
        _callback: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Blocks until a submission has completed.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when waiting fails or the backend reports a failed
    /// submission.
    fn wait_submission(&mut self, submission: SubmissionId) -> Result<()> {
        match self.poll_submission(submission)? {
            SubmissionStatus::Complete => Ok(()),
            SubmissionStatus::Pending => Err(Error::Unavailable(
                "submission wait is not implemented by this backend".to_string(),
            )),
            SubmissionStatus::Failed(error) => Err(Error::Backend(error)),
        }
    }
}

/// Optional explicit per-batch GPU-completion identities for Compute and
/// Transfer. The native operations themselves execute through ResourceDevice;
/// the queue checkpoint only signals their completion on the SAME ordered
/// primary queue. This is an opt-in path: normal high-frequency compute/upload
/// paths retain their existing batch submission with no extra fence overhead.
///
/// Separate asynchronous Compute/Transfer queues require a backend-specific
/// explicit queue + GPU-side wait API, and must not call these helpers under
/// a false primary-queue assumption.
pub trait TrackedGpuWorkDevice: ResourceDevice + SubmissionDevice {
    /// Dispatch one actual compute batch and return its native GPU completion
    /// identity, not a host-side acceptance timestamp. No CPU wait.
    fn dispatch_compute_batch_tracked(
        &mut self,
        dispatches: &[crate::ComputeDispatch<'_>],
    ) -> Result<SubmissionId> {
        if dispatches.is_empty() {
            return Err(Error::InvalidInput("tracked compute batch is empty".into()));
        }
        self.dispatch_compute_batch(dispatches)?;
        self.checkpoint_ordered_queue(crate::GpuWorkStage::Compute)
    }

    /// Upload one native transfer batch and return a completion handle for
    /// precisely the earlier Copy writes on the device's ordered queue.
    /// Upload errors must retain their backend-owned in-flight staging.
    fn write_buffer_batch_tracked(
        &mut self,
        writes: &[BufferWrite<'_>],
    ) -> Result<(BufferUploadStats, SubmissionId)> {
        if writes.is_empty() {
            return Err(Error::InvalidInput(
                "tracked transfer batch is empty".into(),
            ));
        }
        let stats = self.write_buffer_batch(writes.iter().copied())?;
        let completion = self.checkpoint_ordered_queue(crate::GpuWorkStage::Transfer)?;
        Ok((stats, completion))
    }
}
impl<T: ResourceDevice + SubmissionDevice> TrackedGpuWorkDevice for T {}

#[cfg(test)]
mod submission_tests {
    use super::SubmissionDevice;
    use crate::Error;

    struct UnsupportedQueue;
    impl SubmissionDevice for UnsupportedQueue {}

    #[test]
    fn queue_idle_requires_an_explicit_backend_implementation() {
        assert!(matches!(
            UnsupportedQueue.wait_queue_idle(),
            Err(Error::Unavailable(_))
        ));
    }

    #[test]
    fn unknown_submission_cannot_be_reported_complete_by_default() {
        let invalid = crate::SubmissionId::from_parts(0, 0);
        assert!(matches!(
            UnsupportedQueue.poll_submission(invalid),
            Err(Error::Unavailable(_))
        ));
        assert!(matches!(
            UnsupportedQueue.wait_submission(invalid),
            Err(Error::Unavailable(_))
        ));
    }
}

/// Host-side time spent in backend presentation stages.
///
/// Absent or uninstrumented stages (for example, explicit DXGI image acquisition) remain zero.
/// These measurements describe host calls, not GPU execution time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentTimings {
    /// Time waiting for the image's previous in-flight fence.
    pub acquire_fence_wait: Duration,
    /// Time waiting for a swapchain image from `acquire_next_image`.
    pub image_acquire: Duration,
    /// Host time spent allocating the per-frame command pool and buffer.
    pub command_encoder_create: Duration,
    /// Host time spent translating render commands into backend command buffers.
    pub command_record: Duration,
    /// Host time spent resetting the swapchain image fence before submission.
    pub fence_reset: Duration,
    /// Host time spent submitting the graphics queue work.
    pub queue_submit: Duration,
    /// Time waiting for the submitted frame when deferred presentation is disabled.
    pub submission_wait: Duration,
    /// Host time spent in the native presentation queue call.
    pub queue_present: Duration,
    /// Host time spent retiring the encoder and polling deferred resource cleanup.
    pub post_present_cleanup: Duration,
}

/// A result from a presentation attempt that may have been deferred by the surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentedFrame {
    /// GPU submission to track, if this backend uses deferred submission.
    pub submission: Option<SubmissionId>,
    /// Backend-specific host timings when available.
    pub timings: Option<PresentTimings>,
}

/// A presentation attempt has separate GPU submission and WSI outcomes.
/// Even when WSI rejects a submitted frame, its resources remain GPU-owned
/// until the submission completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentOutcome {
    /// No main frame was submitted.
    Skipped,
    /// A frame was submitted and accepted for presentation.
    Presented(PresentedFrame),
    /// GPU work was submitted, but the swapchain must be rebuilt.
    SurfaceOutdated(PresentedFrame),
}

impl PresentOutcome {
    /// Whether WSI accepted the frame under the backend's presentation policy.
    pub fn was_presented(&self) -> bool {
        matches!(self, Self::Presented(_))
    }

    /// GPU ownership is independent of presentation success.
    pub fn frame(&self) -> Option<&PresentedFrame> {
        match self {
            Self::Skipped => None,
            Self::Presented(frame) | Self::SurfaceOutdated(frame) => Some(frame),
        }
    }

    /// Allows synchronous clients to attach measured fence wait duration.
    pub fn frame_mut(&mut self) -> Option<&mut PresentedFrame> {
        match self {
            Self::Skipped => None,
            Self::Presented(frame) | Self::SurfaceOutdated(frame) => Some(frame),
        }
    }
}

/// Native display statistics, separate from GPU execution and CPU submission.
/// A sample can describe an earlier present; clock domains must not be mixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentationFeedback {
    /// DXGI compositor synchronization statistics (not exact scanout time).
    Dxgi {
        /// Number of presents reported by DXGI.
        present_count: u32,
        /// Refresh count associated with the last presented frame.
        present_refresh_count: u32,
        /// Refresh count associated with the synchronization timestamp.
        sync_refresh_count: u32,
        /// Synchronization timestamp in QueryPerformanceCounter ticks.
        sync_qpc_ticks: i64,
    },
    /// VK_GOOGLE_display_timing reports previously displayed FIFO images.
    /// All times are nanoseconds in the WSI monotonic clock domain.
    Vulkan {
        /// Application-provided presentation identifier.
        present_id: u32,
        /// Actual presentation timestamp in the native clock domain, in nanoseconds.
        actual_present_ns: u64,
        /// Earliest presentation timestamp reported by the presentation engine, in nanoseconds.
        earliest_present_ns: u64,
        /// Time margin reported by the presentation engine, in nanoseconds.
        present_margin_ns: u64,
        /// Reported refresh interval in nanoseconds, when available.
        refresh_duration_ns: Option<u64>,
    },
    /// Wayland compositor presentation-time feedback for a committed surface.
    /// The timestamp belongs to clock_id; a zero/unknown refresh is not a fixed rate.
    Wayland {
        /// Clock identifier advertised by the Wayland presentation protocol.
        clock_id: u32,
        /// Actual presentation timestamp in the native clock domain, in nanoseconds.
        actual_present_ns: u64,
        /// Reported refresh interval in nanoseconds, when available.
        refresh_duration_ns: Option<u64>,
        /// Compositor-reported presentation sequence.
        sequence: u64,
    },
}

/// Provides swapchain presentation and offscreen render helpers.
///
/// These are the normalized frame APIs. Backend-specific acquire/present
/// synchronization stays inside each backend crate.
pub trait PresentationDevice {
    /// True when a nonempty attachment clear rectangle and every draw's
    /// contained scissor guarantee preservation of all pixels outside it.
    /// Shared physical raster pages require this stronger contract.
    fn exact_offscreen_region_clear_supported(&self) -> bool { false }

    /// Returns the latest native presentation statistics, if supported and available.
    /// Must not wait for presentation completion; unavailable/disjoint samples return None.
    fn presentation_feedback(&self, _swapchain: SwapchainId) -> Option<PresentationFeedback> {
        None
    }

    /// Adjusts the native presentation queue limit without recreating the swapchain.
    /// Returns the applied limit, or None if unsupported. Distinct from GPU resource slots.
    /// Call on the device owner between frames. Never replace the native readiness handle.
    /// # Errors
    /// Returns a native error or an invalid swapchain error.
    fn set_frame_latency_limit(&mut self, _swapchain: SwapchainId, _requested: u32) -> Result<Option<u32>> {
        Ok(None)
    }

    /// Registers a one-shot notification that this swapchain can accept a frame.
    ///
    /// `Ok(true)` means registration was accepted. The callback may run before this
    /// method returns and runs at most once; replacement, resize or destruction may
    /// cancel it. A new registration replaces an earlier pending registration for
    /// the same swapchain. `Ok(false)` means unsupported and does not invoke it.
    /// The callback must only enqueue work: it must not call the device or wait for
    /// its owner, because cancellation may drain it while the owner holds the device.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale swapchain or failed native registration. An
    /// unsuccessful registration does not invoke the supplied callback.
    fn request_frame_ready(
        &mut self,
        _swapchain: SwapchainId,
        _callback: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Reports swapchain presentation facilities, separate from device submission capabilities.
    ///
    /// Backends reporting partial presentation must keep every rotating back buffer coherent, restrict rendering
    /// to the effective changed region, and pass that same region to the native presentation API.
    ///
    /// Unsupported facilities and stale swapchain IDs return default capabilities.
    fn surface_capabilities(&self, _swapchain: SwapchainId) -> SurfaceCapabilities {
        SurfaceCapabilities::default()
    }

    /// Returns whether the swapchain can accept another frame without blocking the caller.
    ///
    /// Backends whose native presentation would park until a frame slot becomes available
    /// return `false` so the caller can defer the frame instead of blocking its owner thread.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the swapchain is stale or the native readiness query fails.
    fn poll_present_readiness(&mut self, _swapchain: SwapchainId) -> Result<bool> {
        Ok(true)
    }

    /// Releases a stalled native presentation-readiness wait for one retry.
    ///
    /// Flip-model DXGI swapchains can stop signaling frame readiness while the window is
    /// occluded without reporting occlusion. A bounded owner-side fallback uses this to let
    /// the next readiness query attempt presentation again. Normal pacing keeps using the
    /// native signal; backends without such a wait return `Ok(false)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the swapchain is stale or the native state update fails.
    fn reset_present_readiness(&mut self, _swapchain: SwapchainId) -> Result<bool> {
        Ok(false)
    }

    /// Stretches the swapchain's composited content over a surface larger than its buffers.
    ///
    /// `scale` holds the new surface size divided by the current buffer size; `None` resets to
    /// identity. Compositor-backed swapchains use this between a native surface resize and the
    /// next buffer resize so the previous frame keeps covering the surface. Backends without
    /// such a visual ignore the request.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the backend fails to apply or reset the stretch.
    fn set_content_stretch(
        &mut self,
        _swapchain: SwapchainId,
        _scale: Option<[f32; 2]>,
    ) -> Result<()> {
        Ok(())
    }

    /// Presents the previously submitted frame over a new native extent without rendering.
    ///
    /// A native client area can grow ahead of the next buffer resize. Backends whose
    /// compositor already scales the last presented frame over that strip keep the
    /// default `Unavailable` result. A capable backend copies its previous swapchain
    /// image one-to-one and extends its edges into the newly exposed strip, so the window
    /// never exposes undefined black pixels and no text is resampled.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] when the backend cannot reuse the previous frame, or a
    /// native error when the presentation fails.
    fn present_previous_frame(&mut self, _swapchain: SwapchainId, _target: Extent2d) -> Result<()> {
        Err(Error::Unavailable(
            "previous-frame presentation is not supported by this backend".into(),
        ))
    }

    /// Records commands into a swapchain image and presents it.
    ///
    /// A backend may skip presentation, for example when the swapchain has no drawable
    /// image, and return `Ok(None)`.
    ///
    /// A returned [`PresentedFrame::submission`] tracks GPU completion when the backend
    /// supports deferred submission. Callers must wait for or track it before reusing frame
    /// resources.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when image acquisition, command recording, submission, or
    /// presentation fails.
    fn render_and_present(
        &mut self,
        frame: &PresentFrameDescriptor<'_>,
    ) -> Result<Option<PresentedFrame>>;

    /// Tracks GPU work even when the surface rejects a submitted present.
    ///
    /// Callers must retain any returned submission until completion, regardless
    /// of whether `was_presented()` is true. Backends without a distinct
    /// recoverable WSI outcome retain their existing presentation behavior.
    ///
    /// # Errors
    /// Returns an error if presentation cannot proceed.
    fn render_and_present_tracked(
        &mut self,
        frame: &PresentFrameDescriptor<'_>,
    ) -> Result<PresentOutcome> {
        Ok(match self.render_and_present(frame)? {
            Some(frame) => PresentOutcome::Presented(frame),
            None => PresentOutcome::Skipped,
        })
    }

    /// Present an immutable producer-owned command stream. The allocation
    /// identity allows native backends to retain command encoding plans
    /// without hashing or comparing every draw. Resource IDs, attachment
    /// state and submission lifetimes must still be validated by the backend.
    /// The default preserves tracked presentation, including rejected WSI
    /// presents with accepted GPU work.
    fn render_and_present_owned(
        &mut self,
        frame: &PresentFrameDescriptor<'_>,
        owner: &std::sync::Arc<[crate::RenderCommand]>,
    ) -> Result<PresentOutcome> {
        if !std::ptr::eq(frame.commands, owner.as_ref()) {
            return Err(Error::InvalidInput("owned present stream identity mismatch".into()));
        }
        self.render_and_present_tracked(frame)
    }

    /// Records one offscreen render pass.
    ///
    /// Backends that support deferred offscreen completion may override
    /// [`Self::render_to_textures`] instead. The default returns [`Error::Unavailable`].
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the pass cannot be recorded or submitted.
    fn render_to_texture(&mut self, _pass: &RenderPassCommands<'_>) -> Result<()> {
        Err(Error::Unavailable(
            "offscreen rendering is not supported by this backend".into(),
        ))
    }

    /// Native GPU count-buffer draws without CPU count readback.
    fn indirect_draw_count_limit(&self) -> Option<u32> {
        None
    }

    /// Submit one ordered offscreen pass with GPU count bindings. Bindings
    /// must be strictly ordered by command index and refer to indirect commands.
    /// The producer must publish a dense argument array and count before this
    /// pass; existing queue dependency and INDIRECT access rules still apply.
    /// Unsupported devices fail closed rather than drawing an incorrect count.
    fn render_to_texture_counted(
        &mut self, pass: &RenderPassCommands<'_>, counts: &[crate::IndirectCountBinding],
    ) -> Result<()> {
        if counts.is_empty() {
            return self.render_to_texture(pass);
        }
        Err(Error::Unavailable("GPU indirect count is unsupported by this backend".into()))
    }

    /// Counted draw with optional native draw-loop timing. Default backends
    /// may execute without reporting a sample, never invent a CPU duration.
    fn render_to_texture_counted_profiled(
        &mut self, pass: &RenderPassCommands<'_>, counts: &[crate::IndirectCountBinding],
        _tag: Option<GpuTimestampTag>,
    ) -> Result<()> {
        self.render_to_texture_counted(pass, counts)
    }

    /// Ordered batch with positional count tables and native timing tags.
    fn render_to_textures_counted_profiled(
        &mut self, passes: &[RenderPassCommands<'_>], counts: &[&[crate::IndirectCountBinding]],
        tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        if passes.len() != counts.len() || passes.len() != tags.len() {
            return Err(Error::InvalidInput("counted pass metadata length mismatch".into()));
        }
        if counts.iter().any(|table| !table.is_empty()) {
            return Err(Error::Unavailable("batched counted drawing is unsupported".into()));
        }
        self.render_to_textures_on_queue(passes, tags, OffscreenQueuePreference::OrderedGraphics)
    }

    /// Ordered batch whose per-pass sampled image table is bound at set one.
    /// Commands contain only set zero for a pass with a shared table.
    /// Empty metadata means no shared tables/counts. Backends must reject
    /// unsupported nonempty shared tables before submitting any work.
    fn render_to_textures_sampled_profiled(
        &mut self, passes: &[RenderPassCommands<'_>], tables: &[Option<BindGroupId>],
        counts: &[&[crate::IndirectCountBinding]], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        if (!tables.is_empty() && tables.len() != passes.len())
            || (!counts.is_empty() && counts.len() != passes.len()) || tags.len() != passes.len()
        {
            return Err(Error::InvalidInput("sampled pass metadata length mismatch".into()));
        }
        if tables.iter().any(Option::is_some) {
            return Err(Error::Unavailable("pass-level sampled tables are unsupported".into()));
        }
        if counts.is_empty() {
            self.render_to_textures_on_queue(passes, tags, OffscreenQueuePreference::OrderedGraphics)
        } else {
            self.render_to_textures_counted_profiled(passes, counts, tags)
        }
    }

    /// Submit immutable producer-owned command streams on the ordered queue.
    /// The parallel owner array proves allocation identity for reusable run plans.
    /// Backends without native run support preserve the ordinary submission path.
    fn render_to_textures_owned_profiled(
        &mut self, passes: &[RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[crate::RenderCommand]>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        if passes.len() != owners.len() || passes.iter().zip(owners)
            .any(|(pass, owner)| !std::ptr::eq(pass.commands, owner.as_ref()))
        {
            return Err(Error::InvalidInput("owned draw stream identity mismatch".into()));
        }
        self.render_to_textures_sampled_profiled(passes, tables, &[], tags)
    }

    /// Maximum contiguous portable draw span accepted by the compact run ABI.
    /// Zero means the backend does not support representative commands.
    fn compact_draw_run_limit(&self) -> u32 { 0 }

    /// Submit representative commands and their validated run lengths. A
    /// backend must reject unsupported plans before executing any work.
    fn render_to_textures_runs_profiled(
        &mut self, passes: &[RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[crate::RenderCommand]>],
        plans: &[Option<std::sync::Arc<crate::DrawRunPlan>>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        if plans.len() != passes.len() || plans.iter().any(Option::is_some) {
            return Err(Error::Unavailable("compact draw runs unsupported".into()));
        }
        self.render_to_textures_owned_profiled(passes, owners, tables, tags)
    }

    /// Records ordered offscreen render passes.
    ///
    /// The default submits each pass separately and returns `None`. Backends may batch the
    /// passes into one submission while preserving their order and load behavior.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when any pass cannot be recorded or submitted.
    fn render_to_textures(
        &mut self,
        passes: &[RenderPassCommands<'_>],
    ) -> Result<Option<SubmissionId>> {
        for pass in passes {
            self.render_to_texture(pass)?;
        }
        Ok(None)
    }

    /// Records ordered offscreen render passes with optional per-pass GPU
    /// timestamp tags. Tags align positionally with passes; unsupported
    /// devices still render without claiming hardware samples. The default
    /// ignores tags and submits each pass separately.
    ///
    /// # Errors
    /// Returns InvalidInput for mismatched lengths or a native backend error.
    fn render_to_textures_on_queue(
        &mut self,
        passes: &[RenderPassCommands<'_>],
        tags: &[Option<GpuTimestampTag>],
        _queue: OffscreenQueuePreference,
    ) -> Result<Option<SubmissionId>> {
        if passes.len() != tags.len() {
            return Err(Error::InvalidInput(
                "GPU timing tag/pass count mismatch".into(),
            ));
        }
        self.render_to_textures(passes)
    }

    /// Whether the native implementation can alternate normal offscreen
    /// Graphics submissions and compute resource-set dispatches on its primary
    /// owner queue with correct resource transitions and GPU-side visibility.
    ///
    /// This is not an independent async-compute queue. No CPU fence waits may
    /// be inserted between stages. The default is fail-closed so a backend
    /// cannot silently execute Compute before a queued graphics producer.
    fn ordered_mixed_graphics_compute_supported(&self) -> bool {
        false
    }

    /// True only if this device owns an actual second native GRAPHICS queue
    /// and implements device-side producer/consumer synchronization.
    /// DX11/OpenGL and unsupported Vulkan adapters report false.
    fn independent_graphics_queue_available(&self) -> bool {
        false
    }

    /// Submit offscreen graphics producers without taking over GUI
    /// presentation. With [`OffscreenQueuePreference::IndependentGraphicsIfAvailable`]
    /// a backend must signal native producer completion and queue a GPU-side
    /// wait before the host's next graphics submission; the returned
    /// SubmissionId must cover that consumer-side dependency, so normal
    /// resource-retirement fences remain valid. The default is the ordered
    /// same-queue path, not an unsafe second-thread emulation.
    fn render_to_textures_independent(
        &mut self,
        passes: &[RenderPassCommands<'_>],
        tags: &[Option<GpuTimestampTag>],
        queue: OffscreenQueuePreference,
    ) -> Result<Option<SubmissionId>> {
        self.render_to_textures_on_queue(passes, tags, queue)
    }
}

/// Preferred queue placement for GPU-only offscreen production.
///
/// This is a hint, not a request to create a second device or to wait for
/// graphics completion on the CPU. Backends fall back to their primary queue
/// when an independent graphics queue cannot guarantee producer/consumer
/// visibility through native synchronization.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OffscreenQueuePreference {
    /// Execute offscreen passes on the primary ordered graphics queue.
    #[default]
    OrderedGraphics,
    /// Use a separate native graphics queue only when the backend can
    /// guarantee GPU-side producer/consumer synchronization; otherwise
    /// transparently fall back to the ordered primary graphics queue.
    IndependentGraphicsIfAvailable,
}

/// General-purpose offscreen Graphics submission API, independent of any GUI
/// framework or 3D scene library. This small capability sits above backend
/// command recording and below rendering engines.
///
/// The input commands reference existing native GPU buffers, pipelines and
/// render targets. They are not converted to GUI primitives. Return values
/// describe native queue acceptance, NOT GPU fence completion.
pub trait OffscreenSubmissionDevice {
    /// Submit native offscreen work without a CPU fence wait.
    ///
    /// Passes and timestamp tags are positional. A backend incapable of
    /// recording GPU timestamps still executes the passes, without inventing
    /// CPU time in place of hardware measurements.
    fn submit_offscreen_graphics(
        &mut self,
        passes: &[RenderPassCommands<'_>],
        tags: &[Option<GpuTimestampTag>],
        queue: OffscreenQueuePreference,
    ) -> Result<Option<SubmissionId>>;

    /// Ordered submission retaining the immutable producer snapshot identity.
    fn submit_owned_offscreen_batch(
        &mut self, passes: &[RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[crate::RenderCommand]>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        if passes.len() != owners.len() || passes.len() != tags.len()
            || (!tables.is_empty() && tables.len() != passes.len())
            || passes.iter().zip(owners).any(|(pass, owner)| !std::ptr::eq(pass.commands, owner.as_ref()))
        {
            return Err(Error::InvalidInput("owned draw stream metadata mismatch".into()));
        }
        if tables.iter().any(Option::is_some) {
            self.submit_sampled_offscreen_batch(passes, tables, &[], tags)
        } else {
            self.submit_offscreen_graphics(passes, tags, OffscreenQueuePreference::OrderedGraphics)
        }
    }

    /// Maximum portable compact draw run length accepted by the native owner.
    fn compact_draw_run_limit(&self) -> u32 { 0 }

    /// Ordered offscreen representative stream submission.
    fn submit_run_offscreen_batch(
        &mut self, passes: &[RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[crate::RenderCommand]>],
        plans: &[Option<std::sync::Arc<crate::DrawRunPlan>>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        if plans.len() != passes.len() || plans.iter().any(Option::is_some) {
            return Err(Error::Unavailable("compact draw runs unsupported".into()));
        }
        self.submit_owned_offscreen_batch(passes, owners, tables, tags)
    }

    /// Maximum native GPU-generated draw count for ordered offscreen passes.
    fn counted_offscreen_limit(&self) -> Option<u32> { None }

    /// Submit an ordered pass consuming a GPU-generated dense count table.
    fn submit_counted_offscreen_pass(
        &mut self, _pass: &RenderPassCommands<'_>, _counts: &[crate::IndirectCountBinding],
    ) -> Result<()> {
        Err(Error::Unavailable("counted offscreen graphics is unsupported".into()))
    }

    /// Ordered counted pass with optional native timing.
    fn submit_counted_offscreen_profiled(
        &mut self, pass: &RenderPassCommands<'_>, counts: &[crate::IndirectCountBinding],
        _tag: Option<GpuTimestampTag>,
    ) -> Result<()> {
        self.submit_counted_offscreen_pass(pass, counts)
    }

    /// Submit multiple counted passes on the ordered graphics queue.
    fn submit_counted_offscreen_batch(
        &mut self, passes: &[RenderPassCommands<'_>], counts: &[&[crate::IndirectCountBinding]],
        tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        if passes.len() != counts.len() || passes.len() != tags.len() {
            return Err(Error::InvalidInput("counted pass metadata length mismatch".into()));
        }
        if counts.iter().any(|table| !table.is_empty()) {
            return Err(Error::Unavailable("batched counted drawing is unsupported".into()));
        }
        self.submit_offscreen_graphics(passes, tags, OffscreenQueuePreference::OrderedGraphics)
    }

    /// Ordered native graphics with a sampled table shared by all draws in each pass.
    fn submit_sampled_offscreen_batch(
        &mut self, _passes: &[RenderPassCommands<'_>], _tables: &[Option<BindGroupId>],
        _counts: &[&[crate::IndirectCountBinding]], _tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        Err(Error::Unavailable("pass-level sampled tables are unsupported".into()))
    }

    /// Hardware-supported independent native graphics-queue availability.
    fn supports_independent_offscreen_graphics(&self) -> bool;
}

impl<T: PresentationDevice> OffscreenSubmissionDevice for T {
    fn submit_offscreen_graphics(
        &mut self,
        passes: &[RenderPassCommands<'_>],
        tags: &[Option<GpuTimestampTag>],
        queue: OffscreenQueuePreference,
    ) -> Result<Option<SubmissionId>> {
        if passes.len() != tags.len() {
            return Err(Error::InvalidInput(
                "native offscreen pass/timestamp tag count mismatch".into(),
            ));
        }
        let independent = queue == OffscreenQueuePreference::IndependentGraphicsIfAvailable
            && PresentationDevice::independent_graphics_queue_available(self);
        if independent {
            PresentationDevice::render_to_textures_independent(self, passes, tags, queue)
        } else {
            PresentationDevice::render_to_textures_on_queue(self, passes, tags, queue)
        }
    }

    fn submit_owned_offscreen_batch(
        &mut self, passes: &[RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[crate::RenderCommand]>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        PresentationDevice::render_to_textures_owned_profiled(self, passes, owners, tables, tags)
    }

    fn compact_draw_run_limit(&self) -> u32 {
        PresentationDevice::compact_draw_run_limit(self)
    }

    fn submit_run_offscreen_batch(
        &mut self, passes: &[RenderPassCommands<'_>],
        owners: &[std::sync::Arc<[crate::RenderCommand]>],
        plans: &[Option<std::sync::Arc<crate::DrawRunPlan>>],
        tables: &[Option<BindGroupId>], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        PresentationDevice::render_to_textures_runs_profiled(self, passes, owners, plans, tables, tags)
    }

    fn counted_offscreen_limit(&self) -> Option<u32> {
        PresentationDevice::indirect_draw_count_limit(self)
    }

    fn submit_counted_offscreen_pass(
        &mut self, pass: &RenderPassCommands<'_>, counts: &[crate::IndirectCountBinding],
    ) -> Result<()> {
        PresentationDevice::render_to_texture_counted(self, pass, counts)
    }

    fn submit_counted_offscreen_profiled(
        &mut self, pass: &RenderPassCommands<'_>, counts: &[crate::IndirectCountBinding],
        tag: Option<GpuTimestampTag>,
    ) -> Result<()> {
        PresentationDevice::render_to_texture_counted_profiled(self, pass, counts, tag)
    }

    fn submit_counted_offscreen_batch(
        &mut self, passes: &[RenderPassCommands<'_>], counts: &[&[crate::IndirectCountBinding]],
        tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        PresentationDevice::render_to_textures_counted_profiled(self, passes, counts, tags)
    }

    fn submit_sampled_offscreen_batch(
        &mut self, passes: &[RenderPassCommands<'_>], tables: &[Option<BindGroupId>],
        counts: &[&[crate::IndirectCountBinding]], tags: &[Option<GpuTimestampTag>],
    ) -> Result<Option<SubmissionId>> {
        PresentationDevice::render_to_textures_sampled_profiled(self, passes, tables, counts, tags)
    }

    fn supports_independent_offscreen_graphics(&self) -> bool {
        PresentationDevice::independent_graphics_queue_available(self)
    }
}

#[cfg(test)]
mod offscreen_submission_tests {
    use super::*;
    use crate::LoadOp;

    #[derive(Default)]
    struct MockDevice {
        independent: bool,
        route: Vec<&'static str>,
    }

    impl PresentationDevice for MockDevice {
        fn render_and_present(
            &mut self,
            _frame: &PresentFrameDescriptor<'_>,
        ) -> Result<Option<PresentedFrame>> {
            Err(Error::Unavailable("mock device has no swapchain".into()))
        }
        fn independent_graphics_queue_available(&self) -> bool {
            self.independent
        }
        fn render_to_textures(
            &mut self,
            _passes: &[RenderPassCommands<'_>],
        ) -> Result<Option<SubmissionId>> {
            self.route.push("primary");
            Ok(None)
        }
        fn render_to_textures_on_queue(
            &mut self,
            _passes: &[RenderPassCommands<'_>],
            _tags: &[Option<GpuTimestampTag>],
            queue: OffscreenQueuePreference,
        ) -> Result<Option<SubmissionId>> {
            self.route
                .push(if queue == OffscreenQueuePreference::OrderedGraphics {
                    "primary-profiled"
                } else {
                    "primary"
                });
            Ok(None)
        }
        fn render_to_textures_independent(
            &mut self,
            _passes: &[RenderPassCommands<'_>],
            _tags: &[Option<GpuTimestampTag>],
            _queue: OffscreenQueuePreference,
        ) -> Result<Option<SubmissionId>> {
            self.route.push(if _tags.iter().any(Option::is_some) {
                "independent-profiled"
            } else {
                "independent"
            });
            Ok(None)
        }
    }

    #[test]
    fn owned_present_rejects_nonidentical_command_allocation() {
        let owner: std::sync::Arc<[crate::RenderCommand]> = vec![crate::RenderCommand::Draw(crate::DrawCommand {
            pipeline: RenderPipelineId::from_parts(1, 1),
            bind_groups: Default::default(),
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
            scissor: None,
        })].into();
        let copy: std::sync::Arc<[crate::RenderCommand]> = owner.to_vec().into();
        let frame = PresentFrameDescriptor {
            swapchain: crate::SwapchainId::from_parts(1, 1),
            render_pass: RenderPassId::from_parts(1, 1),
            commands: owner.as_ref(),
            color_load_op: LoadOp::Load,
            depth_attachment: None,
            present_region: None,
        };
        let mut device = MockDevice::default();
        assert!(matches!(device.render_and_present_owned(&frame, &copy), Err(Error::InvalidInput(_))));
        assert!(matches!(device.render_and_present_owned(&frame, &owner), Err(Error::Unavailable(_))));
    }

    #[test]
    fn queue_preference_never_forces_unsupported_async_graphics() {
        let mut device = MockDevice::default();
        OffscreenSubmissionDevice::submit_offscreen_graphics(
            &mut device,
            &[],
            &[],
            OffscreenQueuePreference::IndependentGraphicsIfAvailable,
        )
        .unwrap();
        assert_eq!(device.route, ["primary"]);
        device.independent = true;
        OffscreenSubmissionDevice::submit_offscreen_graphics(
            &mut device,
            &[],
            &[],
            OffscreenQueuePreference::IndependentGraphicsIfAvailable,
        )
        .unwrap();
        assert_eq!(device.route, ["primary", "independent"]);
    }

    #[test]
    fn timestamped_native_offscreen_work_uses_the_profiling_path() {
        let pass = RenderPassCommands {
            color_attachments: &[],
            render_pass: RenderPassId::from_parts(1, 1),
            commands: &[],
            color_load_op: LoadOp::Load,
            clear_region: None,
            viewport: None,
            depth_attachment: None,
            resolve_target: None,
        };
        let tag = Some(GpuTimestampTag {
            batch_id: 17,
            stage: crate::GpuTimestampStage::DrawIndirect,
        });
        let mut device = MockDevice::default();
        device.independent = true;
        OffscreenSubmissionDevice::submit_offscreen_graphics(
            &mut device,
            std::slice::from_ref(&pass),
            &[tag],
            OffscreenQueuePreference::IndependentGraphicsIfAvailable,
        )
        .unwrap();
        assert_eq!(device.route, ["independent-profiled"]);
        assert!(matches!(
            OffscreenSubmissionDevice::submit_offscreen_graphics(
                &mut device,
                std::slice::from_ref(&pass),
                &[],
                OffscreenQueuePreference::OrderedGraphics,
            ),
            Err(Error::InvalidInput(_)),
        ));
    }
}

/// GPU timestamp range of one submitted frame's render work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameGpuTimestamps {
    /// GPU ticks between the frame's start and end probes.
    pub duration_ticks: u64,
    /// GPU timer frequency in ticks per second; zero when the backend cannot
    /// report one.
    pub frequency: u64,
}

/// Provides backend resource diagnostics.
pub trait DiagnosticsDevice {
    /// Relocates live resources during explicit owner-thread memory maintenance, retaining public
    /// resource IDs and contents. Implementations may wait at this maintenance boundary; callers
    /// must not run this on the ordinary draw hot path. Unsubmitted encoders prohibit relocation.
    /// Driver-managed backends return an empty report: they cannot relocate driver heaps.
    ///
    /// # Errors
    /// Returns a backend error for allocation, GPU copy or synchronization failure. Implementations
    /// must preserve old resources when preparing replacement allocations fails.
    fn compact_memory(&mut self) -> Result<crate::MemoryCompactReport> {
        Ok(crate::MemoryCompactReport::default())
    }
    /// Returns the current live resource counts known to the backend.
    #[must_use]
    fn resource_stats(&self) -> ResourceStats;

    /// Queries the physical memory architecture on the device owner thread.
    ///
    /// Unsupported queries return `Unknown`. This does not describe the heap
    /// selected for a buffer or establish a preferred placement policy.
    ///
    /// # Errors
    /// Returns a backend error when a supported native query fails.
    fn memory_architecture(&self) -> Result<MemoryArchitecture> {
        Ok(MemoryArchitecture::Unknown)
    }

    /// Queries current driver usage and budget on the device owner thread.
    ///
    /// `None` means unsupported. This does not wait for GPU work, enforce a
    /// budget, or describe only Nova-owned resources. Callers should sample it
    /// periodically during existing owner work rather than on every draw.
    ///
    /// # Errors
    /// Returns a backend error when a supported driver query fails.
    fn memory_budget(&self) -> Result<Option<DeviceMemoryBudget>> {
        Ok(None)
    }

    /// Whether the backend timestamps submitted frame render work on the GPU.
    #[must_use]
    fn frame_gpu_timestamps_supported(&self) -> bool {
        false
    }

    /// Returns the GPU timestamp range of the most recently completed probed
    /// frame. `None` when unsupported or no probed frame has completed yet.
    /// Reading never waits for GPU work; it reports the latest completed
    /// submission, so callers poll alongside their existing present loop.
    ///
    /// # Errors
    /// Returns a backend error when a supported native query readback fails.
    fn last_frame_gpu_timestamps(&mut self) -> Result<Option<FrameGpuTimestamps>> {
        Ok(None)
    }
}
