//! Direct3D 12 backend for nova-gfx.
//!
//! This crate implements the `gfx-core` device traits for Direct3D 12 on
//! Windows. Non-Windows builds expose a minimal stub that returns
//! `Error::Unavailable`.
//!
//! Chinese documentation is available in `README.zh-CN.md` in the crate source
//! package.

#![cfg_attr(
    windows,
    expect(
        unsafe_code,
        reason = "D3D12 FFI requires unsafe calls; each unsafe block documents its safety invariant"
    )
)]
#![cfg_attr(
    windows,
    expect(
        dead_code,
        reason = "backend skeleton stores native resource slots before the full present path is wired"
    )
)]
use gfx_core::{Error, Result};

#[cfg(windows)]
mod frame_pacing;

#[cfg(windows)]
mod platform {
    mod bindings;
    mod buffer_upload;
    mod compute;
    mod descriptors;
    mod recording;
    use descriptors::DescriptorKey;
    mod relocation;
    mod surface;
    use std::{
        fs,
        path::{Path, PathBuf},
        ptr::{self, NonNull},
        str,
        sync::Arc,
        time::{Duration, Instant},
    };

    use super::frame_pacing::{FrameLatencyWait, SubmissionWake};
    use super::{Error, Result};
    use crate::error::Dx12Error;
    use crate::registry::ResourceRegistry;
    use gfx_core::{
        AdapterInfo, AddressMode, Backend, BackendCapabilities, BackendKind, BindGroupDescriptor,
        BindGroupId, BindGroupLayoutDescriptor, BindGroupLayoutId, BindingResource, BindingType,
        BlendMode, BufferBinding, BufferDescriptor, BufferId, BufferUploadStats, BufferUsage,
        BufferWrite, ClearColor, ColorTargetState, ColorWrites, CommandDevice,
        CommandEncoderDescriptor, CommandEncoderId, CompareFunction, CompositeAlphaMode,
        DepthAttachment, DepthState, DeviceDescriptor, DeviceMemoryBudget, DiagnosticsDevice,
        DrawDescriptor, FilterMode, Format, FrameGpuTimestamps, IndexBufferBinding, IndexFormat,
        LoadOp, MemoryAccounting, MemoryBudget, MemoryLocation, MemoryTrimLevel, PipelineDevice,
        PipelineLayoutDescriptor, PipelineLayoutId, PowerPreference, PresentFrameDescriptor,
        PresentMode, PresentationDevice, PrimitiveTopology, RenderCommand, RenderPassCommands,
        RenderPassDescriptor, RenderPassId, RenderPipelineDescriptor, RenderPipelineId,
        RenderTarget, ResourceDevice, ResourceStats, SamplerDescriptor, SamplerId, ScissorRect,
        ShaderCode, ShaderModuleDescriptor, ShaderModuleId, ShaderStage, ShaderStages, StencilOp,
        StencilState, SubmissionDevice, SubmissionId, SubmissionStatus, SurfaceConfig,
        SurfaceDescriptor, SurfaceDevice, SurfaceId, SwapchainId, TextureDescriptor,
        TextureDimension, TextureId, TextureReadback, TextureTransferDevice, TextureUsage,
        TextureViewDescriptor, TextureViewId, TextureWrite, TextureWriteDescriptor, ThreadingMode,
    };
    use gfx_memory::{
        DeferredFreeQueue, UploadAllocation, UploadRingAllocator, UploadRingAllocatorDesc,
    };
    use log::log;
    use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawWindowHandle};
    #[cfg(feature = "shader-compiler")]
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    #[cfg(feature = "shader-compiler")]
    use windows::core::PCSTR;
    #[cfg(debug_assertions)]
    use windows::Win32::Graphics::Direct3D12::{D3D12GetDebugInterface, ID3D12Debug};
    use windows::{
        Win32::Graphics::{
            Direct3D::{
                D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY,
                D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
                ID3DBlob,
            },
            Direct3D12::{
                D3D_ROOT_SIGNATURE_VERSION_1, D3D12_BLEND_DESC, D3D12_BLEND_INV_SRC_ALPHA,
                D3D12_BLEND_INV_SRC1_COLOR, D3D12_BLEND_ONE, D3D12_BLEND_OP_ADD,
                D3D12_BLEND_SRC_ALPHA, D3D12_BLEND_SRC1_COLOR, D3D12_BLEND_ZERO,
                D3D12_CACHED_PIPELINE_STATE, D3D12_CLEAR_FLAG_DEPTH,
                D3D12_COLOR_WRITE_ENABLE_ALPHA, D3D12_COLOR_WRITE_ENABLE_BLUE,
                D3D12_COLOR_WRITE_ENABLE_GREEN, D3D12_COLOR_WRITE_ENABLE_RED,
                D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COMPUTE,
                D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_LIST_TYPE_DIRECT,
                D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE, D3D12_COMPARISON_FUNC,
                D3D12_COMPARISON_FUNC_ALWAYS, D3D12_COMPARISON_FUNC_EQUAL,
                D3D12_COMPARISON_FUNC_GREATER, D3D12_COMPARISON_FUNC_GREATER_EQUAL,
                D3D12_COMPARISON_FUNC_LESS, D3D12_COMPARISON_FUNC_LESS_EQUAL,
                D3D12_COMPARISON_FUNC_NEVER, D3D12_COMPARISON_FUNC_NOT_EQUAL,
                D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF, D3D12_CPU_DESCRIPTOR_HANDLE,
                D3D12_CULL_MODE_NONE, D3D12_DEFAULT_DEPTH_BIAS, D3D12_DEFAULT_DEPTH_BIAS_CLAMP,
                D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT,
                D3D12_DEFAULT_SLOPE_SCALED_DEPTH_BIAS, D3D12_DEPTH_STENCIL_DESC,
                D3D12_DEPTH_STENCILOP_DESC, D3D12_DEPTH_WRITE_MASK_ALL,
                D3D12_DEPTH_WRITE_MASK_ZERO, D3D12_DESCRIPTOR_HEAP_DESC,
                D3D12_DESCRIPTOR_HEAP_FLAG_NONE, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
                D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER, D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                D3D12_DESCRIPTOR_RANGE_TYPE_UAV, D3D12_FENCE_FLAG_NONE, D3D12_FILL_MODE_SOLID,
                D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_GRAPHICS_PIPELINE_STATE_DESC,
                D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
                D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD,
                D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED, D3D12_INDEX_BUFFER_VIEW,
                D3D12_INPUT_LAYOUT_DESC, D3D12_LOGIC_OP_NOOP, D3D12_MESSAGE,
                D3D12_PIPELINE_STATE_FLAG_NONE, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_TIMESTAMP, D3D12_QUERY_TYPE_TIMESTAMP,
                D3D12_RANGE, D3D12_RASTERIZER_DESC, D3D12_RENDER_TARGET_BLEND_DESC,
                D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
                D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
                D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_DESC,
                D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_GENERIC_READ,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_RESOLVE_DEST,
                D3D12_RESOURCE_STATE_RESOLVE_SOURCE, D3D12_RESOURCE_STATES,
                D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_ROOT_CONSTANTS, D3D12_ROOT_PARAMETER,
                D3D12_ROOT_PARAMETER_0, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_SIGNATURE_DESC,
                D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT, D3D12_SAMPLER_DESC,
                D3D12_SHADER_BYTECODE, D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SHADER_VISIBILITY,
                D3D12_SHADER_VISIBILITY_ALL, D3D12_STENCIL_OP, D3D12_STENCIL_OP_DECR,
                D3D12_STENCIL_OP_DECR_SAT, D3D12_STENCIL_OP_INCR, D3D12_STENCIL_OP_INCR_SAT,
                D3D12_STENCIL_OP_INVERT, D3D12_STENCIL_OP_KEEP, D3D12_STENCIL_OP_REPLACE,
                D3D12_STENCIL_OP_ZERO, D3D12_STREAM_OUTPUT_DESC, D3D12_TEXTURE_COPY_LOCATION,
                D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12_VIEWPORT, D3D12CreateDevice,
                D3D12SerializeRootSignature, ID3D12CommandAllocator, ID3D12CommandList,
                ID3D12CommandQueue, ID3D12DescriptorHeap, ID3D12Device, ID3D12Fence,
                ID3D12GraphicsCommandList, ID3D12InfoQueue,
                ID3D12PipelineState, ID3D12QueryHeap, ID3D12Resource, ID3D12RootSignature,
            },
            DirectComposition::{
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR, DCompositionCreateDevice2,
                IDCompositionDesktopDevice, IDCompositionMatrixTransform, IDCompositionTarget,
                IDCompositionVisual,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE, DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED,
                    DXGI_ALPHA_MODE_STRAIGHT, DXGI_ALPHA_MODE_UNSPECIFIED,
                    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
                DXGI_ERROR_NOT_FOUND, DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, DXGI_GPU_PREFERENCE_MINIMUM_POWER,
                DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING, DXGI_PRESENT_PARAMETERS,
                DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
                DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
                DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
                DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter1,
                IDXGIFactory4, IDXGIFactory5, IDXGIFactory6, IDXGIOutput, IDXGISwapChain1,
                IDXGISwapChain2, IDXGISwapChain3,
            },
        },
        Win32::{
            Foundation::{CloseHandle, HANDLE, HWND, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::{CreateEventW, WaitForSingleObject},
        },
        core::{BOOL, Error as WindowsError, Interface, PCWSTR},
    };
    use windows_numerics::Matrix3x2;

    const DEFAULT_BACK_BUFFER_COUNT: u32 = 3;
    // Keep rendering overlapped with presentation while bounding the queue below buffer count.
    const DEFAULT_MAX_FRAME_LATENCY: u32 = 2;
    const DEFAULT_UPLOAD_COMMAND_POOL_CAPACITY: usize = 4;
    // Command allocators/lists are only reusable after the submitting fence completes.
    const DEFAULT_FRAME_COMMAND_POOL_CAPACITY: usize = 16;
    // Flights can hold thousands of section descriptors; 4096 exhausts during
    // large streamed scenes. The D3D12 shader-visible heap limit is 1,000,000.
    const DEFAULT_RESOURCE_DESCRIPTOR_HEAP_CAPACITY: u32 = 65_536;
    const MAX_SHADER_VISIBLE_DESCRIPTOR_CAPACITY: u32 = 1_000_000;
    const DEFAULT_ATTACHMENT_DESCRIPTOR_HEAP_CAPACITY: u32 = 256;
    const DEFAULT_PIPELINE_CACHE_BLOB_BYTES: u64 = 64 * 1024 * 1024;
    const DEFAULT_UPLOAD_PAGE_BYTES: u64 = 4 * 1024 * 1024;
    const DEFAULT_UPLOAD_RETAINED_IDLE_PAGES: usize = 2;
    const DX12_TEXTURE_DATA_PLACEMENT_ALIGNMENT: u64 = 512;
    const DX12_TEXTURE_DATA_PITCH_ALIGNMENT: u64 = 256;
    // D3D12 limits a shader-visible sampler heap to 2048 descriptors.
    const DX12_SAMPLER_DESCRIPTOR_HEAP_CAPACITY: u32 = NAGA_HLSL_SAMPLER_HEAP_SIZE;
    const NAGA_HLSL_SAMPLER_HEAP_SIZE: u32 = 2048;
    const NAGA_HLSL_SAMPLER_INDEX_SPACE: u32 = 255;
    const PHASE1_RESOURCE_SET_SPACE: u32 = 0;
    const NAGA_HLSL_SPECIAL_CONSTANTS_REGISTER: u32 = 0;
    const NAGA_HLSL_SPECIAL_CONSTANTS_SPACE: u32 = 254;
    const DX12_FENCE_WAIT_POLL_MILLIS: u32 = 50;
    const DX12_FENCE_WAIT_WARNING_TIMEOUT: Duration = Duration::from_secs(2);

    /// Native presentation target accepted by the Direct3D 12 backend.
    pub trait Dx12SurfaceTarget: HasDisplayHandle + HasWindowHandle {}

    impl<T> Dx12SurfaceTarget for T where T: HasDisplayHandle + HasWindowHandle + ?Sized {}

    /// Generic Direct3D 12 device and resource owner.
    pub struct Dx12Device {
        factory: IDXGIFactory4,
        _adapter: IDXGIAdapter1,
        adapter_name: String,
        device: ID3D12Device,
        graphics_queue: ID3D12CommandQueue,
        /// Optional independent 3D DIRECT queue. The CPU owner still holds
        /// both queues; native GPU waits enforce graphics <-> sidecar order.
        sidecar_queue: Option<ID3D12CommandQueue>,
        sidecar_fence: Option<ID3D12Fence>,
        next_sidecar_fence_value: u64,
        /// Dedicated native queues, kept separate from the default ordered
        /// 3D/UI path until explicit barriers and GPU waits are proven.
        async_compute: Option<Dx12NativeQueue>,
        async_transfer: Option<Dx12NativeQueue>,
        fence: ID3D12Fence,
        fence_event: FenceEvent,
        next_fence_value: u64,
        buffers: ResourceRegistry<Dx12Buffer>,
        textures: ResourceRegistry<Dx12Texture>,
        texture_views: ResourceRegistry<Dx12TextureView>,
        samplers: ResourceRegistry<Dx12Sampler>,
        bind_group_layouts: ResourceRegistry<Dx12ResourceSetLayout>,
        bind_groups: ResourceRegistry<Dx12ResourceSet>,
        pipeline_layouts: ResourceRegistry<Dx12PipelineLayout>,
        shader_modules: ResourceRegistry<Dx12ShaderModule>,
        compute: compute::State,
        render_passes: ResourceRegistry<Dx12RenderPass>,
        render_pipelines: ResourceRegistry<Dx12RenderPipeline>,
        command_encoders: ResourceRegistry<Dx12CommandEncoder>,
        submissions: ResourceRegistry<Dx12Submission>,
        surfaces: ResourceRegistry<Dx12Surface>,
        swapchains: ResourceRegistry<Dx12Swapchain>,
        resource_heap: DescriptorHeapAllocator,
        sampler_heap: DescriptorHeapAllocator,
        rtv_heap: DescriptorHeapAllocator,
        dsv_heap: DescriptorHeapAllocator,
        upload_ring: UploadRingAllocator,
        upload_pages: Vec<Option<Dx12UploadPage>>,
        deferred_command_encoders: Vec<DeferredDx12CommandEncoder>,
        /// Partial COMPUTE/COPY queue submission failures have no verified
        /// primary GPU join. Never reassign their encoder/native resources
        /// using an unrelated future graphics fence.
        orphaned_native_encoders: Vec<Dx12CommandEncoder>,
        free_command_encoders: Vec<Dx12CommandEncoder>,
        free_upload_copy: Option<Dx12CommandEncoder>,
        pending_texture_uploads: DeferredFreeQueue<Dx12SubmittedCommandList>,
        upload_command_pool: Vec<Dx12UploadCommands>,
        timestamp_frequency: Option<u64>,
        last_texture_transfer_time: Option<Duration>,
        last_frame_gpu_timestamps: Option<FrameGpuTimestamps>,
        completed_frame_probes: std::collections::VecDeque<(u64, FrameGpuTimestamps)>,
        gpu_work_samples: Vec<gfx_core::GpuTimestampSample>,
        gpu_draw_query_pool: Vec<Dx12TimestampQueries>,
        draw_run_plans: Vec<Arc<gfx_core::DrawRunPlan>>,
        deferred_releases: DeferredFreeQueue<DeferredDx12Release>,
        allow_tearing: bool,
        submitted_frames: u64,
        pipeline_cache_dir: Option<PathBuf>,
        command_encoder_pool_capacity: usize,
        upload_command_pool_capacity: usize,
        pipeline_cache_limit_bytes: u64,
    }

    impl Dx12Device {
        /// Creates a Direct3D 12 device.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] if Direct3D 12 initialization fails.
        pub fn new(desc: &DeviceDescriptor) -> Result<Self> {
            let started_at = Instant::now();
            enable_debug_layer();
            let factory = create_factory()?;
            let allow_tearing = factory_supports_tearing(&factory);
            let adapter = pick_adapter(&factory, desc)?;
            let adapter_description = adapter_description(&adapter)?;
            let pipeline_cache_dir =
                dx12_pipeline_cache_dir(desc.pipeline_cache_dir.as_deref(), &adapter_description);
            log::info!(
                "nova-gfx DX12 selected adapter: name=\"{}\" preference={:?}",
                adapter_description.name,
                desc.power_preference
            );
            let adapter_elapsed = started_at.elapsed();
            let device_started_at = Instant::now();
            let device = create_device(&adapter)?;
            let device_elapsed = device_started_at.elapsed();
            let queue_started_at = Instant::now();
            let graphics_queue = create_command_queue(&device)?;
            // An independent DIRECT queue is part of the default development
            // backend. Device/driver failures fall back to the existing
            // graphics queue without requiring any configuration.
            let (sidecar_queue, sidecar_fence) = match create_command_queue(&device)
                .and_then(|queue| create_fence(&device).map(|fence| (queue, fence)))
            {
                Ok((queue, fence)) => {
                    log::info!("nova-gfx DX12 independent offscreen DIRECT queue enabled");
                    (Some(queue), Some(fence))
                }
                Err(error) => {
                    log::warn!(
                        "DX12 independent offscreen queue unavailable; using graphics queue: {error}"
                    );
                    (None, None)
                }
            };
            // The driver may reject dedicated queue creation. Keep these
            // optional: the primary DIRECT queue remains the exact fallback.
            let async_compute = match create_native_queue(&device, D3D12_COMMAND_LIST_TYPE_COMPUTE)
            {
                Ok(queue) => Some(queue),
                Err(error) => {
                    log::warn!("DX12 dedicated Compute queue unavailable: {error}");
                    None
                }
            };
            let async_transfer = match create_native_queue(&device, D3D12_COMMAND_LIST_TYPE_COPY) {
                Ok(queue) => Some(queue),
                Err(error) => {
                    log::warn!("DX12 dedicated Copy queue unavailable: {error}");
                    None
                }
            };
            // SAFETY: The queue is live and returns its timestamp tick frequency by value.
            let timestamp_frequency = unsafe { graphics_queue.GetTimestampFrequency() }
                .ok()
                .filter(|frequency| *frequency > 0);
            let fence = create_fence(&device)?;
            let fence_event = FenceEvent::new()?;
            let queue_elapsed = queue_started_at.elapsed();
            let tuning = desc.tuning;
            let resource_descriptor_capacity = if tuning.resource_descriptor_capacity == 0 {
                DEFAULT_RESOURCE_DESCRIPTOR_HEAP_CAPACITY
            } else {
                tuning.resource_descriptor_capacity
            };
            if resource_descriptor_capacity > MAX_SHADER_VISIBLE_DESCRIPTOR_CAPACITY {
                return Err(Error::InvalidInput(format!(
                    "DX12 resource descriptor capacity {resource_descriptor_capacity} exceeds the {MAX_SHADER_VISIBLE_DESCRIPTOR_CAPACITY}-descriptor shader-visible heap limit"
                )));
            }
            let attachment_descriptor_capacity = if tuning.render_target_descriptor_capacity == 0 {
                DEFAULT_ATTACHMENT_DESCRIPTOR_HEAP_CAPACITY
            } else {
                tuning.render_target_descriptor_capacity
            };
            let depth_stencil_descriptor_capacity = if tuning.depth_stencil_descriptor_capacity == 0
            {
                DEFAULT_ATTACHMENT_DESCRIPTOR_HEAP_CAPACITY
            } else {
                tuning.depth_stencil_descriptor_capacity
            };
            if attachment_descriptor_capacity > MAX_SHADER_VISIBLE_DESCRIPTOR_CAPACITY
                || depth_stencil_descriptor_capacity > MAX_SHADER_VISIBLE_DESCRIPTOR_CAPACITY
            {
                return Err(Error::InvalidInput(
                    "DX12 attachment descriptor capacity exceeds the D3D12 heap limit".into(),
                ));
            }
            let command_encoder_pool_capacity = if tuning.command_encoder_pool_capacity == 0 {
                DEFAULT_FRAME_COMMAND_POOL_CAPACITY
            } else {
                tuning.command_encoder_pool_capacity as usize
            };
            let upload_command_pool_capacity = if tuning.upload_command_pool_capacity == 0 {
                DEFAULT_UPLOAD_COMMAND_POOL_CAPACITY
            } else {
                tuning.upload_command_pool_capacity as usize
            };
            let pipeline_cache_limit_bytes = if tuning.pipeline_cache_limit_bytes == 0 {
                DEFAULT_PIPELINE_CACHE_BLOB_BYTES
            } else {
                tuning.pipeline_cache_limit_bytes
            };
            let upload_page_bytes = if tuning.upload_page_bytes == 0 {
                DEFAULT_UPLOAD_PAGE_BYTES
            } else {
                tuning.upload_page_bytes
            };
            let upload_retained_idle_pages = if tuning.upload_retained_idle_pages == 0 {
                DEFAULT_UPLOAD_RETAINED_IDLE_PAGES
            } else {
                tuning.upload_retained_idle_pages as usize
            };
            let resource_binding_tier = query_resource_binding_tier(&device);
            log::info!(
                "nova-gfx DX12 descriptor limits: binding_tier={resource_binding_tier:?} resource_capacity={resource_descriptor_capacity} sampler_capacity={DX12_SAMPLER_DESCRIPTOR_HEAP_CAPACITY} rtv_capacity={attachment_descriptor_capacity} dsv_capacity={depth_stencil_descriptor_capacity} pipeline_cache_bytes={pipeline_cache_limit_bytes} upload_page_bytes={upload_page_bytes}"
            );
            let heaps_started_at = Instant::now();
            let resource_heap = create_capped_descriptor_heap(
                &device,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                resource_descriptor_capacity,
                resource_descriptor_capacity.min(4096),
                true,
            )?;
            let sampler_heap = DescriptorHeapAllocator::new(
                &device,
                D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                DX12_SAMPLER_DESCRIPTOR_HEAP_CAPACITY,
                true,
            )?;
            let rtv_heap = create_capped_descriptor_heap(
                &device,
                D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                attachment_descriptor_capacity,
                attachment_descriptor_capacity.min(DEFAULT_ATTACHMENT_DESCRIPTOR_HEAP_CAPACITY),
                false,
            )?;
            let dsv_heap = create_capped_descriptor_heap(
                &device,
                D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                depth_stencil_descriptor_capacity,
                depth_stencil_descriptor_capacity.min(DEFAULT_ATTACHMENT_DESCRIPTOR_HEAP_CAPACITY),
                false,
            )?;
            let heaps_elapsed = heaps_started_at.elapsed();
            let upload_started_at = Instant::now();
            let upload_desc = UploadRingAllocatorDesc {
                page_size: upload_page_bytes,
                alignment: DX12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
                max_retained_idle_pages: upload_retained_idle_pages,
            };
            let upload_ring = if tuning.upload_page_bytes == 0 {
                UploadRingAllocator::with_page_size_floor(
                    upload_desc,
                    D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
                )?
            } else {
                UploadRingAllocator::new(upload_desc)?
            };
            log::info!(
                "nova-gfx DX12 device initialization: total_ms={} adapter_ms={} native_device_ms={} queue_fence_ms={} descriptor_heaps_ms={} upload_allocator_ms={}",
                started_at.elapsed().as_millis(),
                adapter_elapsed.as_millis(),
                device_elapsed.as_millis(),
                queue_elapsed.as_millis(),
                heaps_elapsed.as_millis(),
                upload_started_at.elapsed().as_millis(),
            );
            let compute = compute::State::new(&device)?;
            Ok(Self {
                fence,
                fence_event,
                next_fence_value: 1,
                factory,
                _adapter: adapter,
                adapter_name: adapter_description.name,
                device,
                graphics_queue,
                sidecar_queue,
                sidecar_fence,
                next_sidecar_fence_value: 1,
                async_compute,
                async_transfer,
                buffers: ResourceRegistry::new("buffer"),
                textures: ResourceRegistry::new("texture"),
                texture_views: ResourceRegistry::new("texture view"),
                samplers: ResourceRegistry::new("sampler"),
                bind_group_layouts: ResourceRegistry::new("bind group layout"),
                bind_groups: ResourceRegistry::new("bind group"),
                pipeline_layouts: ResourceRegistry::new("pipeline layout"),
                shader_modules: ResourceRegistry::new("shader module"),
                compute,
                render_passes: ResourceRegistry::new("render pass"),
                render_pipelines: ResourceRegistry::new("render pipeline"),
                command_encoders: ResourceRegistry::new("command encoder"),
                submissions: ResourceRegistry::new("submission"),
                surfaces: ResourceRegistry::new("surface"),
                swapchains: ResourceRegistry::new("swapchain"),
                resource_heap,
                sampler_heap,
                rtv_heap,
                dsv_heap,
                upload_ring,
                upload_pages: Vec::new(),
                deferred_command_encoders: Vec::new(),
                orphaned_native_encoders: Vec::new(),
                free_command_encoders: Vec::with_capacity(command_encoder_pool_capacity),
                free_upload_copy: None,
                pending_texture_uploads: DeferredFreeQueue::new(),
                upload_command_pool: Vec::new(),
                timestamp_frequency,
                last_texture_transfer_time: None,
                last_frame_gpu_timestamps: None,
                completed_frame_probes: std::collections::VecDeque::new(),
                gpu_work_samples: Vec::new(),
                gpu_draw_query_pool: Vec::new(),
                draw_run_plans: Vec::new(),
                deferred_releases: DeferredFreeQueue::new(),
                allow_tearing,
                submitted_frames: 0,
                pipeline_cache_dir,
                command_encoder_pool_capacity,
                upload_command_pool_capacity,
                pipeline_cache_limit_bytes,
            })
        }

        /// Returns the adapter selected when this logical device was created.
        #[must_use]
        pub fn adapter_name(&self) -> &str {
            &self.adapter_name
        }

        /// Creates a native D3D12 surface from raw-window-handle traits.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when native handles are invalid.
        fn create_surface<W>(&mut self, window: &W, desc: &SurfaceDescriptor) -> Result<SurfaceId>
        where
            W: HasDisplayHandle + HasWindowHandle + ?Sized,
        {
            let _display = window
                .display_handle()
                .map_err(|error| Error::Backend(error.to_string()))?;
            let window = window
                .window_handle()
                .map_err(|error| Error::Backend(error.to_string()))?;
            let hwnd = match window.as_raw() {
                RawWindowHandle::Win32(handle) => HWND(handle.hwnd.get() as *mut _),
                other => {
                    return Err(Error::InvalidInput(format!(
                        "DX12 surface requires RawWindowHandle::Win32, got {other:?}"
                    )));
                }
            };
            Ok(self.surfaces.insert(Dx12Surface {
                label: desc.label.clone(),
                hwnd,
            }))
        }

        /// Configures a surface swapchain.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when swapchain creation fails.
        pub fn configure_surface(
            &mut self,
            surface: SurfaceId,
            config: SurfaceConfig,
        ) -> Result<SurfaceId> {
            let _ = self.create_swapchain(surface, config)?;
            Ok(surface)
        }

        /// Creates or replaces a swapchain for a surface.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when the surface handle is invalid.
        fn create_swapchain(
            &mut self,
            surface: SurfaceId,
            config: SurfaceConfig,
        ) -> Result<SwapchainId> {
            let surface_record = self.surfaces.get(surface)?;
            let swapchain = self.build_swapchain(surface, surface_record.hwnd, config, None)?;
            Ok(self.swapchains.insert(swapchain))
        }

        fn build_swapchain(
            &self,
            surface: SurfaceId,
            hwnd: HWND,
            config: SurfaceConfig,
            composition: Option<Dx12Composition>,
        ) -> Result<Dx12Swapchain> {
            // Keep a composition-backed window on the same native attachment when alpha changes.
            // Switching to an HWND swapchain leaves its last opaque image behind later transparent
            // content; creating another DComp target while the old target lives can also fail.
            let retained_composition = composition.is_some();
            let uses_composition = retained_composition
                || matches!(
                    config.alpha_mode,
                    CompositeAlphaMode::Premultiplied | CompositeAlphaMode::Postmultiplied
                );
            // The frame-latency waitable object is polled before recording. The device owner
            // must never block on this handle; an unavailable slot is deferred to a later
            // platform frame instead.
            let mut creation_flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32;
            if self.allow_tearing && !uses_composition {
                creation_flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32;
            }
            let image_count = config.resolve_image_count(DEFAULT_BACK_BUFFER_COUNT, 2, 16);
            let frame_latency = config.resolve_frame_latency(
                DEFAULT_MAX_FRAME_LATENCY,
                1,
                image_count.saturating_sub(1).max(1),
            );
            let swapchain_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: config.size.width(),
                Height: config.size.height(),
                Format: format_to_dxgi(config.format),
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: image_count,
                // CreateSwapChainForComposition requires STRETCH. The HWND fallback
                // also stretches so a client area that grew ahead of its next Scene is
                // covered by the previous frame instead of undefined black pixels.
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: composite_alpha_to_dxgi(config.alpha_mode),
                Flags: creation_flags,
            };
            let hwnd_creation_flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32
                | if self.allow_tearing {
                    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32
                } else {
                    0
                };
            let (swapchain1, composition, creation_flags) = if uses_composition {
                match self.build_composition_swapchain(hwnd, &swapchain_desc, composition) {
                    Ok((swapchain, composition)) => (swapchain, composition, creation_flags),
                    Err(error) if retained_composition => return Err(error),
                    Err(error) => {
                        log!(
                            log::Level::Warn,
                            "DX12 DirectComposition swapchain unavailable; falling back to HWND swapchain: {error:?}"
                        );
                        (
                            self.build_hwnd_swapchain(
                                hwnd,
                                config,
                                image_count,
                                hwnd_creation_flags,
                            )?,
                            None,
                            hwnd_creation_flags,
                        )
                    }
                }
            } else {
                (
                    self.build_hwnd_swapchain(hwnd, config, image_count, hwnd_creation_flags)?,
                    None,
                    hwnd_creation_flags,
                )
            };
            let swapchain: IDXGISwapChain3 = swapchain1
                .cast()
                .map_err(|error| Error::Backend(error.to_string()))?;
            let frame_latency_waitable = if creation_flags
                & (DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32)
                != 0
            {
                // SAFETY: Swapchain was created with the frame-latency waitable flag.
                if let Err(error) = unsafe { swapchain.SetMaximumFrameLatency(frame_latency) } {
                    log!(
                        log::Level::Warn,
                        "DX12 SetMaximumFrameLatency failed; frame pacing falls back to Present: {error:?}"
                    );
                    None
                } else {
                    // SAFETY: Swapchain is valid; the returned handle is owned by this record.
                    let handle = unsafe { swapchain.GetFrameLatencyWaitableObject() };
                    (!handle.is_invalid()).then_some(handle)
                }
            } else {
                None
            };
            let partial_presentation = true;
            let source_extent = config.size;
            let mut swapchain = Dx12Swapchain {
                surface,
                config,
                source_extent,
                applied_source_extent: None,
                swapchain,
                composition,
                rtv_heap: None,
                render_targets: Vec::new(),
                rtv_descriptor_size: 0,
                frame_index: 0,
                creation_flags,
                frame_latency_waitable,
                frame_pacing: FrameLatencyWait::default(),
                partial_presentation,
                image_count,
                pending_damage: vec![Dx12BackBufferDamage::Full; image_count as usize],
                generation: 0,
                resize_retirement: None,
            };
            Self::rebuild_render_targets(&self.device, &mut swapchain)?;
            Ok(swapchain)
        }

        fn build_composition_swapchain(
            &self,
            hwnd: HWND,
            swapchain_desc: &DXGI_SWAP_CHAIN_DESC1,
            retained_composition: Option<Dx12Composition>,
        ) -> Result<(IDXGISwapChain1, Option<Dx12Composition>)> {
            // SAFETY: Factory, queue, and descriptor are valid for the duration of the call.
            let swapchain = unsafe {
                self.factory.CreateSwapChainForComposition(
                    &self.graphics_queue,
                    swapchain_desc,
                    Option::<&IDXGIOutput>::None,
                )
            }
            .map_err(|error| Error::Backend(error.to_string()))?;
            if let Some(composition) = retained_composition {
                // The visual keeps its active content. Only a successful first Present
                // may publish this candidate; failed preparation leaves the old tree intact.
                return Ok((swapchain, Some(composition)));
            }
            // SAFETY: This visual only hosts an external swapchain. Passing no rendering device
            // avoids treating ID3D12Device as the IDXGIDevice required for DComp-owned surfaces.
            let composition_device: IDCompositionDesktopDevice =
                unsafe { DCompositionCreateDevice2(None::<&windows::core::IUnknown>) }.map_err(
                    |error| Error::Backend(format!("DCompositionCreateDevice2 failed: {error}")),
                )?;
            // SAFETY: The HWND belongs to the surface and remains live while the swapchain exists.
            let composition_target = unsafe { composition_device.CreateTargetForHwnd(hwnd, true) }
                .map_err(|error| {
                    Error::Backend(format!(
                        "IDCompositionDesktopDevice::CreateTargetForHwnd failed: {error}"
                    ))
                })?;
            // SAFETY: The composition device is valid and owns the visual it creates.
            let composition_visual =
                unsafe { composition_device.CreateVisual() }.map_err(|error| {
                    Error::Backend(format!("IDCompositionDevice::CreateVisual failed: {error}"))
                })?;
            // SAFETY: The composition device is valid and owns the transform it creates.
            let composition_transform: IDCompositionMatrixTransform =
                unsafe { composition_device.CreateMatrixTransform() }.map_err(|error| {
                    Error::Backend(format!(
                        "IDCompositionDevice::CreateMatrixTransform failed: {error}"
                    ))
                })?;
            // SAFETY: The visual, transform, target, and swapchain are live; Commit applies the root tree.
            let identity = Matrix3x2 {
                M11: 1.0,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0,
                M31: 0.0,
                M32: 0.0,
            };
            unsafe {
                // Set the initial matrix explicitly instead of relying on the DComp
                // default so the visual can never compose with a collapsed transform.
                composition_transform
                    .SetMatrix(&raw const identity)
                    .map_err(|error| Error::Backend(error.to_string()))?;
                composition_visual
                    .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)
                    .map_err(|error| Error::Backend(error.to_string()))?;
                composition_visual
                    .SetTransform(&composition_transform)
                    .map_err(|error| Error::Backend(error.to_string()))?;
            }
            Ok((
                swapchain,
                Some(Dx12Composition {
                    _device: composition_device,
                    _target: composition_target,
                    visual: composition_visual.into(),
                    transform: composition_transform,
                    scale: [1.0, 1.0],
                    active_content: None,
                    fallback_hwnd: None,
                }),
            ))
        }

        fn commit_composition(composition: &Dx12Composition) -> Result<()> {
            // SAFETY: The composition device remains alive through Dx12Composition.
            unsafe { composition._device.Commit() }
                .map_err(|error| Error::Backend(error.to_string()))
        }

        fn build_hwnd_swapchain(
            &self,
            hwnd: HWND,
            config: SurfaceConfig,
            image_count: u32,
            creation_flags: u32,
        ) -> Result<IDXGISwapChain1> {
            let swapchain_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: config.size.width(),
                Height: config.size.height(),
                Format: format_to_dxgi(config.format),
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: image_count,
                // Native client geometry may overtake the next Scene/ResizeBuffers.
                // Let DWM scale the last presented frame across that exposed strip
                // instead of showing undefined black pixels. The matching new-size
                // Scene is still presented one-to-one once the buffers are replaced.
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: match config.alpha_mode {
                    CompositeAlphaMode::Opaque => DXGI_ALPHA_MODE_IGNORE,
                    CompositeAlphaMode::Auto
                    | CompositeAlphaMode::Premultiplied
                    | CompositeAlphaMode::Postmultiplied
                    | CompositeAlphaMode::Inherit => DXGI_ALPHA_MODE_UNSPECIFIED,
                },
                Flags: creation_flags,
            };

            // SAFETY: Factory, queue, HWND, and descriptor are valid for the duration of the call.
            unsafe {
                self.factory.CreateSwapChainForHwnd(
                    &self.graphics_queue,
                    hwnd,
                    &raw const swapchain_desc,
                    None,
                    Option::<&IDXGIOutput>::None,
                )
            }
            .map_err(|error| Error::Backend(error.to_string()))
        }

        fn release_resource_set_descriptors(&mut self, bind_group: &Dx12ResourceSet) {
            for table in &bind_group.resource_tables {
                self.resource_heap.free_index(table.descriptor_index);
            }
            if let Some(table) = bind_group.sampler_index_table {
                self.resource_heap.free_index(table.descriptor_index);
            }
            for table in &bind_group.sampler_tables {
                self.sampler_heap.free_index(table.descriptor_index);
            }
        }

        /// Creates a buffer record.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when validation fails.
        fn create_buffer(&mut self, desc: &BufferDescriptor) -> Result<BufferId> {
            desc.validate()?;
            let resource = create_buffer_resource(&self.device, desc)?;
            Ok(self.buffers.insert(Dx12Buffer {
                creation_fence: self.next_fence_value,
                upload: None,
                desc: desc.clone(),
                resource: Some(resource),
                state: initial_buffer_state(desc),
            }))
        }

        /// Writes data into a CPU-visible buffer record.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when the handle or write range is invalid, or when the buffer lives
        /// in memory the CPU cannot fill.
        fn write_buffer(&mut self, buffer: BufferId, offset: u64, data: &[u8]) -> Result<()> {
            self.upload_buffer_batch([BufferWrite {
                descriptor: gfx_core::BufferWriteDescriptor { buffer, offset },
                data,
            }])
            .map(|_| ())
        }

        /// Creates a 2D texture record.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when validation fails.
        fn create_texture(&mut self, desc: &TextureDescriptor) -> Result<TextureId> {
            desc.validate()?;
            if matches!(desc.dimension, TextureDimension::D3 { .. }) {
                self.texture_volume_capabilities().validate(desc)?;
            }
            if let TextureDimension::D2Array { layers } = desc.dimension {
                self.texture_array_capabilities().plan(
                    desc.size.width(),
                    desc.size.height(),
                    layers,
                    desc.mip_level_count,
                    desc.format,
                )?;
            }
            let resource = create_texture_resource(&self.device, desc)?;
            Ok(self.textures.insert(Dx12Texture {
                creation_fence: self.next_fence_value,
                desc: desc.clone(),
                resource: Some(resource),
                state: initial_texture_state(desc),
            }))
        }

        /// Writes data into a texture.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when upload resources or command recording fail.
        fn write_texture(&mut self, desc: TextureWriteDescriptor, data: &[u8]) -> Result<()> {
            if self.textures.get(desc.texture)?.desc.dimension != TextureDimension::D2 {
                return Err(Error::InvalidInput(
                    "use write_texture_array_layer for D2Array".into(),
                ));
            }
            let copy = self.prepare_texture_copy(desc, data)?;
            let fence_value = self.upload_textures_2d(std::slice::from_ref(&copy))?;
            self.upload_ring.retire_used_pages(fence_value);
            self.textures.get_mut(desc.texture)?.state = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
            Ok(())
        }

        fn write_texture_batch<'a>(
            &mut self,
            writes: impl IntoIterator<Item = TextureWrite<'a>>,
        ) -> Result<()> {
            let writes = writes.into_iter();
            let mut plans = Vec::with_capacity(writes.size_hint().0);
            for write in writes {
                plans.push(self.prepare_texture_copy_plan(write)?);
            }
            self.submit_texture_copies(plans)
        }

        fn submit_texture_copies(&mut self, plans: Vec<Dx12TextureCopyPlan<'_>>) -> Result<()> {
            if plans.is_empty() {
                return Ok(());
            }
            let upload_sizes = plans
                .iter()
                .map(|plan| plan.upload_layout.upload_size)
                .collect::<Vec<_>>();
            let allocations = self.upload_ring.allocate_batch(&upload_sizes)?;
            let mut copies = Vec::with_capacity(plans.len());
            for (plan, allocation) in plans.into_iter().zip(allocations) {
                copies.push(self.stage_texture_copy(plan, allocation)?);
            }
            // A resource created since the last graphics submission cannot
            // be referenced by its in-flight work. COPY can populate these
            // pages concurrently. Patches to resident pages stay ordered.
            if self.async_transfer.is_some() && copies.iter().all(|copy| {
                copy.old_state == D3D12_RESOURCE_STATE_COMMON
                    && self.textures.get(copy.texture_id).is_ok_and(|texture| {
                        texture.creation_fence == self.next_fence_value
                            && matches!(texture.desc.dimension, TextureDimension::D2Array { .. })
                            && texture.desc.usage == (TextureUsage::SAMPLED | TextureUsage::COPY_DST)
                    })
            }) {
                return self.upload_fresh_arrays(&copies);
            }
            let fence_value = self.upload_textures_2d(&copies)?;
            self.upload_ring.retire_used_pages(fence_value);
            for copy in &copies {
                self.textures.get_mut(copy.texture_id)?.state =
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
            }
            Ok(())
        }

        fn upload_fresh_arrays(&mut self, copies: &[Dx12TextureCopyOwned]) -> Result<()> {
            self.upload_fresh(None, |commands, owners| {
                for copy in copies {
                    owners.extend([copy.upload.clone(), copy.texture.clone()]);
                    record_texture_region(commands, copy);
                }
            })
        }

        // Only resources created after the last submission may skip the
        // primary input wait. The join still protects staging and consumers.
        fn upload_fresh(
            &mut self,
            tag: Option<gfx_core::GpuTimestampTag>,
            record: impl FnOnce(&ID3D12GraphicsCommandList, &mut Vec<ID3D12Resource>),
        ) -> Result<()> {
            let encoder = match self.free_upload_copy.take() {
                Some(retired) => self.command_encoders.insert(retired),
                None => self.create_copy_command_encoder()?,
            };
            let result = (|| {
                self.begin_texture_command_encoder(encoder, None)?;
                let recycled = self.command_encoders.get_mut(encoder)?.timestamps.take();
                let queries = if trace_queue_timeline() || tag.is_some() {
                    let queries = recycled.or_else(|| copy_timestamp_queries(&self.device));
                    if queries.is_none() {
                        eprintln!("gfx-dx12 timeline copy timestamps unavailable");
                    }
                    queries
                } else { None };
                let recorded = self.command_encoders.get_mut(encoder)?;
                let commands = recorded.command_list.as_ref()
                    .ok_or_else(|| Error::Backend("missing upload COPY command list".into()))?;
                if let Some(query) = &queries {
                    // SAFETY: the COPY heap has two slots and the encoder owns it until the join.
                    unsafe { commands.EndQuery(&query.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0); }
                }
                record(commands, &mut recorded.native_buffer_owners);
                if let Some(query) = queries {
                    // SAFETY: the 16-byte readback is COPY_DEST and retained with the list.
                    unsafe {
                        commands.EndQuery(&query.heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                        commands.ResolveQueryData(&query.heap, D3D12_QUERY_TYPE_TIMESTAMP,
                            0, 2, &query.readback, 0);
                    }
                    if let Some(hz) = self.async_transfer.as_ref().and_then(|q| q.timestamp_frequency_hz) {
                        recorded.gpu_work_tag = tag;
                        recorded.gpu_work_frequency_hz = Some(hz);
                    }
                    recorded.timestamps = Some(query);
                }
                self.finish_texture_command_encoder(encoder)?;
                let (_, join) = self.submit_typed_lists(encoder, Dx12SubmissionQueue::Transfer, false)?;
                self.upload_ring.retire_used_pages(join);
                Ok(())
            })();
            if result.is_err() {
                if self.command_encoders.get(encoder).is_ok_and(|e| e.submitted) {
                    // No established join. A primary fence alone cannot
                    // authorize reuse of these staging bytes after Execute.
                    self.upload_ring.retire_used_pages(u64::MAX);
                } else {
                    self.upload_ring.discard_unsubmitted();
                }
                let _ = self.release_temporary_encoder(encoder);
            }
            result
        }

        fn read_texture_pixels(&mut self, texture_id: TextureId) -> Result<TextureReadback> {
            self.wait_for_pending_work()?;
            let (resource, desc, state) = {
                let texture = self.textures.get(texture_id)?;
                if !texture.desc.usage.contains(TextureUsage::COPY_SRC) {
                    return Err(Error::InvalidInput(
                        "texture readback requires COPY_SRC usage".to_string(),
                    ));
                }
                let resource = texture.resource.clone().ok_or_else(|| {
                    Error::Backend("DX12 texture has no native resource".to_string())
                })?;
                (resource, texture.desc.clone(), texture.state)
            };
            let bytes_per_row = desc
                .size
                .width()
                .checked_mul(desc.format.bytes_per_pixel())
                .ok_or_else(|| Error::InvalidInput("texture row size overflow".to_string()))?;
            let row_pitch =
                align_to_u32(u64::from(bytes_per_row), DX12_TEXTURE_DATA_PITCH_ALIGNMENT)?;
            let buffer_size = u64::from(row_pitch)
                .checked_mul(u64::from(desc.size.height()))
                .ok_or_else(|| Error::InvalidInput("texture readback size overflow".into()))?;
            let readback_desc = BufferDescriptor {
                label: Some("nova-gfx DX12 texture readback".to_string()),
                size: buffer_size,
                usage: BufferUsage::COPY_DST,
                memory_location: MemoryLocation::GpuToCpu,
            };
            let readback = create_buffer_resource(&self.device, &readback_desc)?;
            self.copy_texture_to_readback(&resource, state, &desc, &readback, row_pitch)?;

            let buffer_size = usize::try_from(buffer_size).map_err(|error| {
                Error::InvalidInput(format!("texture readback size overflow: {error}"))
            })?;
            let row_bytes = usize::try_from(bytes_per_row).map_err(|error| {
                Error::InvalidInput(format!("texture row size overflow: {error}"))
            })?;
            let row_pitch = usize::try_from(row_pitch).map_err(|error| {
                Error::InvalidInput(format!("texture row pitch overflow: {error}"))
            })?;
            let height = usize::try_from(desc.size.height()).map_err(|error| {
                Error::InvalidInput(format!("texture height overflow: {error}"))
            })?;
            let tight_len = row_bytes
                .checked_mul(height)
                .ok_or_else(|| Error::InvalidInput("texture readback length overflow".into()))?;
            let mut mapped = ptr::null_mut();
            let read_range = D3D12_RANGE {
                Begin: 0,
                End: buffer_size,
            };
            // SAFETY: The resource is a readback-heap buffer and the range covers its allocation.
            unsafe { readback.Map(0, Some(&raw const read_range), Some(&raw mut mapped)) }
                .map_err(|error| Error::Backend(error.to_string()))?;
            let Some(mapped) = NonNull::new(mapped.cast::<u8>()) else {
                let written_range = D3D12_RANGE { Begin: 0, End: 0 };
                // SAFETY: Map succeeded above and must be balanced before returning.
                unsafe { readback.Unmap(0, Some(&raw const written_range)) };
                return Err(Error::Backend(
                    "DX12 readback mapping returned a null pointer".to_string(),
                ));
            };
            let mut bytes = Vec::with_capacity(tight_len);
            for row in 0..height {
                // SAFETY: Each source row is contained by the mapped readback allocation.
                let source = unsafe {
                    std::slice::from_raw_parts(mapped.as_ptr().add(row * row_pitch), row_bytes)
                };
                bytes.extend_from_slice(source);
            }
            let written_range = D3D12_RANGE { Begin: 0, End: 0 };
            // SAFETY: This map was used for reading only and is balanced exactly once.
            unsafe { readback.Unmap(0, Some(&raw const written_range)) };
            Ok(TextureReadback {
                format: desc.format,
                size: desc.size,
                bytes_per_row,
                bytes,
            })
        }

        fn copy_texture_to_readback(
            &mut self,
            texture: &ID3D12Resource,
            old_state: D3D12_RESOURCE_STATES,
            desc: &TextureDescriptor,
            readback: &ID3D12Resource,
            row_pitch: u32,
        ) -> Result<()> {
            let allocator = create_command_allocator(&self.device)?;
            let command_list = create_command_list(&self.device, &allocator)?;
            if old_state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                record_transition_barrier(
                    &command_list,
                    texture,
                    old_state,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
            }
            let footprint =
                windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: windows::Win32::Graphics::Direct3D12::D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format_to_dxgi(desc.format),
                        Width: desc.size.width(),
                        Height: desc.size.height(),
                        Depth: 1,
                        RowPitch: row_pitch,
                    },
                };
            let mut destination = D3D12_TEXTURE_COPY_LOCATION {
                pResource: core::mem::ManuallyDrop::new(Some(readback.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            };
            let mut source = D3D12_TEXTURE_COPY_LOCATION {
                pResource: core::mem::ManuallyDrop::new(Some(texture.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            // SAFETY: Both resources are live and in copy-compatible states.
            unsafe {
                command_list.CopyTextureRegion(
                    &raw const destination,
                    0,
                    0,
                    0,
                    &raw const source,
                    None,
                );
            }
            release_texture_copy_location_resource(&mut destination);
            release_texture_copy_location_resource(&mut source);
            if old_state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                record_transition_barrier(
                    &command_list,
                    texture,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    old_state,
                );
            }
            // SAFETY: The command list is open and ready to close.
            unsafe { command_list.Close() }.map_err(|error| Error::Backend(error.to_string()))?;
            let executable: ID3D12CommandList = command_list
                .cast()
                .map_err(|error| Error::Backend(error.to_string()))?;
            // SAFETY: The command list is closed and belongs to this queue's device.
            unsafe { self.graphics_queue.ExecuteCommandLists(&[Some(executable)]) };
            self.wait_for_gpu()
        }

        /// Copies a byte range between two buffers and leaves the destination readable.
        ///
        /// Staging uploads use this to move CPU-written data into device-local memory. The
        /// destination is transitioned through `COPY_DEST` and left in `GENERIC_READ`, which
        /// covers vertex, index, constant, shader-resource, and copy-source use.
        fn copy_buffer_region(&mut self, copy: BufferRegionCopy<'_>) -> Result<()> {
            let BufferRegionCopy {
                source,
                source_state,
                source_offset,
                destination,
                destination_state,
                destination_final_state,
                destination_offset,
                len,
            } = copy;
            let allocator = create_command_allocator(&self.device)?;
            let command_list = create_command_list(&self.device, &allocator)?;
            if source_state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                record_transition_barrier(
                    &command_list,
                    source,
                    source_state,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
            }
            if destination_state != D3D12_RESOURCE_STATE_COPY_DEST {
                record_transition_barrier(
                    &command_list,
                    destination,
                    destination_state,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
            }
            // SAFETY: Both resources are live, in copy-compatible states, and the caller
            // validated that the copied range fits inside the destination buffer.
            unsafe {
                command_list.CopyBufferRegion(
                    destination,
                    destination_offset,
                    source,
                    source_offset,
                    len,
                );
            }
            if source_state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                record_transition_barrier(
                    &command_list,
                    source,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    source_state,
                );
            }
            if destination_state != destination_final_state {
                record_transition_barrier(
                    &command_list,
                    destination,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    destination_final_state,
                );
            }
            // SAFETY: The command list is open and ready to close.
            unsafe { command_list.Close() }.map_err(|error| Error::Backend(error.to_string()))?;
            let executable: ID3D12CommandList = command_list
                .cast()
                .map_err(|error| Error::Backend(error.to_string()))?;
            // SAFETY: The command list is closed and belongs to this queue's device.
            unsafe { self.graphics_queue.ExecuteCommandLists(&[Some(executable)]) };
            self.wait_for_gpu()
        }

        fn prepare_texture_copy(
            &mut self,
            desc: TextureWriteDescriptor,
            data: &[u8],
        ) -> Result<Dx12TextureCopyOwned> {
            let plan = self.prepare_texture_copy_plan(TextureWrite {
                descriptor: desc,
                data,
            })?;
            let allocation = self.upload_ring.allocate(plan.upload_layout.upload_size)?;
            self.stage_texture_copy(plan, allocation)
        }

        fn prepare_texture_copy_plan<'a>(
            &self,
            write: TextureWrite<'a>,
        ) -> Result<Dx12TextureCopyPlan<'a>> {
            let desc = write.descriptor;
            let texture = self.textures.get(desc.texture)?;
            if texture.desc.dimension != TextureDimension::D2 {
                return Err(Error::InvalidInput(
                    "batch 2D upload cannot write a D2Array".into(),
                ));
            }
            desc.validate_against(&texture.desc, write.data.len())?;
            let texture_resource = texture
                .resource
                .clone()
                .ok_or_else(|| Error::Backend("DX12 texture has no native resource".to_string()))?;
            let format = texture.desc.format;
            let upload_layout = texture_upload_layout(desc, format)?;
            Ok(Dx12TextureCopyPlan {
                subresource_index: desc.mip_level,
                write,
                texture: texture_resource,
                old_state: texture.state,
                format,
                upload_layout,
            })
        }

        fn stage_texture_copy(
            &mut self,
            plan: Dx12TextureCopyPlan<'_>,
            allocation: UploadAllocation,
        ) -> Result<Dx12TextureCopyOwned> {
            let desc = plan.write.descriptor;
            let upload =
                self.write_texture_upload_data(plan.write.data, plan.upload_layout, allocation)?;
            let upload_resource = self.upload_page_resource(upload.allocation.page_index)?;
            Ok(Dx12TextureCopyOwned {
                texture_id: desc.texture,
                upload: upload_resource,
                texture: plan.texture,
                old_state: plan.old_state,
                desc,
                subresource_index: plan.subresource_index,
                format: plan.format,
                upload_offset: upload.allocation.offset,
                row_pitch: upload.row_pitch,
            })
        }

        /// Creates a texture view record.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when the texture handle is invalid.
        fn create_texture_view(&mut self, desc: &TextureViewDescriptor) -> Result<TextureViewId> {
            let (texture_desc, resource) = {
                let texture = self.textures.get(desc.texture)?;
                let resource = texture.resource.clone().ok_or_else(|| {
                    Error::Backend("DX12 texture has no native resource".to_string())
                })?;
                (texture.desc.clone(), resource)
            };
            desc.validate_against(&texture_desc)?;
            let usage = texture_desc.usage;
            // A sampled view may cover a complete mip chain even when the
            // resource also supports COLOR_ATTACHMENT. Attachments themselves
            // must select one mip; sampled-only views own no RTV/DSV slot.

            let rtv_slot = if usage.contains(TextureUsage::COLOR_ATTACHMENT)
                && desc.mip_level_count == 1
            {
                let slot = self.rtv_heap.allocate()?;
                // SAFETY: Texture was created by this device with color attachment usage and RTV handle is valid.
                unsafe {
                    // The default view of a typed color resource selects mip zero
                    // and inherits its sample dimension (TEXTURE2DMS for MSAA).
                    // Only single-sample hierarchies can select a higher mip.
                    use windows::Win32::Graphics::Direct3D12::{
                        D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RENDER_TARGET_VIEW_DESC_0,
                        D3D12_RTV_DIMENSION_TEXTURE2D, D3D12_TEX2D_RTV,
                    };
                    let rtv = (desc.base_mip_level != 0).then(|| D3D12_RENDER_TARGET_VIEW_DESC {
                        Format: format_to_dxgi(desc.format),
                        ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_RTV {
                                MipSlice: desc.base_mip_level,
                                PlaneSlice: 0,
                            },
                        },
                    });
                    self.device.CreateRenderTargetView(
                        &resource,
                        rtv.as_ref().map(std::ptr::from_ref),
                        slot.cpu_handle,
                    );
                }
                Some(slot)
            } else {
                None
            };

            let dsv_slot = if usage.contains(TextureUsage::DEPTH_ATTACHMENT)
                && desc.base_mip_level == 0
                && desc.mip_level_count == 1
            {
                let slot = match self.dsv_heap.allocate() {
                    Ok(slot) => slot,
                    Err(error) => {
                        if let Some(slot) = rtv_slot {
                            self.rtv_heap.free(slot);
                        }
                        return Err(error);
                    }
                };
                // SAFETY: Texture was created by this device with depth usage and DSV handle is valid.
                unsafe {
                    // Multisampled depth needs the MS view dimension: TEXTURE2D over a
                    // multisampled resource is an invalid call that removes the device.
                    let view_dimension = if texture_desc.sample_count > 1 {
                        windows::Win32::Graphics::Direct3D12::D3D12_DSV_DIMENSION_TEXTURE2DMS
                    } else {
                        windows::Win32::Graphics::Direct3D12::D3D12_DSV_DIMENSION_TEXTURE2D
                    };
                    self.device.CreateDepthStencilView(
                        &resource,
                        Some(
                            &windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC {
                                Format: format_to_dxgi(desc.format),
                                ViewDimension: view_dimension,
                                ..Default::default()
                            },
                        ),
                        slot.cpu_handle,
                    );
                }
                Some(slot)
            } else {
                None
            };

            Ok(self.texture_views.insert(Dx12TextureView {
                texture: desc.texture,
                format: desc.format,
                base_mip_level: desc.base_mip_level,
                mip_level_count: desc.mip_level_count,
                rtv_slot,
                dsv_slot,
            }))
        }

        /// Creates a sampler record.
        #[expect(
            clippy::unnecessary_wraps,
            reason = "inherent helper mirrors the fallible ResourceDevice trait method"
        )]
        fn create_sampler(&mut self, desc: &SamplerDescriptor) -> Result<SamplerId> {
            desc.validate()?;
            Ok(self.samplers.insert(Dx12Sampler {
                mag_filter: desc.mag_filter,
                min_filter: desc.min_filter,
                mipmap_filter: desc.mipmap_filter,
                anisotropic: desc.anisotropic,
                address_mode_u: desc.address_mode_u,
                address_mode_v: desc.address_mode_v,
                address_mode_w: desc.address_mode_w,
                compare: desc.compare,
                border_color: desc.border_color.unwrap_or([0.0; 4]),
                lod_min_clamp: desc.lod_min_clamp,
                lod_max_clamp: desc.lod_max_clamp,
                lod_bias: desc.lod_bias,
            }))
        }

        /// Creates a bind group layout.
        fn create_bind_group_layout(
            &mut self,
            desc: &BindGroupLayoutDescriptor,
        ) -> Result<BindGroupLayoutId> {
            desc.validate()?;
            Ok(self
                .bind_group_layouts
                .insert(Dx12ResourceSetLayout { desc: desc.clone() }))
        }

        /// Creates a pipeline layout backed by a D3D12 root signature.
        fn create_pipeline_layout(
            &mut self,
            desc: &PipelineLayoutDescriptor,
        ) -> Result<PipelineLayoutId> {
            desc.validate()?;
            let layouts = desc
                .bind_group_layouts
                .iter()
                .copied()
                .map(|layout| Ok(self.bind_group_layouts.get(layout)?.desc.clone()))
                .collect::<Result<Vec<_>>>()?;
            let cache_key = stable_hash_debug(&layouts);
            let root_signature = create_root_signature(&self.device, &layouts)?;
            let draw_step_constants_root_index = draw_step_constants_root_index(&layouts)?;
            Ok(self.pipeline_layouts.insert(Dx12PipelineLayout {
                root_signature,
                bind_group_layouts: Arc::from(desc.bind_group_layouts.as_slice()),
                draw_step_constants_root_index,
                cache_key,
            }))
        }

        /// Creates a bind group and writes D3D12 descriptors.
        #[expect(
            clippy::too_many_lines,
            reason = "D3D12 descriptor writes stay together at the bind group FFI boundary"
        )]
        fn create_bind_group(&mut self, desc: &BindGroupDescriptor) -> Result<BindGroupId> {
            let layout = self.bind_group_layouts.get(desc.layout)?.desc.clone();
            desc.validate_against(&layout)?;
            let mut resource_tables = Vec::new();
            let mut sampler_tables = Vec::new();

            let mut owned_buffers = Vec::new();
            let mut sampler_index_table = None;
            let result = (|| {
                // Normalize once to root signature order. Callers may supply
                // bindings in any order, including interleaved samplers.
                for (position, entry) in layout.entries.iter().enumerate() {
                    let binding = desc.entries.get(position)
                        .filter(|binding| binding.binding == entry.binding)
                        .or_else(|| desc.entries.iter().find(|binding| binding.binding == entry.binding))
                        .ok_or_else(|| Error::InvalidInput(format!(
                            "bind group is missing binding {}", entry.binding
                        )))?;
                    match binding.resource {
                        BindingResource::Buffer(buffer_binding) => {
                            let buffer = self.buffers.get(buffer_binding.buffer)?;
                            buffer_binding.validate_against(buffer.desc.size)?;
                            let resource = buffer.resource.as_ref().ok_or_else(|| {
                                Error::Backend("DX12 buffer has no native resource".to_string())
                            })?;
                            match entry.binding_type {
                                BindingType::StorageTexture { .. } => {
                                    return Err(Error::Unavailable(
                                        "D3D12 storage textures need an unordered-access-view path"
                                            .into(),
                                    ));
                                }
                                BindingType::UniformBuffer => {
                                    validate_uniform_buffer_binding(
                                        buffer_binding,
                                        buffer.desc.size,
                                    )?;
                                }
                                BindingType::StorageBuffer
                                | BindingType::StorageBufferReadWrite => {
                                    validate_storage_buffer_binding(buffer_binding)?;
                                    if entry.binding_type == BindingType::StorageBufferReadWrite
                                        && (!buffer.desc.usage.contains(BufferUsage::STORAGE_WRITE)
                                            || buffer.desc.memory_location
                                                != MemoryLocation::GpuOnly)
                                    {
                                        return Err(Error::InvalidInput(
                                            "DX12 writable storage requires a GPU-only STORAGE_WRITE buffer".into(),
                                        ));
                                    }
                                }
                                BindingType::SampledTexture | BindingType::Sampler => {
                                    return Err(Error::InvalidInput(format!(
                                        "unexpected buffer binding type {:?}",
                                        entry.binding_type
                                    )));
                                }
                            }
                            let uniform = entry.binding_type == BindingType::UniformBuffer;
                            let descriptor_size = if uniform {
                                u64::from(align_to_u32(buffer_binding.size, 256)?)
                            } else {
                                buffer_binding.size
                            };
                            if !uniform {
                                u32::try_from(descriptor_size / 4)
                                    .map_err(|error| Error::InvalidInput(error.to_string()))?;
                            }
                            let descriptor_key =
                                if entry.binding_type == BindingType::StorageBufferReadWrite {
                                    DescriptorKey::WritableBuffer(
                                        buffer_binding.buffer,
                                        buffer_binding.offset,
                                        descriptor_size,
                                    )
                                } else {
                                    DescriptorKey::Buffer(
                                        buffer_binding.buffer,
                                        buffer_binding.offset,
                                        descriptor_size,
                                        uniform,
                                    )
                                };
                            let (slot, fresh) =
                                self.resource_heap.allocate_shared(descriptor_key)?;
                            if fresh {
                                match entry.binding_type {
                                    BindingType::StorageTexture { .. } => {
                                        unreachable!("storage textures are rejected above")
                                    }
                                    BindingType::UniformBuffer => {
                                        let size = align_to_u32(buffer_binding.size, 256)?;
                                        let desc =
                                windows::Win32::Graphics::Direct3D12::D3D12_CONSTANT_BUFFER_VIEW_DESC {
                                    BufferLocation: unsafe { resource.GetGPUVirtualAddress() }
                                        + buffer_binding.offset,
                                    SizeInBytes: size,
                                };
                                        // SAFETY: Resource heap CPU slot is valid and CBV desc references a live upload buffer.
                                        unsafe {
                                            self.device.CreateConstantBufferView(
                                                Some(&raw const desc),
                                                slot.cpu_handle,
                                            );
                                        }
                                    }
                                    BindingType::StorageBufferReadWrite => {
                                        let raw = windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                            Format: DXGI_FORMAT_R32_TYPELESS,
                                            ViewDimension: windows::Win32::Graphics::Direct3D12::D3D12_UAV_DIMENSION_BUFFER,
                                            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                                Buffer: windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_UAV {
                                                    FirstElement: buffer_binding.offset / 4,
                                                    NumElements: u32::try_from(buffer_binding.size / 4)
                                                        .map_err(|e| Error::InvalidInput(e.to_string()))?,
                                                    Flags: windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_UAV_FLAG_RAW,
                                                    ..Default::default()
                                                },
                                            },
                                        };
                                        // SAFETY: the validated writable buffer and heap slot are live.
                                        unsafe {
                                            self.device.CreateUnorderedAccessView(
                                                Some(resource),
                                                None,
                                                Some(&raw const raw),
                                                slot.cpu_handle,
                                            );
                                        }
                                    }
                                    BindingType::StorageBuffer => {
                                        let byte_offset = buffer_binding.offset;
                                        let byte_size = buffer_binding.size;
                                        let num_elements =
                                    u32::try_from(byte_size / 4).map_err(|error| {
                                        Error::InvalidInput(format!(
                                            "raw storage buffer element count overflow: {error}"
                                        ))
                                    })?;
                                        // Naga lowers WGSL storage buffers to HLSL ByteAddressBuffer, so
                                        // the SRV must be raw even when gfx-core carries a logical stride.
                                        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                                Format: DXGI_FORMAT_R32_TYPELESS,
                                ViewDimension:
                                    windows::Win32::Graphics::Direct3D12::D3D12_SRV_DIMENSION_BUFFER,
                                Shader4ComponentMapping: windows::Win32::Graphics::Direct3D12::D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Buffer: windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_SRV {
                                        FirstElement: byte_offset / 4,
                                        NumElements: num_elements,
                                        StructureByteStride: 0,
                                        Flags: windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_SRV_FLAG_RAW,
                                    },
                                },
                            };
                                        // SAFETY: SRV descriptor references a live buffer resource and heap slot.
                                        unsafe {
                                            self.device.CreateShaderResourceView(
                                                Some(resource),
                                                Some(&raw const desc),
                                                slot.cpu_handle,
                                            );
                                        }
                                    }
                                    BindingType::SampledTexture | BindingType::Sampler => {
                                        unreachable!(
                                            "unexpected buffer binding type was validated earlier"
                                        );
                                    }
                                }
                            }
                            resource_tables.push(Dx12DescriptorTable {
                                binding: binding.binding,
                                gpu_handle: slot.gpu_handle,
                                descriptor_index: slot.index,
                                resource: Some(binding.resource),
                            });
                        }
                        BindingResource::Texture(texture_binding) => {
                            let view = self.texture_views.get(texture_binding.texture_view)?;
                            let texture = self.textures.get(view.texture)?;
                            let resource = texture.resource.as_ref().ok_or_else(|| {
                                Error::Backend("DX12 texture has no native resource".to_string())
                            })?;
                            // Validate *before* shared descriptor allocation.
                            // An invalid view must not strand an allocated heap slot.
                            match entry.binding_type {
                                BindingType::StorageTexture { format, .. } => {
                                    if !texture.desc.usage.contains(TextureUsage::STORAGE)
                                        || view.format != format
                                        || !matches!(
                                            texture.desc.dimension,
                                            TextureDimension::D2 | TextureDimension::D3 { .. }
                                        )
                                        || texture.desc.sample_count != 1
                                        || view.mip_level_count != 1
                                        || format == Format::Depth32Float
                                    {
                                        return Err(Error::InvalidInput(
                                            "DX12 storage UAV requires one matching non-depth D2 mip".into(),
                                        ));
                                    }
                                }
                                BindingType::SampledTexture => {
                                    if !texture.desc.usage.contains(TextureUsage::SAMPLED) {
                                        return Err(Error::InvalidInput(
                                            "DX12 compute sampled image lacks SAMPLED usage".into(),
                                        ));
                                    }
                                }
                                _ => {
                                    return Err(Error::InvalidInput(
                                        "DX12 texture binding type mismatch".into(),
                                    ));
                                }
                            }
                            let is_storage =
                                matches!(entry.binding_type, BindingType::StorageTexture { .. });
                            let descriptor_key = if is_storage {
                                DescriptorKey::StorageTexture(texture_binding.texture_view)
                            } else {
                                DescriptorKey::Texture(texture_binding.texture_view)
                            };
                            let (slot, fresh) =
                                self.resource_heap.allocate_shared(descriptor_key)?;
                            if fresh {
                                if let BindingType::StorageTexture { format, .. } =
                                    entry.binding_type
                                {
                                    if !texture.desc.usage.contains(TextureUsage::STORAGE)
                                        || view.format != format
                                        || !matches!(
                                            texture.desc.dimension,
                                            TextureDimension::D2 | TextureDimension::D3 { .. }
                                        )
                                        || texture.desc.sample_count != 1
                                        || view.mip_level_count != 1
                                        || format == Format::Depth32Float
                                    {
                                        return Err(Error::InvalidInput(
                                            "DX12 storage UAV requires one matching non-depth D2 mip".into(),
                                        ));
                                    }
                                    let uav =
                                        windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                            Format: format_to_dxgi(view.format),
                                            ViewDimension: if matches!(texture.desc.dimension, TextureDimension::D3 { .. }) {
                                                windows::Win32::Graphics::Direct3D12::D3D12_UAV_DIMENSION_TEXTURE3D
                                            } else {
                                                windows::Win32::Graphics::Direct3D12::D3D12_UAV_DIMENSION_TEXTURE2D
                                            },
                                            Anonymous: if matches!(texture.desc.dimension, TextureDimension::D3 { .. }) {
                                                windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                                    Texture3D: windows::Win32::Graphics::Direct3D12::D3D12_TEX3D_UAV {
                                                        MipSlice: view.base_mip_level,
                                                        FirstWSlice: 0,
                                                        WSize: texture.desc.dimension.mip_depth(view.base_mip_level),
                                                    },
                                                }
                                            } else {
                                                windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                                    Texture2D: windows::Win32::Graphics::Direct3D12::D3D12_TEX2D_UAV {
                                                        MipSlice: view.base_mip_level,
                                                        PlaneSlice: 0,
                                                    },
                                                }
                                            },
                                            ..Default::default()
                                        };
                                    // SAFETY: UAV descriptor references a live storage texture
                                    // resource and a heap slot owned by this device.
                                    unsafe {
                                        self.device.CreateUnorderedAccessView(
                                            Some(resource),
                                            None,
                                            Some(&raw const uav),
                                            slot.cpu_handle,
                                        );
                                    }
                                    resource_tables.push(Dx12DescriptorTable {
                                        binding: binding.binding,
                                        gpu_handle: slot.gpu_handle,
                                        descriptor_index: slot.index,
                                        resource: Some(binding.resource),
                                    });
                                    continue;
                                }
                                let array_layers = texture.desc.dimension.layers();
                                let array = matches!(
                                    texture.desc.dimension,
                                    TextureDimension::D2Array { .. }
                                );
                                let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                                    Format: if view.format == Format::Depth32Float {
                                        windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_FLOAT
                                    } else {
                                        format_to_dxgi(view.format)
                                    },
                                    // Multisampled textures must use the MS view dimensions.
                                    ViewDimension: if matches!(texture.desc.dimension, TextureDimension::D3 { .. }) {
                                        windows::Win32::Graphics::Direct3D12::D3D12_SRV_DIMENSION_TEXTURE3D
                                    } else { match (array, texture.desc.sample_count > 1) {
                                        (false, false) => windows::Win32::Graphics::Direct3D12::D3D12_SRV_DIMENSION_TEXTURE2D,
                                        (true, false) => windows::Win32::Graphics::Direct3D12::D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                                        (false, true) => windows::Win32::Graphics::Direct3D12::D3D12_SRV_DIMENSION_TEXTURE2DMS,
                                        (true, true) => windows::Win32::Graphics::Direct3D12::D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY,
                                    } },
                                    Shader4ComponentMapping: windows::Win32::Graphics::Direct3D12::D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                                    Anonymous: if matches!(texture.desc.dimension, TextureDimension::D3 { .. }) {
                                        windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                            Texture3D: windows::Win32::Graphics::Direct3D12::D3D12_TEX3D_SRV {
                                                MostDetailedMip: view.base_mip_level,
                                                MipLevels: view.mip_level_count,
                                                ResourceMinLODClamp: 0.0,
                                            },
                                        }
                                    } else if array && texture.desc.sample_count > 1 {
                                        windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                            Texture2DMSArray: windows::Win32::Graphics::Direct3D12::D3D12_TEX2DMS_ARRAY_SRV {
                                                FirstArraySlice: 0,
                                                ArraySize: array_layers,
                                            },
                                        }
                                    } else if array {
                                        windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                            Texture2DArray: windows::Win32::Graphics::Direct3D12::D3D12_TEX2D_ARRAY_SRV {
                                                MostDetailedMip: view.base_mip_level,
                                                MipLevels: view.mip_level_count,
                                                FirstArraySlice: 0,
                                                ArraySize: array_layers,
                                                PlaneSlice: 0,
                                                ResourceMinLODClamp: 0.0,
                                            },
                                        }
                                    } else if texture.desc.sample_count > 1 {
                                        windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                            Texture2DMS: windows::Win32::Graphics::Direct3D12::D3D12_TEX2DMS_SRV {
                                                UnusedField_NothingToDefine: 0,
                                            },
                                        }
                                    } else {
                                        windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                            Texture2D: windows::Win32::Graphics::Direct3D12::D3D12_TEX2D_SRV {
                                                MostDetailedMip: view.base_mip_level,
                                                MipLevels: view.mip_level_count,
                                                PlaneSlice: 0,
                                                ResourceMinLODClamp: 0.0,
                                            },
                                        }
                                    },
                                };
                                // SAFETY: SRV descriptor references a live texture resource and heap slot.
                                unsafe {
                                    self.device.CreateShaderResourceView(
                                        Some(resource),
                                        Some(&raw const srv_desc),
                                        slot.cpu_handle,
                                    );
                                }
                            }
                            resource_tables.push(Dx12DescriptorTable {
                                binding: binding.binding,
                                gpu_handle: slot.gpu_handle,
                                descriptor_index: slot.index,
                                resource: Some(binding.resource),
                            });
                        }
                        BindingResource::Sampler(sampler_binding) => {
                            let sampler = self.samplers.get(sampler_binding.sampler)?;
                            let (slot, fresh) = self
                                .sampler_heap
                                .allocate_shared(DescriptorKey::Sampler(sampler_binding.sampler))?;
                            if fresh {
                                let sampler_desc = sampler_desc_to_dx12(sampler);
                                // SAFETY: Sampler heap CPU slot is valid and descriptor is self-contained.
                                unsafe {
                                    self.device
                                        .CreateSampler(&raw const sampler_desc, slot.cpu_handle);
                                }
                            }
                            sampler_tables.push(Dx12DescriptorTable {
                                binding: binding.binding,
                                gpu_handle: self.sampler_heap.gpu_start(),
                                descriptor_index: slot.index,
                                resource: Some(binding.resource),
                            });
                        }
                    }
                }
                if !sampler_tables.is_empty() {
                    let (table, buffer) = self.shared_sampler_table(&sampler_tables, &layout)?;
                    sampler_index_table = Some(table);
                    owned_buffers.push(buffer);
                }
                Ok(())
            })();
            let resources = Dx12ResourceSet {
                layout: desc.layout,
                desc: desc.clone(),
                sampler_root: layout.entries.iter()
                    .position(|entry| entry.binding_type == BindingType::Sampler)
                    .unwrap_or(resource_tables.len()),
                resource_tables,
                sampler_tables,
                sampler_index_table,
                owned_buffers,
            };
            if let Err(error) = result {
                self.release_resource_set_descriptors(&resources);
                return Err(error);
            }
            Ok(self.bind_groups.insert(resources))
        }

        /// Creates and validates a shader module.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when validation fails or when production code supplies
        /// HLSL without opting into the build/tool-only `shader-compiler` feature.
        fn create_shader_module(
            &mut self,
            desc: &ShaderModuleDescriptor,
        ) -> Result<ShaderModuleId> {
            desc.validate()?;
            let bytecode = match &desc.binary.code {
                ShaderCode::Hlsl(source) => {
                    #[cfg(feature = "shader-compiler")]
                    {
                        Dx12ShaderBytecode::Owned(compile_hlsl_to_dx_bytecode(
                            source,
                            &desc.binary.entry_point,
                            desc.binary.stage,
                        )?)
                    }
                    #[cfg(not(feature = "shader-compiler"))]
                    {
                        let _ = source;
                        return Err(Error::Shader(
                            "DX12 runtime HLSL compilation is disabled; provide precompiled D3D bytecode or explicitly enable gfx-dx12/shader-compiler for a build tool or shader experiment"
                                .to_string(),
                        ));
                    }
                }
                ShaderCode::DxBytecode(bytecode) => Dx12ShaderBytecode::Owned(bytecode.clone()),
                ShaderCode::DxBytecodeStatic(bytecode) => Dx12ShaderBytecode::Static(*bytecode),
                ShaderCode::Glsl(_)
                | ShaderCode::Spirv(_)
                | ShaderCode::Msl(_)
                | ShaderCode::MetallibStatic(_) => {
                    return Err(Error::Shader(
                        "DX12 shader module requires precompiled D3D bytecode".to_string(),
                    ));
                }
            };
            let cache_key = shader_module_cache_key(
                desc.binary.stage,
                &desc.binary.entry_point,
                bytecode.as_slice(),
            );
            Ok(self.shader_modules.insert(Dx12ShaderModule {
                stage: desc.binary.stage,
                entry_point: desc.binary.entry_point.clone(),
                bytecode,
                cache_key,
            }))
        }

        /// Creates a render pass record.
        #[expect(
            clippy::unnecessary_wraps,
            reason = "inherent helper mirrors the fallible PipelineDevice trait method"
        )]
        fn create_render_pass(&mut self, desc: &RenderPassDescriptor) -> Result<RenderPassId> {
            desc.validate()?;
            Ok(self.render_passes.insert(Dx12RenderPass {
                color_formats: desc
                    .color_attachments
                    .iter()
                    .map(|attachment| attachment.format)
                    .collect(),
                depth_format: desc
                    .depth_attachment
                    .as_ref()
                    .map(|attachment| attachment.format),
                stencil_format: desc
                    .depth_attachment
                    .as_ref()
                    .and_then(|attachment| attachment.stencil_format),
                sample_count: desc.sample_count,
            }))
        }

        /// Creates a graphics render pipeline record.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when validation or shader handles fail.
        fn create_render_pipeline(
            &mut self,
            desc: &RenderPipelineDescriptor,
            _viewport_extent: gfx_core::Extent2d,
        ) -> Result<RenderPipelineId> {
            desc.validate()?;
            let vertex_shader = self.shader_modules.get(desc.vertex_shader)?;
            let fragment_shader = self.shader_modules.get(desc.fragment_shader)?;
            if vertex_shader.stage != ShaderStage::Vertex {
                return Err(Error::InvalidInput(
                    "vertex shader module must use ShaderStage::Vertex".to_string(),
                ));
            }
            if fragment_shader.stage != ShaderStage::Fragment {
                return Err(Error::InvalidInput(
                    "fragment shader module must use ShaderStage::Fragment".to_string(),
                ));
            }
            let render_pass = self.render_passes.get(desc.render_pass)?;
            if desc.depth_state.is_some() && render_pass.depth_format.is_none() {
                return Err(Error::InvalidInput(
                    "DX12 depth pipeline requires a render pass depth attachment".to_string(),
                ));
            }
            if desc.color_targets.len() != render_pass.color_formats.len()
                || desc
                    .color_targets
                    .iter()
                    .zip(render_pass.color_formats.iter())
                    .any(|(target, format)| target.format != *format)
            {
                return Err(Error::InvalidInput(
                    "DX12 pipeline color targets and render pass attachments differ".to_string(),
                ));
            }
            let (
                root_signature,
                draw_step_constants_root_index,
                bind_group_layouts,
                pipeline_layout_cache_key,
            ) = if let Some(pipeline_layout) = desc.pipeline_layout {
                let pipeline_layout = self.pipeline_layouts.get(pipeline_layout)?;
                (
                    pipeline_layout.root_signature.clone(),
                    pipeline_layout.draw_step_constants_root_index,
                    pipeline_layout.bind_group_layouts.clone(),
                    pipeline_layout.cache_key,
                )
            } else {
                (
                    create_empty_root_signature(&self.device)?,
                    0,
                    Arc::from(Vec::new()),
                    stable_hash_bytes(b"nova-dx12-empty-root-signature"),
                )
            };
            let pipeline_state = create_pipeline_state(
                &self.device,
                &root_signature,
                vertex_shader,
                fragment_shader,
                &desc.color_targets,
                render_pass.depth_format,
                render_pass.sample_count,
                desc.depth_state,
                desc.raster,
                pipeline_layout_cache_key,
                self.pipeline_cache_dir.as_deref(),
                self.pipeline_cache_limit_bytes,
            )?;
            let indirect_signature = Some(compute::create_indirect_signature(
                &self.device,
                &root_signature,
                draw_step_constants_root_index,
                false,
            )?);
            let indirect_signature_indexed = Some(compute::create_indirect_signature(
                &self.device,
                &root_signature,
                draw_step_constants_root_index,
                true,
            )?);
            Ok(self.render_pipelines.insert(Dx12RenderPipeline {
                color_targets: desc.color_targets.clone(),
                primitive_topology: desc.primitive_topology,
                pipeline_state: Some(pipeline_state),
                root_signature: Some(root_signature),
                bind_group_layouts,
                draw_step_constants_root_index,
                indirect_signature,
                indirect_signature_indexed,
            }))
        }

        /// Creates a command encoder record.
        fn create_command_encoder(
            &mut self,
            _desc: &CommandEncoderDescriptor,
        ) -> Result<CommandEncoderId> {
            // An explicit encoder can be submitted without recording any commands.
            self.acquire_direct_encoder(true)
        }

        // Internal passes always reset with their own initial PSO before submitting.
        // Clear a retired list here only for callers allowed to submit it empty.
        fn acquire_direct_encoder(&mut self, initialize_empty: bool) -> Result<CommandEncoderId> {
            // Only poll when the idle cache is empty; a completed fence gives us
            // exclusive command-allocator ownership without stalling the CPU.
            if self.free_command_encoders.is_empty() && !self.deferred_command_encoders.is_empty() {
                self.poll_cleanup();
            }

            if let Some(retired) = self.free_command_encoders.pop() {
                if initialize_empty {
                    let allocator = retired.allocator.as_ref().ok_or_else(|| {
                        Error::Backend("retired DX12 encoder is missing its allocator".into())
                    })?;
                    let command_list = retired.command_list.as_ref().ok_or_else(|| {
                        Error::Backend("retired DX12 encoder is missing its command list".into())
                    })?;
                    // SAFETY: Only completed DIRECT submissions enter this pool.
                    unsafe {
                        allocator.Reset().map_err(|error| Error::Backend(error.to_string()))?;
                        command_list.Reset(allocator, None).map_err(|error| Error::Backend(error.to_string()))?;
                        command_list.Close().map_err(|error| Error::Backend(error.to_string()))?;
                    }
                }
                return Ok(self.command_encoders.insert(retired));
            }

            let allocator = create_command_allocator(&self.device)?;
            let command_list = create_command_list(&self.device, &allocator)?;
            // SAFETY: Newly created command lists start open; close it so frame recording can reset it.
            unsafe { command_list.Close() }
                .map_err(|error| Error::Backend(error.to_string()))?;
            let timestamps = if self.timestamp_frequency.is_some() {
                match create_dx12_timestamp_queries(
                    &self.device,
                    "nova-gfx DX12 frame timestamps",
                ) {
                    Ok(queries) => Some(queries),
                    Err(error) => {
                        log::warn!("nova-gfx DX12 frame timestamps unavailable: {error}");
                        None
                    }
                }
            } else {
                None
            };
            Ok(self.command_encoders.insert(Dx12CommandEncoder {
                command_type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                allocator: Some(allocator),
                command_list: Some(command_list),
                timestamps,
                ..Default::default()
            }))
        }

        /// A type-matched one-shot command allocator/list for independent
        /// COMPUTE or COPY queues. These command lists are not recyclable as
        /// DIRECT command lists and retire after the primary GPU join fence.
        fn create_typed_queue_command_encoder(
            &mut self,
            kind: D3D12_COMMAND_LIST_TYPE,
        ) -> Result<CommandEncoderId> {
            if kind != D3D12_COMMAND_LIST_TYPE_COMPUTE && kind != D3D12_COMMAND_LIST_TYPE_COPY {
                return Err(Error::InvalidInput(
                    "typed async queue encoder must be COMPUTE or COPY".into(),
                ));
            }
            // SAFETY: The allocator matches the exact native queue type.
            let allocator: ID3D12CommandAllocator =
                unsafe { self.device.CreateCommandAllocator(kind) }.map_err(|error| {
                    Error::Backend(format!("DX12 typed queue command allocator: {error}"))
                })?;
            // SAFETY: Matching allocator/list types are bound to this device.
            let command_list: ID3D12GraphicsCommandList = unsafe {
                self.device.CreateCommandList(
                    0,
                    kind,
                    &allocator,
                    Option::<&ID3D12PipelineState>::None,
                )
            }
            .map_err(|error| Error::Backend(format!("DX12 typed queue command list: {error}")))?;
            // SAFETY: New list starts open; reset path expects it closed.
            unsafe { command_list.Close() }.map_err(|error| Error::Backend(error.to_string()))?;
            Ok(self.command_encoders.insert(Dx12CommandEncoder {
                command_type: kind,
                allocator: Some(allocator),
                command_list: Some(command_list),
                timestamps: None,
                ..Default::default()
            }))
        }

        fn create_compute_command_encoder(&mut self) -> Result<CommandEncoderId> {
            self.create_typed_queue_command_encoder(D3D12_COMMAND_LIST_TYPE_COMPUTE)
        }

        fn create_copy_command_encoder(&mut self) -> Result<CommandEncoderId> {
            self.create_typed_queue_command_encoder(D3D12_COMMAND_LIST_TYPE_COPY)
        }

        /// Release graphics/transfer resource states on the PRIMARY DIRECT
        /// queue before native COMPUTE or COPY. Neither typed queue can
        /// transition from graphics-only states. GPU-side Wait on the primary
        /// fence, emitted by the caller, makes these COMMON states visible.
        ///
        /// UPLOAD heaps remain permanently GENERIC_READ; they may be read as
        /// native copy/compute sources, but cannot be promoted to COMMON.
        fn prepare_native_queue_buffers(
            &mut self,
            buffers: impl IntoIterator<Item = BufferId>,
        ) -> Result<()> {
            let mut transitions = std::collections::HashMap::<
                BufferId,
                (ID3D12Resource, D3D12_RESOURCE_STATES),
            >::new();
            for id in buffers {
                let buffer = self.buffers.get(id)?;
                if buffer.desc.memory_location == MemoryLocation::CpuToGpu
                    || buffer.state == D3D12_RESOURCE_STATE_COMMON
                {
                    continue;
                }
                let native = buffer.resource.as_ref().ok_or_else(|| {
                    Error::Backend("DX12 asynchronous buffer has no native allocation".into())
                })?;
                transitions
                    .entry(id)
                    .or_insert_with(|| (native.clone(), buffer.state));
            }
            if transitions.is_empty() {
                return Ok(());
            }
            let encoder = self.acquire_direct_encoder(false)?;
            let release = (|| -> Result<u64> {
                self.begin_texture_command_encoder(encoder, None)?;
                let command = self
                    .command_encoders
                    .get(encoder)?
                    .command_list
                    .as_ref()
                    .ok_or_else(|| {
                        Error::Backend("DX12 native queue release has no command list".into())
                    })?;
                for (resource, state) in transitions.values() {
                    record_transition_barrier(
                        command,
                        resource,
                        *state,
                        D3D12_RESOURCE_STATE_COMMON,
                    );
                }
                self.finish_texture_command_encoder(encoder)?;
                self.submit_without_wait(encoder)
            })();
            let fence_value = match release {
                Ok(value) => value,
                Err(error) => {
                    let _ = self.release_temporary_encoder(encoder);
                    return Err(error);
                }
            };
            let encoder = self.command_encoders.take(encoder)?;
            self.deferred_command_encoders
                .push(DeferredDx12CommandEncoder {
                    fence_value,
                    _encoder: encoder,
                });
            // Resource state changes are published only after the direct
            // release command list has been accepted. The typed queue will
            // GPU-wait on a newer primary timeline value before execution.
            for (id, _) in transitions {
                self.buffers.get_mut(id)?.state = D3D12_RESOURCE_STATE_COMMON;
            }
            Ok(())
        }

        /// Records a draw call with optional bind groups.
        fn record_draw_desc(
            &mut self,
            encoder: CommandEncoderId,
            draw: &DrawDescriptor,
        ) -> Result<()> {
            let _encoder = self.command_encoders.get(encoder)?;
            let RenderTarget::Swapchain { swapchain, .. } = draw.pass.target else {
                return Err(Error::Unavailable(
                    "DX12 offscreen render target is not implemented yet".to_string(),
                ));
            };
            let _swapchain = self.swapchains.get(swapchain)?;
            let render_pass = self.render_passes.get(draw.pass.render_pass)?;
            if render_pass.color_formats.len() != 1 {
                return Err(Error::InvalidInput(
                    "DX12 record_draw_desc requires exactly one color attachment".to_string(),
                ));
            }
            let _pipeline = self.render_pipelines.get(draw.pipeline)?;
            for bind_group in &draw.bind_groups {
                let _ = self.bind_groups.get(*bind_group)?;
            }
            Ok(())
        }

        /// Submits a command encoder.
        ///
        /// # Errors
        ///
        /// Returns [`Error`] when the encoder is invalid.
        fn submit(&mut self, encoder: CommandEncoderId) -> Result<()> {
            let fence_value = self.submit_without_wait(encoder)?;
            self.wait_for_fence_value(fence_value)?;
            self.submitted_frames = self.submitted_frames.saturating_add(1);
            self.poll_cleanup();
            Ok(())
        }

        fn submit_without_wait(&mut self, encoder: CommandEncoderId) -> Result<u64> {
            self.validate_swapchain_submission(encoder)?;
            self.check_device_removed("DX12 submit preflight")?;
            let command_list = {
                let encoder = self.command_encoders.get(encoder)?;
                encoder.command_list.clone().ok_or_else(|| {
                    Error::Backend("DX12 command encoder has no command list".to_string())
                })?
            };
            let command_list: ID3D12CommandList = command_list
                .cast()
                .map_err(|error| Error::Backend(error.to_string()))?;
            // SAFETY: Command list is closed and ready to execute on this queue.
            self.command_encoders.get_mut(encoder)?.submitted = true;
            unsafe {
                self.graphics_queue
                    .ExecuteCommandLists(&[Some(command_list)]);
            };
            let fence_value = self.signal_frame()?;
            self.check_device_removed("DX12 submit")?;
            Ok(fence_value)
        }

        /// Submit an offscreen 3D command list on the second native DIRECT
        /// queue. Both waits are queued on the GPU; the CPU never polls a
        /// fence here. All earlier main-queue uploads complete before 3D,
        /// and later GUI composition waits for this producer's color target.
        fn submit_sidecar_deferred(&mut self, encoder: CommandEncoderId) -> Result<SubmissionId> {
            self.submit_sidecar_deferred_native(encoder, false)
        }

        /// The sidecar DIRECT queue accepts ordinary graphics or compute
        /// DIRECT command lists. The optional producer identity has its OWN
        /// sidecar fence; encoder allocation is still retired using the
        /// primary-queue GPU join fence. Neither path performs a CPU wait.
        fn submit_sidecar_deferred_native(
            &mut self,
            encoder: CommandEncoderId,
            track_sidecar_producer: bool,
        ) -> Result<SubmissionId> {
            let (queue, fence) = match (&self.sidecar_queue, &self.sidecar_fence) {
                (Some(queue), Some(fence)) => (queue.clone(), fence.clone()),
                _ if !track_sidecar_producer => return self.submit_deferred(encoder),
                _ => {
                    return Err(Error::Unavailable(
                        "DX12 independent DIRECT queue is unavailable".into(),
                    ));
                }
            };
            self.validate_swapchain_submission(encoder)?;
            self.check_device_removed("DX12 sidecar submit preflight")?;
            let command_list = {
                let encoder = self.command_encoders.get(encoder)?;
                encoder.command_list.clone().ok_or_else(|| {
                    Error::Backend("DX12 sidecar encoder has no command list".into())
                })?
            };
            let executable: ID3D12CommandList = command_list
                .cast()
                .map_err(|error| Error::Backend(error.to_string()))?;
            // First graphics release: prior uploads, compute and transient
            // resource writes must be visible to the offscreen producer.
            let producer_input = self.signal_frame()?;
            unsafe { queue.Wait(&self.fence, producer_input) }
                .map_err(|error| Error::Backend(format!("DX12 sidecar queue wait: {error}")))?;
            self.command_encoders.get_mut(encoder)?.submitted = true;
            unsafe { queue.ExecuteCommandLists(&[Some(executable)]) };
            let producer_output = self.next_sidecar_fence_value;
            self.next_sidecar_fence_value = producer_output.checked_add(1).ok_or_else(|| {
                Error::InvalidInput("DX12 sidecar producer fence timeline exhausted".into())
            })?;
            unsafe { queue.Signal(&fence, producer_output) }
                .map_err(|error| Error::Backend(format!("DX12 sidecar queue signal: {error}")))?;
            // The primary queue waits on the GPU for offscreen writes and
            // attachment transitions before consuming the result.
            unsafe { self.graphics_queue.Wait(&fence, producer_output) }
                .map_err(|error| Error::Backend(format!("DX12 GUI queue wait: {error}")))?;
            let fence_value = self.signal_frame()?;
            self.check_device_removed("DX12 sidecar submit")?;
            let encoder = self.command_encoders.take(encoder)?;
            self.deferred_command_encoders
                .push(DeferredDx12CommandEncoder {
                    fence_value,
                    _encoder: encoder,
                });
            self.submitted_frames = self.submitted_frames.saturating_add(1);
            self.poll_cleanup();
            Ok(if track_sidecar_producer {
                self.submissions.insert(Dx12Submission {
                    fence_value: producer_output,
                    queue: Dx12SubmissionQueue::Sidecar,
                    ready_wake: None,
                })
            } else {
                self.submissions.insert(Dx12Submission {
                    fence_value,
                    queue: Dx12SubmissionQueue::Primary,
                    ready_wake: None,
                })
            })
        }

        /// Execute a COMPUTE-typed native command list on the dedicated
        /// queue. Both dependency waits are GPU-side, never CPU fence waits.
        /// Encoder COM resources retire only when the later primary join
        /// fence confirms COMPUTE completion.
        fn submit_dedicated_compute_deferred(
            &mut self,
            encoder: CommandEncoderId,
        ) -> Result<SubmissionId> {
            self.submit_dedicated_typed_deferred(encoder, Dx12SubmissionQueue::Compute)
        }

        /// GPU-to-GPU buffer relocation through the actual COPY-only
        /// command queue. The PRIMARY queue first releases each participating
        /// DEFAULT buffer to COMMON. The COPY queue then implicitly promotes
        /// COMMON to COPY_SOURCE/COPY_DEST and decays back to COMMON when its
        /// typed command list completes, before Graphics can consume it.
        ///
        /// Staging/upload resources remain GENERIC_READ and can only be copy
        /// sources. Every source/destination byte range is validated before
        /// the first native command or resource-state mutation.
        fn submit_copy_buffer_batch_native(
            &mut self,
            queue: gfx_core::GpuQueueId,
            copies: &[gfx_core::GpuBufferCopy],
        ) -> Result<SubmissionId> {
            if queue
                != (gfx_core::GpuQueueId {
                    family: 0,
                    index: 3,
                })
                || self.async_transfer.is_none()
            {
                return Err(Error::Unavailable(
                    "DX12 dedicated typed COPY queue is unavailable".into(),
                ));
            }
            if copies.is_empty() {
                return Err(Error::InvalidInput("native COPY batch is empty".into()));
            }
            let mut native = Vec::with_capacity(copies.len());
            let mut resources = Vec::with_capacity(copies.len() * 2);
            for copy in copies {
                copy.validate()?;
                let source = self.buffers.get(copy.source)?;
                let dest = self.buffers.get(copy.destination)?;
                if !source.desc.usage.contains(BufferUsage::COPY_SRC)
                    || !dest.desc.usage.contains(BufferUsage::COPY_DST)
                {
                    return Err(Error::InvalidInput(
                        "native COPY requires COPY_SRC and COPY_DST buffer usage".into(),
                    ));
                }
                if dest.desc.memory_location != MemoryLocation::GpuOnly {
                    return Err(Error::InvalidInput(
                        "native COPY destination must be GPU-only memory".into(),
                    ));
                }
                if source.desc.memory_location != MemoryLocation::GpuOnly
                    && source.desc.memory_location != MemoryLocation::CpuToGpu
                {
                    return Err(Error::InvalidInput(
                        "native COPY source must be GPU-only or UPLOAD memory".into(),
                    ));
                }
                if copy
                    .source_offset
                    .checked_add(copy.bytes)
                    .is_none_or(|end| end > source.desc.size)
                    || copy
                        .destination_offset
                        .checked_add(copy.bytes)
                        .is_none_or(|end| end > dest.desc.size)
                {
                    return Err(Error::InvalidInput(
                        "native COPY byte range is out of bounds".into(),
                    ));
                }
                let source_native = source
                    .resource
                    .as_ref()
                    .ok_or_else(|| {
                        Error::Backend("native COPY source allocation is missing".into())
                    })?
                    .clone();
                let destination_native = dest
                    .resource
                    .as_ref()
                    .ok_or_else(|| {
                        Error::Backend("native COPY destination allocation is missing".into())
                    })?
                    .clone();
                native.push((
                    source_native,
                    destination_native,
                    copy.source_offset,
                    copy.destination_offset,
                    copy.bytes,
                ));
                resources.extend([copy.source, copy.destination]);
            }
            self.prepare_native_queue_buffers(resources)?;
            let encoder = self.create_copy_command_encoder()?;
            // D3D12 command allocators do not by themselves own all
            // referenced GPU allocations. Keep every native Copy source and
            // destination alive until the actual cross-queue join fence (or
            // through device teardown on a partial native Signal failure).
            let retained = native
                .iter()
                .flat_map(|(source, destination, ..)| [source.clone(), destination.clone()])
                .collect::<Vec<_>>();
            self.command_encoders.get_mut(encoder)?.native_buffer_owners = retained;
            let result = (|| -> Result<SubmissionId> {
                self.begin_texture_command_encoder(encoder, None)?;
                let command = self
                    .command_encoders
                    .get(encoder)?
                    .command_list
                    .as_ref()
                    .ok_or_else(|| {
                        Error::Backend("DX12 typed COPY encoder is missing its command list".into())
                    })?;
                for (source, destination, src_offset, dest_offset, bytes) in &native {
                    // SAFETY: Both D3D12 resources and byte ranges are live,
                    // validated and non-aliasing. The COPY queue implicitly
                    // promotes their COMMON/UPLOAD read states; it does not
                    // accept a graphics-only resource transition barrier.
                    unsafe {
                        command.CopyBufferRegion(
                            destination,
                            *dest_offset,
                            source,
                            *src_offset,
                            *bytes,
                        );
                    }
                }
                self.finish_texture_command_encoder(encoder)?;
                self.submit_dedicated_copy_deferred(encoder)
            })();
            if result.is_err() {
                let _ = self.release_temporary_encoder(encoder);
            }
            result
        }

        fn submit_dedicated_copy_deferred(
            &mut self,
            encoder: CommandEncoderId,
        ) -> Result<SubmissionId> {
            self.submit_dedicated_typed_deferred(encoder, Dx12SubmissionQueue::Transfer)
        }

        /// Strict native COMPUTE/COPY queue submission. The command
        /// allocator/list type MUST match the queue. Earlier primary
        /// upload/release barriers and later graphics accesses are ordered
        /// exclusively by GPU-side queue Wait/Signal, never a host fence wait.
        fn submit_dedicated_typed_deferred(
            &mut self,
            encoder: CommandEncoderId,
            kind: Dx12SubmissionQueue,
        ) -> Result<SubmissionId> {
            let (fence_value, _) = self.submit_typed_lists(encoder, kind, true)?;
            Ok(self.submissions.insert(Dx12Submission {
                fence_value,
                queue: kind,
                ready_wake: None,
            }))
        }

        fn submit_typed_lists(
            &mut self,
            encoder: CommandEncoderId,
            kind: Dx12SubmissionQueue,
            wait_for_primary: bool,
        ) -> Result<(u64, u64)> {
            let expected_type = match kind {
                Dx12SubmissionQueue::Compute => D3D12_COMMAND_LIST_TYPE_COMPUTE,
                Dx12SubmissionQueue::Transfer => D3D12_COMMAND_LIST_TYPE_COPY,
                _ => {
                    return Err(Error::InvalidInput(
                        "dedicated typed submission requires COMPUTE or COPY".into(),
                    ));
                }
            };
            self.validate_swapchain_submission(encoder)?;
            self.check_device_removed("DX12 dedicated typed queue preflight")?;
            let recorded = self.command_encoders.get(encoder)?;
            if recorded.command_type != expected_type {
                return Err(Error::InvalidInput(
                    "DX12 command list type does not match its native queue".into(),
                ));
            }
            let executable: ID3D12CommandList = recorded
                .command_list
                .as_ref()
                .ok_or_else(|| {
                    Error::Backend("DX12 dedicated typed encoder has no native command list".into())
                })?
                .cast()
                .map_err(|error| Error::Backend(error.to_string()))?;
            let native = match kind {
                Dx12SubmissionQueue::Compute => self.async_compute.as_ref(),
                Dx12SubmissionQueue::Transfer => self.async_transfer.as_ref(),
                _ => None,
            }
            .ok_or_else(|| {
                Error::Unavailable("DX12 requested dedicated queue is unavailable".into())
            })?;
            let queue = native.queue.clone();
            let fence = native.fence.clone();
            let fence_value = native.next_fence_value;
            let next = fence_value.checked_add(1).ok_or_else(|| {
                Error::InvalidInput("DX12 dedicated queue fence timeline exhausted".into())
            })?;
            match kind {
                Dx12SubmissionQueue::Compute => self.async_compute.as_mut(),
                Dx12SubmissionQueue::Transfer => self.async_transfer.as_mut(),
                _ => None,
            }
            .expect("validated dedicated GPU queue")
            .next_fence_value = next;
            if wait_for_primary {
                // GPU-side Wait establishes PRIMARY release -> native COMPUTE/COPY.
                let input = self.signal_frame()?;
                // SAFETY: This native queue and the primary fence belong to one
                // D3D12 device. Wait is GPU-only and ordered before execution.
                unsafe { queue.Wait(&self.fence, input) }.map_err(|error| {
                    Error::Backend(format!("DX12 {:?} input GPU Wait: {error}", kind,))
                })?;
            }
            self.command_encoders.get_mut(encoder)?.submitted = true;
            // SAFETY: The recorded allocator/list kind matches the executing
            // native COMPUTE/COPY queue and stays alive until the join fence.
            unsafe { queue.ExecuteCommandLists(&[Some(executable)]) };
            // SAFETY: Producer Signal is ordered after actual GPU commands.
            unsafe { queue.Signal(&fence, fence_value) }.map_err(|error| {
                Error::Backend(format!("DX12 {:?} producer Signal: {error}", kind,))
            })?;
            // SAFETY: Future graphics work cannot access writable buffers
            // until the typed queue has completed its native commands.
            unsafe { self.graphics_queue.Wait(&fence, fence_value) }.map_err(|error| {
                Error::Backend(format!("DX12 {:?} -> Graphics GPU Wait: {error}", kind,))
            })?;
            let join = self.signal_frame()?;
            self.check_device_removed("DX12 dedicated typed queue submit")?;
            let encoder_resource = self.command_encoders.take(encoder)?;
            self.deferred_command_encoders
                .push(DeferredDx12CommandEncoder {
                    fence_value: join,
                    _encoder: encoder_resource,
                });
            self.submitted_frames = self.submitted_frames.saturating_add(1);
            self.poll_cleanup();
            Ok((fence_value, join))
        }

        fn submit_deferred(&mut self, encoder: CommandEncoderId) -> Result<SubmissionId> {
            let fence_value = self.submit_without_wait(encoder)?;
            let encoder = self.command_encoders.take(encoder)?;
            self.deferred_command_encoders
                .push(DeferredDx12CommandEncoder {
                    fence_value,
                    _encoder: encoder,
                });
            self.submitted_frames = self.submitted_frames.saturating_add(1);
            self.poll_cleanup();
            Ok(self.submissions.insert(Dx12Submission {
                fence_value,
                queue: Dx12SubmissionQueue::Primary,
                ready_wake: None,
            }))
        }

        fn submission_fence(&self, queue: Dx12SubmissionQueue) -> Result<ID3D12Fence> {
            match queue {
                Dx12SubmissionQueue::Primary => Ok(self.fence.clone()),
                Dx12SubmissionQueue::Sidecar => self
                    .sidecar_fence
                    .clone()
                    .ok_or_else(|| Error::Unavailable("DX12 sidecar fence is unavailable".into())),
                Dx12SubmissionQueue::Compute => self
                    .async_compute
                    .as_ref()
                    .map(|native| native.fence.clone())
                    .ok_or_else(|| Error::Unavailable("DX12 Compute fence is unavailable".into())),
                Dx12SubmissionQueue::Transfer => self
                    .async_transfer
                    .as_ref()
                    .map(|native| native.fence.clone())
                    .ok_or_else(|| Error::Unavailable("DX12 Copy fence is unavailable".into())),
            }
        }

        fn poll_submission(&mut self, submission_id: SubmissionId) -> Result<SubmissionStatus> {
            self.poll_cleanup();
            let (queue, fence_value) = {
                let submission = self.submissions.get(submission_id)?;
                (submission.queue, submission.fence_value)
            };
            let fence = self.submission_fence(queue)?;
            // SAFETY: This native fence is owned by the same live device as
            // the submission, and remains alive until the device is dropped.
            let completed = unsafe { fence.GetCompletedValue() };
            if completed == u64::MAX {
                let _failed = self.submissions.take(submission_id)?;
                return Ok(SubmissionStatus::Failed(format!(
                    "DX12 {:?} fence signaled device removal: {}",
                    queue,
                    self.device_removed_reason()
                )));
            }
            if completed >= fence_value {
                let _completed = self.submissions.take(submission_id)?;
                Ok(SubmissionStatus::Complete)
            } else if let Err(error) = self.check_device_removed("DX12 submission poll") {
                let _failed = self.submissions.take(submission_id)?;
                Ok(SubmissionStatus::Failed(error.to_string()))
            } else {
                Ok(SubmissionStatus::Pending)
            }
        }

        fn wait_submission(&mut self, submission_id: SubmissionId) -> Result<()> {
            let (queue, fence_value) = {
                let submission = self.submissions.get(submission_id)?;
                (submission.queue, submission.fence_value)
            };
            let result = if queue == Dx12SubmissionQueue::Primary {
                self.wait_for_fence_value(fence_value)
            } else {
                // Explicit blocking drain / resize path only. The GPU performs
                // the cross-queue wait; normal streaming never waits on CPU.
                let fence = self.submission_fence(queue)?;
                // SAFETY: The producer signaled this valid device fence before
                // exposing its SubmissionId. Queue::Wait is GPU-side only.
                unsafe { self.graphics_queue.Wait(&fence, fence_value) }.map_err(|error| {
                    Error::Backend(format!("DX12 native queue drain dependency: {error}"))
                })?;
                let witness = self.signal_frame()?;
                self.wait_for_fence_value(witness)
            };
            match result {
                Ok(()) => {
                    let _completed = self.submissions.take(submission_id)?;
                    self.poll_cleanup();
                    Ok(())
                }
                Err(error) => {
                    let _failed = self.submissions.take(submission_id)?;
                    self.deferred_command_encoders.clear();
                    Err(error)
                }
            }
        }

        fn record_texture_passes(
            &mut self,
            passes: &[RenderPassCommands<'_>],
            tags: Option<&[Option<gfx_core::GpuTimestampTag>]>,
            independent: bool,
            counts: &[&[gfx_core::IndirectCountBinding]],
            plans: &[Arc<gfx_core::DrawRunPlan>],
        ) -> Result<Option<SubmissionId>> {
            if !plans.is_empty() && (plans.len() != passes.len() || !counts.is_empty()) {
                return Err(Error::InvalidInput("DX12 packed run metadata mismatch".into()));
            }
            if !counts.is_empty() && counts.len() != passes.len() {
                return Err(Error::InvalidInput("DX12 count table length mismatch".into()));
            }
            if tags.is_some_and(|t| t.len() != passes.len()) {
                return Err(Error::InvalidInput(
                    "offscreen GPU tag count mismatch".into(),
                ));
            }
            if passes.is_empty() {
                return Ok(None);
            }

            let mut target_states = Vec::<(TextureId, D3D12_RESOURCE_STATES)>::new();
            for pass in passes {
                for texture_view in pass.color_attachments {
                    let texture_id = self.texture_views.get(*texture_view)?.texture;
                    if target_states
                        .iter()
                        .all(|(known_texture, _)| *known_texture != texture_id)
                    {
                        target_states.push((texture_id, self.textures.get(texture_id)?.state));
                    }
                }
            }

            let encoder = self.acquire_direct_encoder(false)?;
            // A Clear-only texture pass is valid. The first pass may have no
            // draws (for example, an isolated blur source clear); find the
            // first real PSO, or reset the list without a PSO when all passes
            // consist solely of attachment clears.
            let initial_step = passes.iter().find_map(|pass| pass.commands.first());
            let result = self
                .begin_texture_command_encoder(encoder, initial_step)
                .and_then(|()| {
                    for (index, pass) in passes.iter().enumerate() {
                        self.record_texture_pass(
                            encoder,
                            pass.color_attachments,
                            pass.resolve_target,
                            pass.render_pass,
                            pass.commands,
                            pass.color_load_op,
                            pass.depth_attachment,
                            pass.clear_region,
                            pass.viewport,
                            tags.and_then(|t| t[index]).filter(|tag| {
                                tag.stage == gfx_core::GpuTimestampStage::Raster
                                    || tag.stage == gfx_core::GpuTimestampStage::DrawIndirect
                                    && plans.get(index).map_or_else(|| {
                                        !pass.commands.is_empty() && pass.commands.iter().all(|command| {
                                            matches!(command, RenderCommand::DrawIndirect(_) | RenderCommand::DrawIndexedIndirect(_))
                                        })
                                    }, |plan| plan.indirect_only())
                            }),
                            counts.get(index).copied().unwrap_or(&[]),
                            plans.get(index).map(Arc::as_ref),
                        )?;
                    }
                    Ok(())
                })
                .and_then(|()| self.finish_texture_command_encoder(encoder))
                .and_then(|()| {
                    if independent {
                        self.submit_sidecar_deferred(encoder)
                    } else {
                        self.submit_temporary_encoder_id(encoder)
                    }
                });
            match result {
                Ok(submission) => Ok(Some(submission)),
                Err(error) => {
                    let submitted = self.command_encoders.get(encoder)?.submitted;
                    self.release_temporary_encoder(encoder)?;
                    if !submitted {
                        for (texture_id, state) in &target_states {
                            self.textures.get_mut(*texture_id)?.state = *state;
                        }
                    }
                    Err(error)
                }
            }
        }

        fn begin_texture_command_encoder(
            &mut self,
            encoder_id: CommandEncoderId,
            first_step: Option<&RenderCommand>,
        ) -> Result<()> {
            let (allocator, command_list) = {
                let encoder = self.command_encoders.get(encoder_id)?;
                let allocator = encoder.allocator.clone().ok_or_else(|| {
                    Error::Backend("DX12 command encoder has no allocator".to_string())
                })?;
                let command_list = encoder.command_list.clone().ok_or_else(|| {
                    Error::Backend("DX12 command encoder has no command list".to_string())
                })?;
                (allocator, command_list)
            };
            let pipeline_state = first_step
                .map(|step| {
                    self.render_pipelines
                        .get(step.pipeline())?
                        .pipeline_state
                        .clone()
                        .ok_or_else(|| {
                            Error::Backend("DX12 pipeline has no native pipeline state".to_string())
                        })
                })
                .transpose()?;

            // SAFETY: This new allocator is not referenced by an in-flight command list.
            unsafe { allocator.Reset() }.map_err(|error| Error::Backend(error.to_string()))?;
            // D3D12 permits a null initial PSO. Draws bind their own PSO in
            // record_texture_pass, so a Clear-only batch needs none.
            // SAFETY: The command list is closed and the allocator is fence-safe.
            unsafe { command_list.Reset(&allocator, pipeline_state.as_ref()) }
                .map_err(|error| Error::Backend(error.to_string()))?;
            Ok(())
        }

        fn finish_texture_command_encoder(&self, encoder_id: CommandEncoderId) -> Result<()> {
            let command_list = self
                .command_encoders
                .get(encoder_id)?
                .command_list
                .as_ref()
                .ok_or_else(|| {
                    Error::Backend("DX12 command encoder has no command list".to_string())
                })?;
            // SAFETY: The batch command list is open and has finished recording all passes.
            unsafe { command_list.Close() }.map_err(|error| {
                Error::Backend(format!(
                    "DX12 command close: {error}; {}",
                    d3d12_messages(&self.device)
                ))
            })
        }

        fn record_and_present_timed(
            &mut self,
            swapchain: SwapchainId,
            render_pass: RenderPassId,
            steps: &[RenderCommand],
            clear_color: ClearColor,
            depth_attachment: Option<DepthAttachment>,
            damage: Option<ScissorRect>,
        ) -> Result<(SubmissionId, gfx_core::PresentTimings)> {
            let render_damage = self.prepare_swapchain_damage(swapchain, damage)?;
            let encoder_started = Instant::now();
            let encoder = self.acquire_direct_encoder(false)?;
            let command_encoder_create = encoder_started.elapsed();
            let record_started = Instant::now();
            let result = self.record_swapchain_pass(
                encoder,
                swapchain,
                render_pass,
                steps,
                clear_color,
                depth_attachment,
                render_damage,
            );
            let command_record = record_started.elapsed();
            let submit_started = Instant::now();
            let result = result.and_then(|()| Self::submit_deferred(self, encoder));
            let queue_submit = submit_started.elapsed();
            let submission = match result {
                Ok(submission) => submission,
                Err(error) => {
                    let _release_result = self.release_temporary_encoder(encoder);
                    return Err(error);
                }
            };
            let present_started = Instant::now();
            self.present_region(swapchain, 0, render_damage)?;
            Ok((
                submission,
                gfx_core::PresentTimings {
                    command_encoder_create,
                    command_record,
                    queue_submit,
                    queue_present: present_started.elapsed(),
                    ..Default::default()
                },
            ))
        }

        fn submit_temporary_encoder(&mut self, encoder: CommandEncoderId) -> Result<()> {
            self.submit_temporary_encoder_id(encoder).map(|_| ())
        }

        fn submit_temporary_encoder_id(
            &mut self,
            encoder: CommandEncoderId,
        ) -> Result<SubmissionId> {
            self.submit_deferred(encoder)
        }

        fn finish_temporary_encoder(
            &mut self,
            encoder: CommandEncoderId,
            result: Result<()>,
        ) -> Result<()> {
            match result {
                Ok(()) => {
                    let encoder = self.command_encoders.take(encoder)?;
                    self.release_encoder_resources(encoder);
                    Ok(())
                }
                Err(error) => {
                    let _release_result = self.release_temporary_encoder(encoder);
                    Err(error)
                }
            }
        }

        fn release_temporary_encoder(&mut self, encoder: CommandEncoderId) -> Result<()> {
            if !self.command_encoders.get(encoder)?.submitted {
                let encoder = self.command_encoders.take(encoder)?;
                self.release_encoder_resources(encoder);
            } else {
                let encoder = self.command_encoders.take(encoder)?;
                if encoder.command_type != D3D12_COMMAND_LIST_TYPE_DIRECT {
                    // The dedicated queue might have accepted Execute but
                    // failed to signal/join. A later primary DIRECT fence is
                    // unrelated and CANNOT certify its completion. Hold typed
                    // allocator, command list and referenced GPU buffers until
                    // native device teardown rather than recycling memory.
                    log::error!(
                        "DX12 typed native queue submit failed after Execute; quarantining encoder until device teardown"
                    );
                    self.orphaned_native_encoders.push(encoder);
                } else {
                    // Existing DIRECT-queue recovery: the next primary fence
                    // covers submitted work in that queue's FIFO order.
                    self.deferred_command_encoders
                        .push(DeferredDx12CommandEncoder {
                            fence_value: self.next_fence_value,
                            _encoder: encoder,
                        });
                }
            }
            Ok(())
        }

        /// Returns whether the swapchain can accept another frame without blocking.
        ///
        /// The DXGI frame-latency handle is queried with a zero timeout because Nova presentation
        /// runs on the device owner's thread. Parking that thread delays input dispatch, view updates, timers,
        /// and every renderer-owned animation in the window.
        ///
        /// # Errors
        ///
        /// Returns an error if the swapchain handle is stale or the native wait query fails.
        pub fn swapchain_frame_ready(&self, swapchain: SwapchainId) -> Result<bool> {
            let record = self.swapchains.get(swapchain)?;
            let Some(handle) = record.frame_latency_waitable else {
                return Ok(true);
            };
            record.frame_pacing.ready(handle)
        }

        fn present(&mut self, swapchain: SwapchainId, _image_index: u32) -> Result<()> {
            self.present_region(swapchain, _image_index, None)
        }

        fn present_region(
            &mut self,
            swapchain: SwapchainId,
            _image_index: u32,
            damage: Option<ScissorRect>,
        ) -> Result<()> {
            self.check_device_removed("DX12 present preflight")?;
            self.swapchains.get_mut(swapchain)?.resize_retirement = None;
            let result = {
                let swapchain = self.swapchains.get_mut(swapchain)?;
                let supports_tearing =
                    swapchain.creation_flags & (DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32) != 0;
                let (sync_interval, flags) =
                    present_mode_to_dxgi(swapchain.config.present_mode, supports_tearing);
                // Apply only when the native rectangle must change, at Present
                // when a frame matching the new drawable is ready.
                if swapchain.applied_source_extent != Some(swapchain.source_extent) {
                    let source: IDXGISwapChain2 = swapchain
                        .swapchain
                        .cast()
                        .map_err(|error| Error::Backend(error.to_string()))?;
                    // SAFETY: source_extent was validated against the allocated backbuffers.
                    unsafe {
                        source.SetSourceSize(swapchain.source_extent.width(), swapchain.source_extent.height())
                    }
                    .map_err(|error| Error::Backend(error.to_string()))?;
                    swapchain.applied_source_extent = Some(swapchain.source_extent);
                }
                let result = if let Some(damage) = damage.filter(|_| swapchain.partial_presentation)
                {
                    let mut rect = Self::damage_to_dxgi_rect(damage)?;
                    let parameters = DXGI_PRESENT_PARAMETERS {
                        DirtyRectsCount: 1,
                        pDirtyRects: &raw mut rect,
                        pScrollRect: ptr::null_mut(),
                        pScrollOffset: ptr::null_mut(),
                    };
                    let swapchain1: IDXGISwapChain1 = swapchain
                        .swapchain
                        .cast()
                        .map_err(|error| Error::Backend(error.to_string()))?;
                    // SAFETY: The swapchain and damage rectangle remain valid for the call.
                    unsafe { swapchain1.Present1(sync_interval, flags, &raw const parameters) }
                } else {
                    // SAFETY: Swapchain is valid and command submission has completed recording.
                    unsafe { swapchain.swapchain.Present(sync_interval, flags) }
                };
                result
            };
            result
                .ok()
                .map_err(|error| self.backend_error("DXGI Present", &error))?;
            {
                let swapchain = self.swapchains.get_mut(swapchain)?;
                swapchain.frame_pacing.consume_ready();
                let presented_frame_index =
                    usize::try_from(swapchain.frame_index).map_err(|error| {
                        Error::InvalidInput(format!("swapchain frame index overflow: {error}"))
                    })?;
                let pending_damage = swapchain
                    .pending_damage
                    .get_mut(presented_frame_index)
                    .ok_or_else(|| {
                        Error::Backend("DX12 swapchain damage index is out of bounds".to_string())
                    })?;
                *pending_damage = Dx12BackBufferDamage::Clean;
            }
            let publication = {
                let record = self.swapchains.get_mut(swapchain)?;
                // SAFETY: Swapchain is valid after a successful Present call.
                record.frame_index = unsafe { record.swapchain.GetCurrentBackBufferIndex() };
                // Present advanced the buffer index even if tree publication fails.
                Self::publish_composition_content(record)
            };
            if let Err(error) = publication {
                // No frame completion handle reaches the renderer on error. Retire the
                // already submitted writes before its upload slot can be reused.
                self.retire_swapchain(swapchain)?;
                return Err(error);
            }
            Ok(())
        }

        fn prepare_swapchain_damage(
            &mut self,
            swapchain: SwapchainId,
            damage: Option<ScissorRect>,
        ) -> Result<Option<ScissorRect>> {
            let swapchain = self.swapchains.get_mut(swapchain)?;
            if !swapchain.partial_presentation {
                return Ok(None);
            }
            for pending_damage in &mut swapchain.pending_damage {
                pending_damage.accumulate(damage);
            }
            let frame_index = usize::try_from(swapchain.frame_index).map_err(|error| {
                Error::InvalidInput(format!("swapchain frame index overflow: {error}"))
            })?;
            let pending_damage = swapchain.pending_damage.get(frame_index).ok_or_else(|| {
                Error::Backend("DX12 swapchain damage index is out of bounds".to_string())
            })?;
            Ok(pending_damage.present_damage())
        }

        fn damage_to_dxgi_rect(damage: ScissorRect) -> Result<RECT> {
            Ok(RECT {
                left: i32::try_from(damage.x).map_err(|error| {
                    Error::InvalidInput(format!("damage left overflow: {error}"))
                })?,
                top: i32::try_from(damage.y).map_err(|error| {
                    Error::InvalidInput(format!("damage top overflow: {error}"))
                })?,
                right: i32::try_from(damage.x.saturating_add(damage.width)).map_err(|error| {
                    Error::InvalidInput(format!("damage right overflow: {error}"))
                })?,
                bottom: i32::try_from(damage.y.saturating_add(damage.height)).map_err(|error| {
                    Error::InvalidInput(format!("damage bottom overflow: {error}"))
                })?,
            })
        }

        /// Destroys a buffer once in-flight GPU work has retired.
        fn destroy_buffer(&mut self, buffer: BufferId) -> Result<()> {
            let buffer = self.buffers.take(buffer)?;
            self.defer_release(DeferredDx12Release::Buffer(buffer));
            Ok(())
        }

        /// Destroys a texture once in-flight GPU work has retired.
        fn destroy_texture(&mut self, texture: TextureId) -> Result<()> {
            let texture = self.textures.take(texture)?;
            self.defer_release(DeferredDx12Release::Texture(texture));
            Ok(())
        }

        /// Destroys a texture view once in-flight GPU work has retired.
        fn destroy_texture_view(&mut self, view: TextureViewId) -> Result<()> {
            let view = self.texture_views.take(view)?;
            self.defer_release(DeferredDx12Release::TextureView(view));
            Ok(())
        }

        /// Destroys a sampler.
        fn destroy_sampler(&mut self, sampler: SamplerId) -> Result<()> {
            let _sampler = self.samplers.take(sampler)?;
            Ok(())
        }

        /// Destroys a bind group layout.
        fn destroy_bind_group_layout(&mut self, layout: BindGroupLayoutId) -> Result<()> {
            let _layout = self.bind_group_layouts.take(layout)?;
            Ok(())
        }

        /// Destroys a bind group once in-flight GPU work has retired.
        ///
        /// Shader-visible descriptor slots are recycled only after the fence
        /// completes so in-flight command lists never observe rewritten tables.
        fn destroy_bind_group(&mut self, bind_group: BindGroupId) -> Result<()> {
            let bind_group = self.bind_groups.take(bind_group)?;
            self.defer_release(DeferredDx12Release::BindGroup(bind_group));
            Ok(())
        }

        /// Destroys a pipeline layout.
        fn destroy_pipeline_layout(&mut self, layout: PipelineLayoutId) -> Result<()> {
            let _layout = self.pipeline_layouts.take(layout)?;
            Ok(())
        }

        /// Destroys a shader module.
        fn destroy_shader_module(&mut self, shader: ShaderModuleId) -> Result<()> {
            self.compute.remove_shader(shader);
            let _shader = self.shader_modules.take(shader)?;
            Ok(())
        }

        /// Destroys a render pass.
        fn destroy_render_pass(&mut self, render_pass: RenderPassId) -> Result<()> {
            let _render_pass = self.render_passes.take(render_pass)?;
            Ok(())
        }

        /// Destroys a render pipeline.
        fn destroy_render_pipeline(&mut self, pipeline: RenderPipelineId) -> Result<()> {
            let _pipeline = self.render_pipelines.take(pipeline)?;
            Ok(())
        }

        /// Destroys a command encoder once in-flight GPU work has retired.
        fn destroy_command_encoder(&mut self, encoder: CommandEncoderId) -> Result<()> {
            let encoder = self.command_encoders.take(encoder)?;
            self.defer_release(DeferredDx12Release::CommandEncoder(encoder));
            Ok(())
        }

        /// Destroys a swapchain.
        ///
        /// Unlike ordinary GPU buffers, an HWND-bound DXGI swapchain must not
        /// outlive the native window whose renderer is being retired. The
        /// GPU owner holds its HWND keep-alive only until renderer destruction
        /// returns; deferring the swapchain COM release past that point can
        /// leave DXGI attached to an already-destroyed child HWND.
        ///
        /// This is a window-destruction barrier, not a resize-frame barrier:
        /// ResizeBuffers follows the separate resize path. Run the fence wait
        /// on the GPU owner, never on the Windows UI message thread.
        fn destroy_swapchain(&mut self, swapchain: SwapchainId) -> Result<()> {
            log::debug!(target: "nova_dx12_surface", "DX12 swapchain close: taking registry record");
            let mut swapchain = self.swapchains.take(swapchain)?;
            log::debug!(target: "nova_dx12_surface", "DX12 swapchain close: resetting frame pacing");
            swapchain.frame_pacing.reset();
            let started_at = Instant::now();
            log::debug!(
                target: "nova_dx12_surface",
                "DX12 swapchain close: draining GPU work before native HWND retirement"
            );
            // This also retires deferred backbuffer references and descriptor
            // releases created earlier in this renderer's teardown.
            // Submission fences are signaled before Present, so a completed
            // submission does not cover DXGI's later queue work. Signal here
            // to retire presentation as well before releasing native resources.
            let drained = self.wait_for_pending_work();
            let detached = if let Some(composition) = &swapchain.composition {
                // SAFETY: this final owner retires the HWND attachment before releasing
                // the active content and any unpresented candidate.
                unsafe {
                    composition
                        ._target
                        .SetRoot(None)
                        .and_then(|()| composition._device.Commit())
                }
                .map_err(|error| Error::Backend(error.to_string()))
            } else {
                Ok(())
            };
            // Release IDXGISwapChain3, its backbuffer COM references and the
            // DirectComposition attachment *before* returning control to the caller.
            // On device removal, drop the swapchain even if the wait fails.
            log::debug!(target: "nova_dx12_surface", "DX12 swapchain close: releasing native resources drain_result={drained:?}");
            drop(swapchain);
            let elapsed = started_at.elapsed();
            if elapsed >= Duration::from_millis(16) {
                log::warn!(
                    target: "nova_dx12_surface",
                    "DX12 swapchain close: GPU retirement and COM release took {} us",
                    elapsed.as_micros()
                );
            } else {
                log::debug!(
                    target: "nova_dx12_surface",
                    "DX12 swapchain close completed in {} us",
                    elapsed.as_micros()
                );
            }
            drained.and(detached)
        }

        /// Destroys a surface.
        fn destroy_surface(&mut self, surface: SurfaceId) -> Result<()> {
            let _surface = self.surfaces.take(surface)?;
            Ok(())
        }

        /// Polls and releases deferred resources.
        pub fn poll_cleanup(&mut self) {
            let completed_fence = match self.completed_fence_value("ID3D12Fence::GetCompletedValue")
            {
                Ok(completed_fence) => completed_fence,
                Err(error) => {
                    log!(
                        log::Level::Warn,
                        "DX12 deferred cleanup observed device removal: {error}"
                    );
                    self.deferred_command_encoders.clear();
                    let _dead_uploads = self.pending_texture_uploads.drain_all();
                    let releases = self.deferred_releases.drain_all();
                    for payload in releases {
                        self.release_deferred_payload(payload);
                    }
                    return;
                }
            };
            // Command lists submitted on this queue cannot be reset until
            // their fence has completed. Recycle both native COM objects as a
            // unit, with bounded residency under GPU memory pressure.
            let free_encoders = &mut self.free_command_encoders;
            let free_upload_copy = &mut self.free_upload_copy;
            let resource_heap = &mut self.resource_heap;
            let compute = &mut self.compute;
            let command_encoder_pool_capacity = self.command_encoder_pool_capacity;
            let timestamp_frequency = self.timestamp_frequency;
            let last_frame_gpu_timestamps = &mut self.last_frame_gpu_timestamps;
            let completed_frame_probes = &mut self.completed_frame_probes;
            let gpu_work_samples = &mut self.gpu_work_samples;
            let gpu_draw_query_pool = &mut self.gpu_draw_query_pool;
            let graphics = &self.graphics_queue;
            let transfer = &self.async_transfer;
            self.deferred_command_encoders.retain_mut(|pending| {
                if pending.fence_value > completed_fence {
                    return true;
                }
                if pending._encoder.command_type == D3D12_COMMAND_LIST_TYPE_COPY
                    && trace_queue_timeline()
                    && let (Some(queue), Some(query)) = (transfer, pending._encoder.timestamps.as_ref())
                    && let Ok((start, end)) = read_dx12_timestamp_ticks(&query.readback)
                {
                    let kind = if pending._encoder.gpu_work_tag.is_some() { "buffer_copy" } else { "copy" };
                    trace_interval(kind, &queue.queue, start, end);
                }
                if pending._encoder.frame_probe
                    && let (Some(queries), Some(frequency)) =
                        (pending._encoder.timestamps.as_ref(), timestamp_frequency)
                    && let Ok((start, end)) = read_dx12_timestamp_ticks(&queries.readback)
                {
                    let sample = FrameGpuTimestamps {
                        duration_ticks: end.saturating_sub(start),
                        frequency,
                    };
                    *last_frame_gpu_timestamps = Some(sample);
                    if completed_frame_probes.len() >= 128 {
                        completed_frame_probes.pop_front();
                    }
                    completed_frame_probes.push_back((pending.fence_value, sample));
                }
                if let (Some(tag), Some(queries), Some(frequency)) = (
                    pending._encoder.gpu_work_tag.take(),
                    pending._encoder.timestamps.as_ref(),
                    pending
                        ._encoder
                        .gpu_work_frequency_hz
                        .or(timestamp_frequency),
                ) && let Ok((start, end)) = read_dx12_timestamp_ticks(&queries.readback)
                {
                    gpu_work_samples.push(gfx_core::GpuTimestampSample {
                        tag,
                        duration_ticks: end.saturating_sub(start),
                        frequency_hz: frequency,
                    });
                }
                for (tag, queries) in pending._encoder.gpu_draw_queries.drain(..) {
                    if let Some(frequency) = timestamp_frequency
                        && let Ok((start, end)) = read_dx12_timestamp_ticks(&queries.readback)
                    {
                        if trace_queue_timeline() {
                            trace_interval("draw", graphics, start, end);
                        }
                        gpu_work_samples.push(gfx_core::GpuTimestampSample {
                            tag,
                            duration_ticks: end.saturating_sub(start),
                            frequency_hz: frequency,
                        });
                    }
                    if gpu_draw_query_pool.len() < command_encoder_pool_capacity.saturating_mul(4) {
                        gpu_draw_query_pool.push(queries);
                    }
                }
                // Typed COMPUTE lists are not recycled as DIRECT lists,
                // but their GPU-complete two-slot timestamp query resources
                // can safely join the existing bounded reusable query pool.
                if pending._encoder.command_type == D3D12_COMMAND_LIST_TYPE_COMPUTE
                    && let Some(queries) = pending._encoder.timestamps.take()
                    && gpu_draw_query_pool.len() < command_encoder_pool_capacity.saturating_mul(4)
                {
                    gpu_draw_query_pool.push(queries);
                }
                for resources in pending._encoder.compute_resources.drain(..) {
                    resources.release(resource_heap);
                }
                for resource in pending._encoder.indirect_resources.drain(..) {
                    compute.recycle_indirect(resource, true);
                }
                // The primary join completed and all timestamp reads are
                // finished. Keep one COPY list separate from the DIRECT
                // pool. Drop owners, submission flags and tags on retirement.
                if pending._encoder.command_type == D3D12_COMMAND_LIST_TYPE_COPY
                    && free_upload_copy.is_none()
                {
                    *free_upload_copy = Some(Dx12CommandEncoder {
                        command_type: D3D12_COMMAND_LIST_TYPE_COPY,
                        allocator: pending._encoder.allocator.take(),
                        command_list: pending._encoder.command_list.take(),
                        timestamps: pending._encoder.timestamps.take(),
                        ..Default::default()
                    });
                }
                if pending._encoder.command_type == D3D12_COMMAND_LIST_TYPE_DIRECT
                    && free_encoders.len() < command_encoder_pool_capacity
                {
                    free_encoders.push(Dx12CommandEncoder {
                        command_type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        allocator: pending._encoder.allocator.take(),
                        command_list: pending._encoder.command_list.take(),
                        timestamps: pending._encoder.timestamps.take(),
                        ..Default::default()
                    });
                }
                false
            });
            let completed_uploads = self
                .pending_texture_uploads
                .collect_completed(completed_fence);
            for commands in completed_uploads {
                self.recycle_upload_commands(commands);
            }
            let releases = self.deferred_releases.collect_completed(completed_fence);
            for payload in releases {
                self.release_deferred_payload(payload);
            }
            self.upload_ring.complete_fence(completed_fence);
            let retained_page_count = self.upload_ring.trim_idle_pages();
            self.trim_upload_pages(retained_page_count);
        }

        /// Returns whether the graphics queue still owns work that must retire
        /// before swapchain-dependent resources can be replaced.
        pub fn poll_gpu_work(&mut self) -> Result<bool> {
            self.poll_cleanup();
            let completed = self.completed_fence_value("ID3D12Fence::GetCompletedValue")?;
            Ok(completed < self.next_fence_value.saturating_sub(1))
        }

        fn trim_upload_pages(&mut self, retained_page_count: usize) {
            self.upload_pages.truncate(retained_page_count);
        }

        /// Releases completed upload/staging caches without touching live GPU resources.
        pub fn trim_memory(&mut self, level: MemoryTrimLevel) -> Result<()> {
            if matches!(level, MemoryTrimLevel::Light) { self.draw_run_plans.retain(|plan| plan.is_live()); }
            else { self.draw_run_plans.clear(); }
            if matches!(level, MemoryTrimLevel::Light) {
                self.poll_cleanup();
                return Ok(());
            }

            self.wait_for_pending_work()?;
            self.compute.trim_indirect();
            let target_idle_pages = if matches!(level, MemoryTrimLevel::Moderate) {
                1
            } else {
                0
            };
            let (retained_page_count, released_pages) =
                self.upload_ring.reclaim_idle_pages(target_idle_pages);
            for index in released_pages {
                if let Some(page) = self.upload_pages.get_mut(index) {
                    *page = None;
                }
            }
            self.trim_upload_pages(retained_page_count);

            let retained_upload_commands = if matches!(level, MemoryTrimLevel::Moderate) {
                1
            } else {
                0
            };
            self.upload_command_pool.truncate(retained_upload_commands);
            self.free_command_encoders
                .truncate(retained_upload_commands);
            // Completed timestamp heaps and their readback buffers are idle
            // native resources. Keep only the same small warm pool as encoders.
            self.gpu_draw_query_pool.truncate(retained_upload_commands);
            if matches!(level, MemoryTrimLevel::Aggressive) {
                self.free_upload_copy = None;
                self.upload_pages.shrink_to_fit();
                self.upload_command_pool.shrink_to_fit();
                self.free_command_encoders.shrink_to_fit();
                self.deferred_command_encoders.shrink_to_fit();
                self.gpu_draw_query_pool.shrink_to_fit();
            }
            Ok(())
        }

        /// Queues `payload` for release once every submission recorded so far has
        /// retired on the GPU, or releases it immediately when the GPU already
        /// caught up. This replaces full-device stalls on the destroy path.
        fn defer_release(&mut self, payload: DeferredDx12Release) {
            let retire_fence = self.next_fence_value.saturating_sub(1);
            match self.completed_fence_value("ID3D12Fence::GetCompletedValue") {
                Ok(completed) if completed >= retire_fence => {
                    self.release_deferred_payload(payload);
                }
                Ok(_) => self.deferred_releases.retire(retire_fence, payload),
                // Device removal: the GPU can no longer touch the resource.
                Err(_) => self.release_deferred_payload(payload),
            }
        }

        fn release_deferred_payload(&mut self, payload: DeferredDx12Release) {
            match payload {
                DeferredDx12Release::TextureView(view) => {
                    if let Some(slot) = view.rtv_slot {
                        self.rtv_heap.free(slot);
                    }
                    if let Some(slot) = view.dsv_slot {
                        self.dsv_heap.free(slot);
                    }
                }
                DeferredDx12Release::BindGroup(bind_group) => {
                    self.release_resource_set_descriptors(&bind_group);
                }
                DeferredDx12Release::Swapchain(swapchain) => drop(swapchain),
                DeferredDx12Release::CommandEncoder(encoder) => {
                    self.release_encoder_resources(encoder)
                }
                DeferredDx12Release::Buffer(_) | DeferredDx12Release::Texture(_) => {}
            }
        }

        fn release_encoder_resources(&mut self, mut encoder: Dx12CommandEncoder) {
            if !encoder.submitted {
                for (id, state) in encoder.buffer_states.drain() {
                    if let Ok(buffer) = self.buffers.get_mut(id) {
                        buffer.state = state;
                    }
                }
            }
            for resources in encoder.compute_resources.drain(..) {
                resources.release(&mut self.resource_heap);
            }
            for resource in encoder.indirect_resources.drain(..) {
                self.compute.recycle_indirect(resource, encoder.submitted);
            }
        }

        /// Returns live resource statistics.
        #[must_use]
        fn resource_stats(&self) -> ResourceStats {
            let upload_capacity_bytes = self
                .upload_pages
                .iter()
                .flatten()
                .map(|page| page.size)
                .sum::<u64>();
            let resource_bytes =
                self.buffers
                    .values()
                    .map(|buffer| buffer.desc.size)
                    .sum::<u64>()
                    .saturating_add(
                        self.textures
                            .values()
                            .map(|texture| texture.desc.byte_size())
                            .sum::<u64>(),
                    )
                    .saturating_add(self.compute.indirect_bytes())
                    .saturating_add(self.deferred_releases.pending_bytes(
                        |resource| match resource {
                            DeferredDx12Release::Buffer(buffer) => buffer.desc.size,
                            DeferredDx12Release::Texture(texture) => texture.desc.byte_size(),
                            _ => 0,
                        },
                    ));
            ResourceStats {
                memory_accounting: MemoryAccounting::ResourceSizes,
                upload_used_bytes: self.upload_ring.stats().used_bytes,
                upload_capacity_bytes,
                buffers: self.buffers.live_len(),
                textures: self.textures.live_len(),
                texture_views: self.texture_views.live_len(),
                samplers: self.samplers.live_len(),
                bind_group_layouts: self.bind_group_layouts.live_len(),
                bind_groups: self.bind_groups.live_len(),
                pipeline_layouts: self.pipeline_layouts.live_len(),
                shader_modules: self.shader_modules.live_len(),
                render_passes: self.render_passes.live_len(),
                render_pipelines: self.render_pipelines.live_len(),
                command_encoders: self.command_encoders.live_len(),
                submissions: self.submissions.live_len(),
                surfaces: self.surfaces.live_len(),
                swapchains: self.swapchains.live_len(),
                allocated_bytes: resource_bytes.saturating_add(upload_capacity_bytes),
                reserved_bytes: resource_bytes.saturating_add(upload_capacity_bytes),
                ..ResourceStats::default()
            }
        }

        fn rebuild_render_targets(
            device: &ID3D12Device,
            swapchain: &mut Dx12Swapchain,
        ) -> Result<()> {
            rebuild_render_targets(device, swapchain)
        }

        fn write_texture_upload_data(
            &mut self,
            data: &[u8],
            layout: Dx12TextureUploadLayout,
            allocation: UploadAllocation,
        ) -> Result<Dx12TextureUpload> {
            self.ensure_upload_page(allocation.page_index)?;
            let page = self
                .upload_pages
                .get(allocation.page_index)
                .and_then(Option::as_ref)
                .ok_or_else(|| Error::Backend("missing DX12 upload page".to_string()))?;
            let offset = usize::try_from(allocation.offset)
                .map_err(|error| Error::InvalidInput(format!("upload offset overflow: {error}")))?;
            for row in 0..layout.height {
                let source_start = layout
                    .source_offset
                    .checked_add(row.checked_mul(layout.source_row_pitch).ok_or_else(|| {
                        Error::InvalidInput("source texture row offset overflow".to_string())
                    })?)
                    .ok_or_else(|| {
                        Error::InvalidInput("source texture row offset overflow".to_string())
                    })?;
                let source_end = source_start.checked_add(layout.row_bytes).ok_or_else(|| {
                    Error::InvalidInput("source texture row range overflow".to_string())
                })?;
                let destination_start = offset
                    .checked_add(row.checked_mul(layout.row_pitch_usize).ok_or_else(|| {
                        Error::InvalidInput("destination texture row offset overflow".to_string())
                    })?)
                    .ok_or_else(|| {
                        Error::InvalidInput("destination texture row range overflow".to_string())
                    })?;
                let source = data.get(source_start..source_end).ok_or_else(|| {
                    Error::InvalidInput("texture upload data is smaller than layout".to_string())
                })?;
                // SAFETY: The page remains mapped for its lifetime and the destination range is
                // inside the suballocation returned by the upload ring.
                unsafe {
                    ptr::copy_nonoverlapping(
                        source.as_ptr(),
                        page.mapped.as_ptr().add(destination_start),
                        source.len(),
                    );
                }
            }
            Ok(Dx12TextureUpload {
                allocation,
                row_pitch: layout.row_pitch,
            })
        }

        fn ensure_upload_page(&mut self, page_index: usize) -> Result<()> {
            let size = self.upload_ring.page_size(page_index).ok_or_else(|| {
                Error::Backend(format!("upload ring page {page_index} has no size"))
            })?;
            while self.upload_pages.len() <= page_index {
                self.upload_pages.push(None);
            }
            if let Some(page) = self.upload_pages[page_index].as_ref() {
                if page.size >= size {
                    return Ok(());
                }
            }
            self.upload_pages[page_index] = None;
            let desc = BufferDescriptor {
                label: Some(format!("nova-gfx dx12 upload page {page_index}")),
                size,
                usage: gfx_core::BufferUsage::COPY_SRC,
                memory_location: MemoryLocation::CpuToGpu,
            };
            let resource = create_buffer_resource(&self.device, &desc)?;
            self.upload_pages[page_index] = Some(Dx12UploadPage::new(resource, size)?);
            Ok(())
        }

        fn upload_page_resource(&self, page_index: usize) -> Result<ID3D12Resource> {
            self.upload_pages
                .get(page_index)
                .and_then(Option::as_ref)
                .map(|page| page.resource.clone())
                .ok_or_else(|| Error::Backend(format!("missing DX12 upload page {page_index}")))
        }

        #[expect(
            clippy::too_many_lines,
            reason = "D3D12 frame recording is kept together at the FFI command-list boundary"
        )]
        fn record_triangle_frame(
            &mut self,
            encoder_id: CommandEncoderId,
            swapchain_id: SwapchainId,
            render_pass_id: RenderPassId,
            pipeline_id: RenderPipelineId,
            clear_color: ClearColor,
        ) -> Result<()> {
            self.bind_swapchain_generation(encoder_id, swapchain_id)?;
            let (allocator, command_list) = {
                let encoder = self.command_encoders.get(encoder_id)?;
                let allocator = encoder.allocator.clone().ok_or_else(|| {
                    Error::Backend("DX12 command encoder has no allocator".to_string())
                })?;
                let command_list = encoder.command_list.clone().ok_or_else(|| {
                    Error::Backend("DX12 command encoder has no command list".to_string())
                })?;
                (allocator, command_list)
            };
            let swapchain = self.swapchains.get(swapchain_id)?;
            let render_pass = self.render_passes.get(render_pass_id)?;
            if render_pass.color_formats.len() != 1 {
                return Err(Error::InvalidInput(
                    "DX12 swapchain frames require exactly one color attachment".to_string(),
                ));
            }
            let (pipeline_state, root_signature) = {
                let pipeline = self.render_pipelines.get(pipeline_id)?;
                if !color_targets_match(render_pass, &pipeline.color_targets) {
                    return Err(Error::InvalidInput(
                        "render pass and pipeline color targets differ".to_string(),
                    ));
                }
                let pipeline_state = pipeline.pipeline_state.clone().ok_or_else(|| {
                    Error::Backend("DX12 pipeline has no native pipeline state".to_string())
                })?;
                let root_signature = pipeline.root_signature.clone().ok_or_else(|| {
                    Error::Backend("DX12 pipeline has no native root signature".to_string())
                })?;
                (pipeline_state, root_signature)
            };
            let frame_index = usize::try_from(swapchain.frame_index).map_err(|error| {
                Error::InvalidInput(format!("swapchain frame index overflow: {error}"))
            })?;
            let render_target = swapchain.render_targets.get(frame_index).ok_or_else(|| {
                Error::Backend("DX12 swapchain frame index is out of bounds".to_string())
            })?;
            let rtv_heap = swapchain
                .rtv_heap
                .as_ref()
                .ok_or_else(|| Error::Backend("DX12 swapchain has no RTV heap".to_string()))?;
            // SAFETY: RTV heap exists while render targets are live.
            let heap_start = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
            let rtv_handle = descriptor_handle_at(
                heap_start,
                swapchain.rtv_descriptor_size,
                swapchain.frame_index,
            )?;
            // SAFETY: Command allocator belongs to this device and is not in use after wait_for_gpu.
            unsafe { allocator.Reset() }.map_err(|error| Error::Backend(error.to_string()))?;
            // SAFETY: Command list belongs to this device and is reset with a valid allocator/PSO.
            unsafe { command_list.Reset(&allocator, &pipeline_state) }
                .map_err(|error| Error::Backend(error.to_string()))?;
            record_transition_barrier(
                &command_list,
                render_target,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            );
            #[expect(
                clippy::cast_precision_loss,
                reason = "D3D12 viewport dimensions are f32 by API contract"
            )]
            let viewport = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: swapchain.source_extent.width() as f32,
                Height: swapchain.source_extent.height() as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: i32::try_from(swapchain.source_extent.width()).map_err(|error| {
                    Error::InvalidInput(format!("swapchain width overflow: {error}"))
                })?,
                bottom: i32::try_from(swapchain.source_extent.height()).map_err(|error| {
                    Error::InvalidInput(format!("swapchain height overflow: {error}"))
                })?,
            };
            let clear = [
                clear_color.red,
                clear_color.green,
                clear_color.blue,
                clear_color.alpha,
            ];
            let rtv_handle_pointer = &raw const rtv_handle;
            // SAFETY: All command arguments reference resources owned by this device.
            unsafe {
                command_list.SetGraphicsRootSignature(&root_signature);
                command_list.RSSetViewports(&[viewport]);
                command_list.RSSetScissorRects(&[scissor]);
                command_list.OMSetRenderTargets(1, Some(rtv_handle_pointer), false, None);
                command_list.ClearRenderTargetView(rtv_handle, &clear, None);
                command_list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                command_list.DrawInstanced(3, 1, 0, 0);
            }
            record_transition_barrier(
                &command_list,
                render_target,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_PRESENT,
            );
            // SAFETY: Command list is open and can be closed after recording.
            unsafe { command_list.Close() }.map_err(|error| Error::Backend(error.to_string()))?;
            Ok(())
        }

        #[expect(
            clippy::too_many_lines,
            reason = "D3D12 frame recording stays together at the command-list FFI boundary"
        )]
        fn record_swapchain_pass(
            &mut self,
            encoder_id: CommandEncoderId,
            swapchain_id: SwapchainId,
            render_pass_id: RenderPassId,
            steps: &[RenderCommand],
            clear_color: ClearColor,
            depth_attachment: Option<DepthAttachment>,
            frame_damage: Option<ScissorRect>,
        ) -> Result<()> {
            self.bind_swapchain_generation(encoder_id, swapchain_id)?;
            let (allocator, command_list) = {
                let encoder = self.command_encoders.get(encoder_id)?;
                let allocator = encoder.allocator.clone().ok_or_else(|| {
                    Error::Backend("DX12 command encoder has no allocator".to_string())
                })?;
                let command_list = encoder.command_list.clone().ok_or_else(|| {
                    Error::Backend("DX12 command encoder has no command list".to_string())
                })?;
                (allocator, command_list)
            };
            let swapchain = self.swapchains.get(swapchain_id)?;
            let source_extent = swapchain.source_extent;
            let render_pass = self.render_passes.get(render_pass_id)?.clone();
            if render_pass.color_formats.len() != 1 {
                return Err(Error::InvalidInput(
                    "DX12 swapchain frames require exactly one color attachment".to_string(),
                ));
            }
            let depth_handle =
                self.depth_stencil_view_from_attachment(&render_pass, depth_attachment)?;
            let first_step = steps.first().ok_or_else(|| {
                Error::InvalidInput("DX12 render command list must not be empty".to_string())
            })?;
            let (pipeline_state, root_signature, primitive_topology) = {
                let pipeline = self.render_pipelines.get(first_step.pipeline())?;
                if !color_targets_match(&render_pass, &pipeline.color_targets) {
                    return Err(Error::InvalidInput(
                        "render pass and pipeline color targets differ".to_string(),
                    ));
                }
                let pipeline_state = pipeline.pipeline_state.clone().ok_or_else(|| {
                    Error::Backend("DX12 pipeline has no native pipeline state".to_string())
                })?;
                let root_signature = pipeline.root_signature.clone().ok_or_else(|| {
                    Error::Backend("DX12 pipeline has no native root signature".to_string())
                })?;
                (pipeline_state, root_signature, pipeline.primitive_topology)
            };
            let frame_index = usize::try_from(swapchain.frame_index).map_err(|error| {
                Error::InvalidInput(format!("swapchain frame index overflow: {error}"))
            })?;
            let render_target = swapchain
                .render_targets
                .get(frame_index)
                .cloned()
                .ok_or_else(|| {
                    Error::Backend("DX12 swapchain frame index is out of bounds".to_string())
                })?;
            let rtv_heap = swapchain
                .rtv_heap
                .as_ref()
                .ok_or_else(|| Error::Backend("DX12 swapchain has no RTV heap".to_string()))?;
            // SAFETY: RTV heap exists while render targets are live.
            let heap_start = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
            let rtv_handle = descriptor_handle_at(
                heap_start,
                swapchain.rtv_descriptor_size,
                swapchain.frame_index,
            )?;
            // SAFETY: Command allocator belongs to this device and is not in use after wait_for_gpu.
            unsafe { allocator.Reset() }.map_err(|error| Error::Backend(error.to_string()))?;
            // SAFETY: Command list belongs to this device and is reset with a valid allocator/PSO.
            unsafe { command_list.Reset(&allocator, &pipeline_state) }
                .map_err(|error| Error::Backend(error.to_string()))?;
            let timestamp_queries = self
                .command_encoders
                .get(encoder_id)?
                .timestamps
                .as_ref()
                .map(|queries| (queries.heap.clone(), queries.readback.clone()));
            if let Some((heap, _)) = &timestamp_queries {
                // SAFETY: The frame command list is recording and query slot zero is valid.
                unsafe { command_list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0) };
            }
            record_transition_barrier(
                &command_list,
                &render_target,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            );
            #[expect(
                clippy::cast_precision_loss,
                reason = "D3D12 viewport dimensions are f32 by API contract"
            )]
            let viewport = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: source_extent.width() as f32,
                Height: source_extent.height() as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: i32::try_from(source_extent.width()).map_err(|error| {
                    Error::InvalidInput(format!("swapchain width overflow: {error}"))
                })?,
                bottom: i32::try_from(source_extent.height()).map_err(|error| {
                    Error::InvalidInput(format!("swapchain height overflow: {error}"))
                })?,
            };
            let clear_rects = frame_damage
                .or_else(|| {
                    steps
                        .iter()
                        .filter_map(RenderCommand::scissor)
                        .find(|scissor| !scissor.is_empty())
                })
                .and_then(|scissor| dx12_rect_from_scissor(scissor, swapchain.config.size).ok())
                .map(|rect| [rect]);
            let clear = [
                clear_color.red,
                clear_color.green,
                clear_color.blue,
                clear_color.alpha,
            ];
            let rtv_handle_pointer = &raw const rtv_handle;
            let dsv_handle_pointer = depth_handle
                .as_ref()
                .map(|(handle, _)| handle as *const D3D12_CPU_DESCRIPTOR_HANDLE);
            let heaps = [
                Some(self.resource_heap.heap.clone()),
                Some(self.sampler_heap.heap.clone()),
            ];
            // SAFETY: All command arguments reference resources owned by this device.
            unsafe {
                command_list.SetGraphicsRootSignature(&root_signature);
                command_list.SetDescriptorHeaps(&heaps);
                command_list.RSSetViewports(&[viewport]);
                command_list.RSSetScissorRects(&[scissor]);
                command_list.OMSetRenderTargets(
                    1,
                    Some(rtv_handle_pointer),
                    false,
                    dsv_handle_pointer,
                );
                command_list.ClearRenderTargetView(
                    rtv_handle,
                    &clear,
                    clear_rects.as_ref().map(|rects| rects.as_slice()),
                );
                if let Some((dsv_handle, depth_load_op)) = depth_handle {
                    if let LoadOp::Clear(depth) = depth_load_op {
                        command_list.ClearDepthStencilView(
                            dsv_handle,
                            D3D12_CLEAR_FLAG_DEPTH,
                            depth,
                            0,
                            clear_rects.as_ref().map(|rects| rects.as_slice()),
                        );
                    }
                }
                command_list.IASetPrimitiveTopology(primitive_topology_to_dx12(primitive_topology));
            }
            let record_started = recording::start();
            let staged = self.stage_indirect(encoder_id, &command_list, steps, &[], None)?;
            let staging_ms =
                record_started.map_or(0., |start| start.elapsed().as_secs_f64() * 1000.);
            let mut binding_state = bindings::State::default();
            let mut indirect_count = 0;
            let mut step_iter = steps.iter().peekable();
            while let Some(step) = step_iter.next() {
                let indirect_index = indirect_count;
                if matches!(step, RenderCommand::DrawIndirect(_) | RenderCommand::DrawIndexedIndirect(_)) {
                    indirect_count += 1;
                }

                let step_scissor = match (step.scissor(), frame_damage) {
                    (Some(step_scissor), Some(frame_damage)) => {
                        intersect_scissor_rects(step_scissor, frame_damage)
                    }
                    (Some(step_scissor), None) => step_scissor,
                    (None, Some(frame_damage)) => frame_damage,
                    (None, None) => ScissorRect {
                        x: 0,
                        y: 0,
                        width: source_extent.width(),
                        height: source_extent.height(),
                    },
                };
                if step_scissor.is_empty() {
                    continue;
                }
                let step_scissor = dx12_rect_from_scissor(step_scissor, source_extent)?;
                let (
                    pipeline_state,
                    root_signature,
                    primitive_topology,
                    bind_group_layouts,
                    draw_step_constants_root_index,
                ) = {
                    let pipeline = self.render_pipelines.get(step.pipeline())?;
                    let pipeline_state = pipeline.pipeline_state.as_ref().ok_or_else(|| {
                        Error::Backend("DX12 pipeline has no native pipeline state".to_string())
                    })?;
                    let root_signature = pipeline.root_signature.as_ref().ok_or_else(|| {
                        Error::Backend("DX12 pipeline has no native root signature".to_string())
                    })?;
                    if !color_targets_match(&render_pass, &pipeline.color_targets) {
                        return Err(Error::InvalidInput(
                            "render pass and pipeline color targets differ".to_string(),
                        ));
                    }
                    (
                        pipeline_state,
                        root_signature,
                        pipeline.primitive_topology,
                        pipeline.bind_group_layouts.as_ref(),
                        pipeline.draw_step_constants_root_index,
                    )
                };
                // SAFETY: Command list is open and the pipeline/root signature are live objects.
                unsafe {
                    if binding_state.pipeline != Some(step.pipeline()) {
                        command_list.SetPipelineState(pipeline_state);
                        command_list
                            .IASetPrimitiveTopology(primitive_topology_to_dx12(primitive_topology));
                        binding_state.pipeline = Some(step.pipeline());
                    }
                    if binding_state.set_root(root_signature.as_raw() as usize) {
                        command_list.SetGraphicsRootSignature(root_signature);
                    }
                    let scissor_key = (
                        step_scissor.left,
                        step_scissor.top,
                        step_scissor.right,
                        step_scissor.bottom,
                    );
                    if binding_state.scissor != Some(scissor_key) {
                        command_list.RSSetScissorRects(&[step_scissor]);
                        binding_state.scissor = Some(scissor_key);
                    }
                }
                bind_resource_sets(
                    &command_list,
                    self,
                    bind_group_layouts,
                    step.bind_groups(),
                    &mut binding_state,
                )?;
                if matches!(step, RenderCommand::DrawIndirect(_)) {
                    // All indirect records were staged into adjacent native 32-byte
                    // arguments. Only consecutive draws with identical pipeline,
                    // bind groups and scissor can share one ExecuteIndirect call.
                    let mut run_count = 1usize;
                    while let Some(&next) = step_iter.peek() {
                        if !matches!(next, RenderCommand::DrawIndirect(_))
                            || next.pipeline() != step.pipeline()
                            || next.bind_groups() != step.bind_groups()
                            || next.scissor() != step.scissor()
                        {
                            break;
                        }
                        step_iter.next();
                        indirect_count += 1;
                        run_count += 1;
                    }
                    self.execute_indirect(
                        &command_list,
                        encoder_id,
                        staged.ok_or_else(|| {
                            Error::Backend("indirect arguments were not staged".into())
                        })?,
                        indirect_index,
                        run_count,
                    )?;
                } else if let RenderCommand::DrawIndexedIndirect(draw) = step {
                    let mut run_count = 1usize;
                    while let Some(&next) = step_iter.peek() {
                        let RenderCommand::DrawIndexedIndirect(next) = next else { break; };
                        if next.index_buffer != draw.index_buffer || next.pipeline != draw.pipeline
                            || next.bind_groups != draw.bind_groups || next.scissor != draw.scissor
                        { break; }
                        step_iter.next();
                        indirect_count += 1;
                        run_count += 1;
                    }
                    let index_view = self.index_buffer_view(draw.index_buffer, 0, 1)?;
                    // SAFETY: the staging pass validated and transitioned the
                    // index buffer and packed arguments; the pipeline is bound.
                    unsafe { command_list.IASetIndexBuffer(Some(&index_view)); }
                    self.execute_indirect(
                        &command_list,
                        encoder_id,
                        staged.ok_or_else(|| Error::Backend("indexed indirect arguments were not staged".into()))?,
                        indirect_index,
                        run_count,
                    )?;
                } else {
                    self.record_render_step_draw(
                        &command_list,
                        draw_step_constants_root_index,
                        step,
                    )?;
                }
            }
            recording::finish(record_started, staging_ms, steps.len());
            record_transition_barrier(
                &command_list,
                &render_target,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_PRESENT,
            );
            if let Some((heap, readback)) = &timestamp_queries {
                // SAFETY: Both timestamp slots and the 16-byte readback range are valid.
                unsafe {
                    command_list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    command_list.ResolveQueryData(
                        heap,
                        D3D12_QUERY_TYPE_TIMESTAMP,
                        0,
                        2,
                        readback,
                        0,
                    );
                }
            }
            // SAFETY: Command list is open and can be closed after recording.
            unsafe { command_list.Close() }.map_err(|error| Error::Backend(error.to_string()))?;
            if timestamp_queries.is_some() {
                self.command_encoders.get_mut(encoder_id)?.frame_probe = true;
            }
            Ok(())
        }

        #[expect(
            clippy::too_many_lines,
            reason = "D3D12 offscreen frame recording stays together at the command-list FFI boundary"
        )]
        fn record_texture_pass(
            &mut self,
            encoder_id: CommandEncoderId,
            texture_view_ids: &[TextureViewId],
            resolve_view: Option<TextureViewId>,
            render_pass_id: RenderPassId,
            steps: &[RenderCommand],
            color_load_op: LoadOp<ClearColor>,
            depth_attachment: Option<DepthAttachment>,
            clear_region: Option<ScissorRect>,
            viewport: Option<gfx_core::Viewport>,
            gpu_draw_tag: Option<gfx_core::GpuTimestampTag>,
            counts: &[gfx_core::IndirectCountBinding],
            run_plan: Option<&gfx_core::DrawRunPlan>,
        ) -> Result<()> {
            self.command_encoders.get_mut(encoder_id)?.swapchain = None;
            // Empty render-step lists are valid for attachment clears. Do not
            // reject the pass before recording its ClearRenderTargetView.
            let command_list = self
                .command_encoders
                .get(encoder_id)?
                .command_list
                .clone()
                .ok_or_else(|| {
                    Error::Backend("DX12 command encoder has no command list".to_string())
                })?;
            let render_pass = self.render_passes.get(render_pass_id)?.clone();
            if texture_view_ids.len() != render_pass.color_formats.len() {
                return Err(Error::InvalidInput(
                    "DX12 offscreen attachment and render pass counts differ".to_string(),
                ));
            }
            let depth_handle =
                self.depth_stencil_view_from_attachment(&render_pass, depth_attachment)?;
            let mut attachments = Vec::with_capacity(texture_view_ids.len());
            let mut rtv_handles = Vec::with_capacity(texture_view_ids.len());
            let mut target_size = None;
            for (index, texture_view_id) in texture_view_ids.iter().enumerate() {
                let texture_view = *self.texture_views.get(*texture_view_id)?;
                if texture_view.format != render_pass.color_formats[index] {
                    return Err(Error::InvalidInput(
                        "texture view and render pass color formats differ".to_string(),
                    ));
                }
                let texture = self.textures.get(texture_view.texture)?;
                if !texture.desc.usage.contains(TextureUsage::COLOR_ATTACHMENT) {
                    return Err(Error::InvalidInput(
                        "DX12 offscreen target texture must include COLOR_ATTACHMENT usage"
                            .to_string(),
                    ));
                }
                if let Some(size) = target_size
                    && size != texture.desc.size
                {
                    return Err(Error::InvalidInput(
                        "DX12 offscreen color attachments must share one extent".to_string(),
                    ));
                }
                target_size = Some(texture.desc.size);
                if attachments
                    .iter()
                    .any(|(texture_id, _, _, _)| *texture_id == texture_view.texture)
                {
                    return Err(Error::InvalidInput(
                        "DX12 offscreen color attachments must not repeat a texture".to_string(),
                    ));
                }
                let resource = texture.resource.clone().ok_or_else(|| {
                    Error::Backend("DX12 texture has no native resource".to_string())
                })?;
                let rtv_handle = texture_view
                    .rtv_slot
                    .map(|slot| slot.cpu_handle)
                    .ok_or_else(|| {
                        Error::Backend("DX12 color texture view has no RTV handle".to_string())
                    })?;
                attachments.push((
                    texture_view.texture,
                    resource,
                    texture.state,
                    texture.desc.size,
                ));
                rtv_handles.push(rtv_handle);
            }
            // Shared invariant: every attachment shares the pass sample count and a
            // resolve destination is single-sampled. One check, one message, all backends.
            let color_samples = attachments
                .iter()
                .map(|(texture_id, _, _, _)| Ok(self.textures.get(*texture_id)?.desc.sample_count))
                .collect::<Result<gfx_core::ColorAttachmentSamples>>()?;
            let depth_samples = match depth_attachment {
                Some(attachment) => {
                    let view = self.texture_views.get(attachment.target)?;
                    Some(self.textures.get(view.texture)?.desc.sample_count)
                }
                None => None,
            };
            let resolve_samples = match resolve_view {
                Some(view) => {
                    let view = self.texture_views.get(view)?;
                    Some(self.textures.get(view.texture)?.desc.sample_count)
                }
                None => None,
            };
            gfx_core::validate_pass_attachments(
                render_pass.sample_count,
                color_samples.iter().copied(),
                depth_samples,
                resolve_samples,
            )?;
            let target_size = target_size.ok_or_else(|| {
                Error::InvalidInput("DX12 offscreen pass must have a color attachment".to_string())
            })?;
            let viewport_size = viewport
                .map(|viewport| viewport.for_target(target_size))
                .transpose()?
                .unwrap_or(target_size);
            let viewport_origin = viewport
                .map(|viewport| viewport.mapped_origin(target_size))
                .transpose()?
                .unwrap_or(gfx_core::SignedOrigin2d::ZERO);
            let scissor_extent = viewport
                .map(|viewport| viewport.mapped_scissor_extent(target_size))
                .transpose()?
                .unwrap_or(target_size);
            let clear_region = match (viewport, clear_region) {
                (Some(viewport), Some(region)) => Some(viewport.map_scissor(region, target_size)?),
                (_, clear_region) => clear_region,
            };

            for (_, resource, state, _) in &attachments {
                if *state != D3D12_RESOURCE_STATE_RENDER_TARGET {
                    record_transition_barrier(
                        &command_list,
                        resource,
                        *state,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                    );
                }
            }
            #[expect(
                clippy::cast_precision_loss,
                reason = "D3D12 viewport coordinates and dimensions are f32 by API contract"
            )]
            let native_viewport = D3D12_VIEWPORT {
                TopLeftX: viewport_origin.x as f32,
                TopLeftY: viewport_origin.y as f32,
                Width: viewport_size.width() as f32,
                Height: viewport_size.height() as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: i32::try_from(scissor_extent.width()).map_err(|error| {
                    Error::InvalidInput(format!("texture width overflow: {error}"))
                })?,
                bottom: i32::try_from(scissor_extent.height()).map_err(|error| {
                    Error::InvalidInput(format!("texture height overflow: {error}"))
                })?,
            };
            // Restrict color/depth clears to the filter dependency region.
            let clear_rect = clear_region
                .filter(|region| !region.is_empty())
                .and_then(|region| dx12_rect_from_scissor(region, scissor_extent).ok())
                .map(|rect| [rect]);
            let rtv_count = u32::try_from(rtv_handles.len())
                .map_err(|error| Error::InvalidInput(error.to_string()))?;
            let dsv_handle_pointer = depth_handle
                .as_ref()
                .map(|(handle, _)| handle as *const D3D12_CPU_DESCRIPTOR_HANDLE);
            let heaps = [
                Some(self.resource_heap.heap.clone()),
                Some(self.sampler_heap.heap.clone()),
            ];
            // SAFETY: All command arguments reference resources owned by this device.
            unsafe {
                command_list.SetDescriptorHeaps(&heaps);
                command_list.RSSetViewports(&[native_viewport]);
                command_list.RSSetScissorRects(&[scissor]);
                command_list.OMSetRenderTargets(
                    rtv_count,
                    Some(rtv_handles.as_ptr()),
                    false,
                    dsv_handle_pointer,
                );
                if let LoadOp::Clear(clear_color) = color_load_op {
                    if clear_region.is_none() || clear_rect.is_some() {
                        let clear = [
                            clear_color.red,
                            clear_color.green,
                            clear_color.blue,
                            clear_color.alpha,
                        ];
                        for rtv_handle in &rtv_handles {
                            command_list.ClearRenderTargetView(
                                *rtv_handle,
                                &clear,
                                clear_rect.as_ref().map(|rects| rects.as_slice()),
                            );
                        }
                    }
                }
                if let Some((dsv_handle, depth_load_op)) = depth_handle {
                    if let LoadOp::Clear(depth) = depth_load_op {
                        if clear_region.is_none() || clear_rect.is_some() {
                            command_list.ClearDepthStencilView(
                                dsv_handle,
                                D3D12_CLEAR_FLAG_DEPTH,
                                depth,
                                0,
                                clear_rect.as_ref().map(|rects| rects.as_slice()),
                            );
                        }
                    }
                }
            }
            let record_started = recording::start();
            // The immutable native plan proves one contiguous argument range
            // and one optional index binding. Validate live handles once.
            let native = run_plan.filter(|plan| plan.native_backend() == Some(BackendKind::Dx12))
                .filter(|_| !steps.is_empty());
            let mut native_arguments = None;
            let staged = if let Some(plan) = native {
                let (id, offset, indices) = match &steps[0] {
                    RenderCommand::DrawIndirect(draw) => (draw.arguments, draw.offset, None),
                    RenderCommand::DrawIndexedIndirect(draw) => (draw.arguments, draw.offset, Some(draw.index_buffer)),
                    _ => unreachable!("validated native indirect plan"),
                };
                let buffer = self.buffers.get(id)?;
                if !buffer.desc.usage.contains(BufferUsage::INDIRECT)
                    || plan.logical_draw_count() as u64 > buffer.desc.size.saturating_sub(offset) / 32
                {
                    return Err(Error::InvalidInput("invalid native DX12 indirect range or usage".into()));
                }
                native_arguments = Some(buffer.resource.as_ref()
                    .ok_or_else(|| Error::Backend("missing native indirect buffer".into()))?.clone());
                for input in std::iter::once(id).chain(indices.map(|index| index.buffer)) {
                    let buffer = self.buffers.get(input)?;
                    let state = buffer.state;
                    if state != D3D12_RESOURCE_STATE_GENERIC_READ {
                        let resource = buffer.resource.as_ref().ok_or_else(|| Error::Backend("missing indirect input".into()))?;
                        self.command_encoders.get_mut(encoder_id)?.buffer_states.entry(input).or_insert(state);
                        record_transition_barrier(&command_list, resource, state, D3D12_RESOURCE_STATE_GENERIC_READ);
                        self.buffers.get_mut(input)?.state = D3D12_RESOURCE_STATE_GENERIC_READ;
                    }
                }
                if let Some(index) = indices {
                    let view = self.index_buffer_view(index, 0, 1)?;
                    // SAFETY: the plan has the same validated index binding throughout.
                    unsafe { command_list.IASetIndexBuffer(Some(&view)); }
                }
                None
            } else {
                self.stage_indirect(encoder_id, &command_list, steps, counts, run_plan)?
            };
            // Transition native packed arguments and GPU count words before the
            // draw loop. The encoder records original states for failure rollback.
            for count in counts {
                let (arguments, index_buffer) = match &steps[count.command_index] {
                    RenderCommand::DrawIndirect(draw) => (draw.arguments, None),
                    RenderCommand::DrawIndexedIndirect(draw) => (draw.arguments, Some(draw.index_buffer.buffer)),
                    _ => unreachable!("validated counted command"),
                };
                for id in [arguments, count.count_buffer].into_iter().chain(index_buffer) {
                    let buffer = self.buffers.get(id)?;
                    let state = buffer.state;
                    if state != D3D12_RESOURCE_STATE_GENERIC_READ {
                        let resource = buffer.resource.as_ref().ok_or_else(|| Error::Backend("missing counted argument resource".into()))?.clone();
                        self.command_encoders.get_mut(encoder_id)?.buffer_states.entry(id).or_insert(state);
                        record_transition_barrier(&command_list, &resource, state, D3D12_RESOURCE_STATE_GENERIC_READ);
                        self.buffers.get_mut(id)?.state = D3D12_RESOURCE_STATE_GENERIC_READ;
                    }
                }
            }
            // GPU argument packing and color/depth clears are outside the query window.
            let gpu_draw_query =
                if let (Some(tag), Some(_)) = (gpu_draw_tag, self.timestamp_frequency) {
                    let query = match self.gpu_draw_query_pool.pop() {
                        Some(query) => query,
                        None => create_dx12_timestamp_queries(
                            &self.device,
                            "nova-gfx indirect-only hardware timing",
                        )?,
                    };
                    // SAFETY: This command list is open and owns both query slots.
                    unsafe { command_list.EndQuery(&query.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0) };
                    Some((tag, query))
                } else {
                    None
                };
            let staging_ms =
                record_started.map_or(0., |start| start.elapsed().as_secs_f64() * 1000.);
            let mut binding_state = bindings::State::default();
            let mut indirect_count = 0;
            // Count bindings are validated as strictly ordered. Walk them
            // alongside the commands rather than binary-searching per draw.
            let mut remaining_counts = counts;
            // Staged signatures write root constants and draw arguments only.
            // The IA binding survives consecutive ExecuteIndirect calls.
            let mut staged_index = None;
            let mut step_iter = steps.iter().enumerate().peekable();
            let mut planned_runs = run_plan.into_iter().flat_map(|plan| plan.runs().iter().copied());
            while let Some((command_index, step)) = step_iter.next() {
                let planned = planned_runs.next().map(|count| count as usize);
                let count = if remaining_counts.first().is_some_and(|count| count.command_index == command_index) {
                    let count = remaining_counts[0];
                    remaining_counts = &remaining_counts[1..];
                    Some(count)
                } else {
                    None
                };
                let indirect_index = indirect_count;
                if count.is_none() && matches!(step, RenderCommand::DrawIndirect(_) | RenderCommand::DrawIndexedIndirect(_)) {
                    let run_count = planned.unwrap_or(1);
                    indirect_count += run_count;
                    // Advance before scissor rejection: the packed argument
                    // cursor includes even invisible records.
                    if run_count > 1 && !run_plan.is_some_and(|plan| plan.is_compressed()) {
                        let _ = step_iter.nth(run_count - 2);
                    }
                }

                let step_scissor = if let Some(region) = step.scissor() {
                    let region = match viewport {
                        Some(viewport) => viewport.map_scissor(region, target_size)?,
                        None => region,
                    };
                    if region.is_empty() {
                        continue;
                    }
                    dx12_rect_from_scissor(region, scissor_extent)?
                } else {
                    scissor
                };
                if step_scissor.left >= step_scissor.right
                    || step_scissor.top >= step_scissor.bottom
                {
                    continue;
                }
                let (
                    pipeline_state,
                    root_signature,
                    primitive_topology,
                    bind_group_layouts,
                    draw_step_constants_root_index,
                ) = {
                    let pipeline = self.render_pipelines.get(step.pipeline())?;
                    let pipeline_state = pipeline.pipeline_state.as_ref().ok_or_else(|| {
                        Error::Backend("DX12 pipeline has no native pipeline state".to_string())
                    })?;
                    let root_signature = pipeline.root_signature.as_ref().ok_or_else(|| {
                        Error::Backend("DX12 pipeline has no native root signature".to_string())
                    })?;
                    if !color_targets_match(&render_pass, &pipeline.color_targets) {
                        return Err(Error::InvalidInput(
                            "render pass and pipeline color targets differ".to_string(),
                        ));
                    }
                    (
                        pipeline_state,
                        root_signature,
                        pipeline.primitive_topology,
                        pipeline.bind_group_layouts.as_ref(),
                        pipeline.draw_step_constants_root_index,
                    )
                };
                // SAFETY: Command list is open and the pipeline/root signature are live objects.
                unsafe {
                    if binding_state.pipeline != Some(step.pipeline()) {
                        command_list.SetPipelineState(pipeline_state);
                        command_list
                            .IASetPrimitiveTopology(primitive_topology_to_dx12(primitive_topology));
                        binding_state.pipeline = Some(step.pipeline());
                    }
                    if binding_state.set_root(root_signature.as_raw() as usize) {
                        command_list.SetGraphicsRootSignature(root_signature);
                    }
                    let scissor_key = (
                        step_scissor.left,
                        step_scissor.top,
                        step_scissor.right,
                        step_scissor.bottom,
                    );
                    if binding_state.scissor != Some(scissor_key) {
                        command_list.RSSetScissorRects(&[step_scissor]);
                        binding_state.scissor = Some(scissor_key);
                    }
                }
                bind_resource_sets(
                    &command_list,
                    self,
                    bind_group_layouts,
                    step.bind_groups(),
                    &mut binding_state,
                )?;
                if let (Some(arguments), Some(plan)) = (&native_arguments, native) {
                    let pipeline = self.render_pipelines.get(step.pipeline())?;
                    let (signature, offset) = match step {
                        RenderCommand::DrawIndirect(draw) => (pipeline.indirect_signature.as_ref(), draw.offset),
                        RenderCommand::DrawIndexedIndirect(draw) => (pipeline.indirect_signature_indexed.as_ref(), draw.offset),
                        _ => unreachable!("validated native indirect plan"),
                    };
                    let signature = signature.ok_or_else(|| Error::Backend("missing native indirect signature".into()))?;
                    let mut length = plan.runs()[command_index];
                    // GPU workgroup boundaries are not graphics state changes.
                    // Validation proved contiguous, homogeneous records.
                    while let Some(&(next_index, next)) = step_iter.peek() {
                        if next.pipeline() != step.pipeline() || next.bind_groups() != step.bind_groups()
                            || next.scissor() != step.scissor() {
                            break;
                        }
                        let Some(total) = length.checked_add(plan.runs()[next_index]) else { break; };
                        length = total;
                        planned_runs.next();
                        step_iter.next();
                    }
                    // SAFETY: signature matches the producer layout and all
                    // records are within the validated, transitioned span.
                    unsafe { command_list.ExecuteIndirect(signature, length, arguments, offset, None, 0); }
                } else if let Some(count) = count {
                    staged_index = None;
                    let pipeline = self.render_pipelines.get(step.pipeline())?;
                    let (signature, arguments, offset, index_view) = match step {
                        RenderCommand::DrawIndirect(draw) => (
                            pipeline.indirect_signature.as_ref(), draw.arguments, draw.offset, None,
                        ),
                        RenderCommand::DrawIndexedIndirect(draw) => (
                            pipeline.indirect_signature_indexed.as_ref(), draw.arguments,
                            draw.offset, Some(self.index_buffer_view(draw.index_buffer, 0, 1)?),
                        ),
                        _ => unreachable!("validated counted command"),
                    };
                    let signature = signature
                        .ok_or_else(|| Error::Backend("missing DX12 native count signature".into()))?;
                    let arguments = self.buffers.get(arguments)?.resource.as_ref()
                        .ok_or_else(|| Error::Backend("missing DX12 counted arguments".into()))?;
                    let counter = self.buffers.get(count.count_buffer)?.resource.as_ref()
                        .ok_or_else(|| Error::Backend("missing DX12 count buffer".into()))?;
                    // SAFETY: Full native 32-byte range and count word were
                    // validated before recording; arguments and index resources
                    // are in GENERIC_READ. The producer owns the GPU index range.
                    unsafe {
                        if let Some(view) = index_view.as_ref() {
                            command_list.IASetIndexBuffer(Some(view));
                        }
                        command_list.ExecuteIndirect(signature, count.max_draw_count,
                            arguments, offset, Some(counter), count.count_offset);
                    }
                } else if matches!(step, RenderCommand::DrawIndirect(_)) {
                    // All indirect records were staged into adjacent native 32-byte
                    // arguments. Only consecutive draws with identical pipeline,
                    // bind groups and scissor can share one ExecuteIndirect call.
                    let mut run_count = planned.unwrap_or(1);
                    while planned.is_none() && let Some(&(next_index, next)) = step_iter.peek() {
                        if remaining_counts.first().is_some_and(|count| count.command_index == next_index)
                            || !matches!(next, RenderCommand::DrawIndirect(_))
                            || next.pipeline() != step.pipeline()
                            || next.bind_groups() != step.bind_groups()
                            || next.scissor() != step.scissor()
                        {
                            break;
                        }
                        step_iter.next();
                        indirect_count += 1;
                        run_count += 1;
                    }
                    self.execute_indirect(
                        &command_list,
                        encoder_id,
                        staged.ok_or_else(|| {
                            Error::Backend("indirect arguments were not staged".into())
                        })?,
                        indirect_index,
                        run_count,
                    )?;
                } else if let RenderCommand::DrawIndexedIndirect(draw) = step {
                    let mut run_count = planned.unwrap_or(1);
                    while planned.is_none() && let Some(&(next_index, next)) = step_iter.peek() {
                        if remaining_counts.first().is_some_and(|count| count.command_index == next_index) { break; }
                        let RenderCommand::DrawIndexedIndirect(next) = next else { break; };
                        if next.index_buffer != draw.index_buffer || next.pipeline != draw.pipeline
                            || next.bind_groups != draw.bind_groups || next.scissor != draw.scissor
                        { break; }
                        step_iter.next();
                        indirect_count += 1;
                        run_count += 1;
                    }
                    if staged_index != Some(draw.index_buffer) {
                        let index_view = self.index_buffer_view(draw.index_buffer, 0, 1)?;
                        // SAFETY: staging validated and transitioned this index buffer.
                        unsafe { command_list.IASetIndexBuffer(Some(&index_view)); }
                        staged_index = Some(draw.index_buffer);
                    }
                    self.execute_indirect(
                        &command_list,
                        encoder_id,
                        staged.ok_or_else(|| Error::Backend("indexed indirect arguments were not staged".into()))?,
                        indirect_index,
                        run_count,
                    )?;
                } else {
                    staged_index = None;
                    self.record_render_step_draw(
                        &command_list,
                        draw_step_constants_root_index,
                        step,
                    )?;
                }
            }
            if let Some((_, query)) = &gpu_draw_query {
                // SAFETY: Last draw was recorded; timestamp resolve is ordered
                // before MSAA/attachment transitions on the same native list.
                unsafe {
                    command_list.EndQuery(&query.heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    command_list.ResolveQueryData(
                        &query.heap,
                        D3D12_QUERY_TYPE_TIMESTAMP,
                        0,
                        2,
                        &query.readback,
                        0,
                    );
                }
            }
            recording::finish(record_started, staging_ms, steps.len());
            if let (Some(resolve_view), Some((msaa_texture_id, msaa_resource, _, _))) =
                (resolve_view, attachments.first())
            {
                if *msaa_texture_id == self.texture_views.get(resolve_view)?.texture {
                    return Err(Error::InvalidInput(
                        "DX12 resolve target must differ from the MSAA source".to_string(),
                    ));
                }
                let resolve_view_record = *self.texture_views.get(resolve_view)?;
                let (resolve_texture_id, resolve_resource) = {
                    let texture = self.textures.get(resolve_view_record.texture)?;
                    let resource = texture.resource.clone().ok_or_else(|| {
                        Error::Backend("DX12 resolve target has no native resource".to_string())
                    })?;
                    (resolve_view_record.texture, resource)
                };
                // ResolveSubresource requires RESOLVE_SOURCE / RESOLVE_DEST, not the
                // COPY states. The MSAA source is still in RENDER_TARGET from the pass.
                record_transition_barrier(
                    &command_list,
                    msaa_resource,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
                );
                record_transition_barrier(
                    &command_list,
                    &resolve_resource,
                    self.textures.get(resolve_texture_id)?.state,
                    D3D12_RESOURCE_STATE_RESOLVE_DEST,
                );
                // SAFETY: MSAA source and single-sample dest are live, same format, subresource 0.
                unsafe {
                    command_list.ResolveSubresource(
                        &resolve_resource,
                        0,
                        msaa_resource,
                        0,
                        format_to_dxgi(resolve_view_record.format),
                    )
                };
                record_transition_barrier(
                    &command_list,
                    &resolve_resource,
                    D3D12_RESOURCE_STATE_RESOLVE_DEST,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                );
                // Restore the source so the shared post-pass transition below stays valid.
                record_transition_barrier(
                    &command_list,
                    msaa_resource,
                    D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                );
                self.textures.get_mut(resolve_texture_id)?.state =
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
                if self.textures.get(*msaa_texture_id)?.desc.usage.contains(TextureUsage::DISCARD_AFTER_RESOLVE)
                    && matches!(color_load_op, LoadOp::Clear(_)) && clear_region.is_none()
                {
                    // SAFETY: Resolve has consumed the source, which is again
                    // in RENDER_TARGET state. Only the explicitly disposable
                    // source is discarded; the other MRT/depth targets survive.
                    unsafe { command_list.DiscardResource(msaa_resource, None); }
                }
            }
            for (texture_id, resource, _, _) in &attachments {
                record_transition_barrier(
                    &command_list,
                    resource,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                );
                self.textures.get_mut(*texture_id)?.state =
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
            }
            if let Some((tag, queries)) = gpu_draw_query {
                self.command_encoders
                    .get_mut(encoder_id)?
                    .gpu_draw_queries
                    .push((tag, queries));
            }
            Ok(())
        }

        fn depth_stencil_view_from_attachment(
            &self,
            render_pass: &Dx12RenderPass,
            depth_attachment: Option<DepthAttachment>,
        ) -> Result<Option<(D3D12_CPU_DESCRIPTOR_HANDLE, LoadOp<f32>)>> {
            let Some(depth_attachment) = depth_attachment else {
                if render_pass.depth_format.is_some() {
                    return Err(Error::InvalidInput(
                        "DX12 render pass expects a depth attachment".to_string(),
                    ));
                }
                return Ok(None);
            };
            let Some(depth_format) = render_pass.depth_format else {
                return Err(Error::InvalidInput(
                    "DX12 depth attachment was provided for a color-only render pass".to_string(),
                ));
            };
            let texture_view = self.texture_views.get(depth_attachment.target)?;
            if texture_view.format != depth_format {
                return Err(Error::InvalidInput(
                    "DX12 depth attachment format does not match render pass".to_string(),
                ));
            }
            let texture = self.textures.get(texture_view.texture)?;
            if !texture.desc.usage.contains(TextureUsage::DEPTH_ATTACHMENT) {
                return Err(Error::InvalidInput(
                    "DX12 depth attachment texture must include DEPTH_ATTACHMENT usage".to_string(),
                ));
            }
            let dsv_handle = texture_view
                .dsv_slot
                .map(|slot| slot.cpu_handle)
                .ok_or_else(|| {
                    Error::Backend("DX12 depth texture view has no DSV handle".to_string())
                })?;
            Ok(Some((dsv_handle, depth_attachment.depth_load_op)))
        }

        fn record_render_step_draw(
            &self,
            command_list: &ID3D12GraphicsCommandList,
            draw_step_constants_root_index: u32,
            step: &RenderCommand,
        ) -> Result<()> {
            match step {
                RenderCommand::DrawIndirect(_) => Err(Error::Unavailable(
                    "indirect draws are not implemented by this backend".into(),
                )),
                RenderCommand::DrawIndexedIndirect(_) => Err(Error::Unavailable(
                    "indexed indirect draws are recorded by the pass recorder".into(),
                )),
                RenderCommand::Draw(step) => {
                    let offsets = non_indexed_draw_offsets(step.first_vertex, step.first_instance);
                    // SAFETY: Command list is open and pipeline/root signature are bound.
                    unsafe {
                        bind_draw_step_constants(
                            command_list,
                            draw_step_constants_root_index,
                            offsets.shader_first_vertex,
                            offsets.shader_first_instance,
                            0,
                        );
                        command_list.DrawInstanced(
                            step.vertex_count,
                            step.instance_count,
                            offsets.start_vertex_location,
                            offsets.start_instance_location,
                        );
                    }
                    Ok(())
                }
                RenderCommand::DrawIndexed(step) => {
                    let index_buffer_view = self.index_buffer_view(
                        step.index_buffer,
                        step.first_index,
                        step.index_count,
                    )?;
                    let offsets = indexed_draw_offsets(step.base_vertex, step.first_instance)?;
                    // SAFETY: Command list is open, the index buffer view references a live
                    // D3D12 buffer, and pipeline/root signature are bound.
                    unsafe {
                        bind_draw_step_constants(
                            command_list,
                            draw_step_constants_root_index,
                            offsets.shader_first_vertex,
                            offsets.shader_first_instance,
                            0,
                        );
                        command_list.IASetIndexBuffer(Some(&raw const index_buffer_view));
                        command_list.DrawIndexedInstanced(
                            step.index_count,
                            step.instance_count,
                            step.first_index,
                            offsets.base_vertex_location,
                            offsets.start_instance_location,
                        );
                    }
                    Ok(())
                }
            }
        }

        fn index_buffer_view(
            &self,
            binding: IndexBufferBinding,
            first_index: u32,
            index_count: u32,
        ) -> Result<D3D12_INDEX_BUFFER_VIEW> {
            let buffer = self.buffers.get(binding.buffer)?;
            validate_index_buffer_range(
                buffer.desc.usage,
                buffer.desc.size,
                binding,
                first_index,
                index_count,
            )?;
            let resource = buffer.resource.as_ref().ok_or_else(|| {
                Error::Backend("DX12 index buffer has no native resource".to_string())
            })?;
            let size_in_bytes = buffer
                .desc
                .size
                .checked_sub(binding.offset)
                .ok_or_else(|| {
                    Error::InvalidInput("index buffer offset is out of bounds".to_string())
                })
                .and_then(|size| {
                    u32::try_from(size).map_err(|error| {
                        Error::InvalidInput(format!("index buffer view size overflow: {error}"))
                    })
                })?;
            // SAFETY: Resource is a live D3D12 buffer created by this backend.
            let address = unsafe { resource.GetGPUVirtualAddress() }
                .checked_add(binding.offset)
                .ok_or_else(|| Error::InvalidInput("index buffer address overflow".to_string()))?;
            Ok(D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: address,
                SizeInBytes: size_in_bytes,
                Format: index_format_to_dxgi(binding.format),
            })
        }

        fn signal_frame(&mut self) -> Result<u64> {
            let fence_value = self.next_fence_value;
            self.next_fence_value = self.next_fence_value.saturating_add(1);
            // SAFETY: Queue and fence are valid and owned by this device.
            unsafe { self.graphics_queue.Signal(&self.fence, fence_value) }
                .map_err(|error| self.backend_error("ID3D12CommandQueue::Signal", &error))?;
            Ok(fence_value)
        }

        fn wait_for_gpu(&mut self) -> Result<()> {
            let fence_value = self.signal_frame()?;
            self.wait_for_fence_value(fence_value)
        }

        fn wait_for_pending_work(&mut self) -> Result<()> {
            let fence_value = self.signal_frame()?;
            self.wait_for_fence_value(fence_value)?;
            self.poll_cleanup();
            self.recycle_completed_uploads_all();
            let releases = self.deferred_releases.drain_all();
            for payload in releases {
                self.release_deferred_payload(payload);
            }
            self.upload_ring.complete_fence(fence_value);
            let retained_page_count = self.upload_ring.trim_idle_pages();
            self.trim_upload_pages(retained_page_count);
            Ok(())
        }

        fn recycle_completed_uploads_all(&mut self) {
            let completed = self.pending_texture_uploads.drain_all();
            for commands in completed {
                self.recycle_upload_commands(commands);
            }
        }

        fn recycle_upload_commands(&mut self, commands: Dx12SubmittedCommandList) {
            if let (Some(timestamps), Some(frequency)) = (
                commands.commands.timestamps.as_ref(),
                self.timestamp_frequency,
            ) {
                if let Some(tag) = commands.gpu_work_tag {
                    if let Ok((start, end)) = read_dx12_timestamp_ticks(&timestamps.readback) {
                        self.gpu_work_samples.push(gfx_core::GpuTimestampSample {
                            tag,
                            duration_ticks: end.saturating_sub(start),
                            frequency_hz: frequency,
                        });
                    }
                } else if let Ok(elapsed) = read_dx12_timestamps(&timestamps.readback, frequency) {
                    self.last_texture_transfer_time = Some(elapsed);
                }
            }
            if self.upload_command_pool.len() < self.upload_command_pool_capacity {
                self.upload_command_pool.push(commands.commands);
            }
        }

        fn completed_fence_value(&self, operation: &str) -> Result<u64> {
            // SAFETY: Fence is valid.
            let completed = unsafe { self.fence.GetCompletedValue() };
            if completed == u64::MAX {
                return Err(Error::Backend(format!(
                    "{operation} reported device removal; device_removed_reason={}",
                    self.device_removed_reason()
                )));
            }
            Ok(completed)
        }

        fn check_device_removed(&self, operation: &str) -> Result<()> {
            // SAFETY: The D3D12 device is a live COM object owned by this backend.
            match unsafe { self.device.GetDeviceRemovedReason() } {
                Ok(()) => Ok(()),
                Err(error) => Err(self.backend_error(operation, &error)),
            }
        }

        fn wait_for_fence_value(&self, fence_value: u64) -> Result<()> {
            let completed = self.completed_fence_value("ID3D12Fence::GetCompletedValue")?;
            if completed >= fence_value {
                return Ok(());
            }
            // SAFETY: Fence and event are valid until the wait completes.
            unsafe {
                self.fence
                    .SetEventOnCompletion(fence_value, self.fence_event.0)
            }
            .map_err(|error| self.backend_error("ID3D12Fence::SetEventOnCompletion", &error))?;
            let started_at = Instant::now();
            let mut warned_slow_wait = false;
            loop {
                let completed = self.completed_fence_value("ID3D12Fence::GetCompletedValue")?;
                if completed >= fence_value {
                    return Ok(());
                }
                self.check_device_removed("DX12 fence wait")?;

                // SAFETY: Event handle is valid and owned by FenceEvent.
                let wait_result =
                    unsafe { WaitForSingleObject(self.fence_event.0, DX12_FENCE_WAIT_POLL_MILLIS) };
                if wait_result == WAIT_OBJECT_0 {
                    continue;
                }
                if wait_result == WAIT_TIMEOUT {
                    if !warned_slow_wait && started_at.elapsed() >= DX12_FENCE_WAIT_WARNING_TIMEOUT
                    {
                        log!(
                            log::Level::Warn,
                            "DX12 fence wait exceeded {DX12_FENCE_WAIT_WARNING_TIMEOUT:?}: \
                             target_fence={fence_value} completed_fence={completed}; \
                             device_removed_reason={}",
                            self.device_removed_reason()
                        );
                        warned_slow_wait = true;
                    }
                    continue;
                }
                return Err(Error::Backend(format!(
                    "WaitForSingleObject failed while waiting for DX12 fence {fence_value}: \
                     {wait_result:?}"
                )));
            }
        }

        /// Submits texture uploads on the graphics queue without blocking the CPU.
        ///
        /// The recorded command objects and upload-ring pages stay alive until
        /// [`Self::poll_cleanup`] observes the returned fence value.
        fn upload_textures_2d(&mut self, copies: &[Dx12TextureCopyOwned]) -> Result<u64> {
            let recycled = if copies.is_empty() {
                None
            } else {
                self.upload_command_pool.pop()
            };
            let upload_commands = upload_textures_2d(
                &self.device,
                &self.graphics_queue,
                copies,
                recycled,
                self.timestamp_frequency.is_some(),
            )?;
            let fence_value = self.signal_frame()?;
            if let Some(commands) = upload_commands {
                self.pending_texture_uploads.retire(fence_value, commands);
            }
            Ok(fence_value)
        }

        fn backend_error(&self, operation: &str, error: &WindowsError) -> Error {
            // SAFETY: The D3D12 device is a live COM object owned by this backend.
            let removed_reason = unsafe { self.device.GetDeviceRemovedReason() }
                .err()
                .map(|reason| reason.to_string());
            let detail = format!(
                "{operation} failed: {error}; device_removed_reason={}",
                removed_reason.as_deref().unwrap_or("S_OK")
            );
            match removed_reason {
                // A failed removal query means the device is gone; callers
                // must stop submitting and recreate the device.
                Some(_) => Error::DeviceLost(detail),
                None => Error::Backend(detail),
            }
        }

        fn device_removed_reason(&self) -> String {
            // SAFETY: The D3D12 device is a live COM object owned by this backend.
            match unsafe { self.device.GetDeviceRemovedReason() } {
                Ok(()) => "S_OK".to_string(),
                Err(error) => error.to_string(),
            }
        }
    }

    fn create_factory() -> Result<IDXGIFactory4> {
        // SAFETY: Output interface is initialized by DXGI when the call succeeds.
        unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS::default()) }
            .map_err(|error| Error::Backend(error.to_string()))
    }

    /// Enumerates Direct3D 12 adapters visible through DXGI.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the DXGI factory cannot be created or adapter
    /// descriptors cannot be read.
    pub fn enumerate_adapter_info() -> Result<Vec<AdapterInfo>> {
        let factory = create_factory()?;
        let mut adapters = Vec::new();
        let mut adapter_index = 0;
        loop {
            // SAFETY: Factory is valid and adapter_index is advanced monotonically.
            let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(Error::Backend(error.to_string())),
            };
            adapter_index += 1;

            // SAFETY: Adapter is valid and DXGI initializes the descriptor.
            let desc =
                unsafe { adapter.GetDesc1() }.map_err(|error| Error::Backend(error.to_string()))?;
            let name = String::from_utf16_lossy(&desc.Description)
                .trim_end_matches('\0')
                .to_string();
            adapters.push(AdapterInfo {
                backend: BackendKind::Dx12,
                name,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                capabilities: BackendCapabilities {
                    surface: true,
                    cpu_visible_memory: true,
                    gpu_only_memory: true,
                },
            });
        }
        Ok(adapters)
    }

    struct Dx12AdapterDescription {
        name: String,
        vendor_id: u32,
        device_id: u32,
        dedicated_video_memory: usize,
        software: bool,
    }

    fn pick_adapter(factory: &IDXGIFactory4, desc: &DeviceDescriptor) -> Result<IDXGIAdapter1> {
        if let Some(requested_name) = desc.adapter_name.as_deref() {
            let requested_name = requested_name.trim();
            if !requested_name.is_empty() {
                return enumerate_adapters(factory)?
                    .into_iter()
                    .find_map(|(adapter, description)| {
                        description
                            .name
                            .eq_ignore_ascii_case(requested_name)
                            .then_some(adapter)
                    })
                    .ok_or_else(|| {
                        Dx12Error::Unavailable(format!(
                            "requested DX12 adapter is unavailable: {requested_name}"
                        ))
                        .into()
                    });
            }
        }

        if let Ok(factory6) = factory.cast::<IDXGIFactory6>()
            && let Some(adapter) = pick_adapter_by_gpu_preference(&factory6, desc.power_preference)?
        {
            return Ok(adapter);
        }

        let mut adapters = enumerate_adapters(factory)?
            .into_iter()
            .filter(|(_, description)| !description.software)
            .collect::<Vec<_>>();
        adapters.sort_by_key(|(_, description)| {
            fallback_adapter_rank(description.dedicated_video_memory, desc.power_preference)
        });
        if let Some((adapter, _)) = adapters.into_iter().next() {
            return Ok(adapter);
        }

        // SAFETY: The factory is live and initializes the requested WARP adapter interface.
        unsafe { factory.EnumWarpAdapter::<IDXGIAdapter1>() }.map_err(|error| {
            Dx12Error::Unavailable(format!(
                "no hardware DX12 adapter and WARP is unavailable: {error}"
            ))
            .into()
        })
    }

    fn pick_adapter_by_gpu_preference(
        factory: &IDXGIFactory6,
        power_preference: PowerPreference,
    ) -> Result<Option<IDXGIAdapter1>> {
        let preference = match power_preference {
            PowerPreference::LowPower => DXGI_GPU_PREFERENCE_MINIMUM_POWER,
            PowerPreference::HighPerformance => DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
        };
        let mut adapter_index = 0;
        loop {
            // SAFETY: Factory is live and DXGI validates the monotonically increasing index.
            let adapter = match unsafe {
                factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(adapter_index, preference)
            } {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => return Ok(None),
                Err(error) => return Err(Error::Backend(error.to_string())),
            };
            adapter_index += 1;
            if !adapter_description(&adapter)?.software {
                return Ok(Some(adapter));
            }
        }
    }

    fn enumerate_adapters(
        factory: &IDXGIFactory4,
    ) -> Result<Vec<(IDXGIAdapter1, Dx12AdapterDescription)>> {
        let mut adapters = Vec::new();
        let mut adapter_index = 0;
        loop {
            // SAFETY: Factory is live and DXGI validates the monotonically increasing index.
            let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(Error::Backend(error.to_string())),
            };
            adapter_index += 1;
            let description = adapter_description(&adapter)?;
            adapters.push((adapter, description));
        }
        Ok(adapters)
    }

    fn adapter_description(adapter: &IDXGIAdapter1) -> Result<Dx12AdapterDescription> {
        // SAFETY: Adapter is live and DXGI initializes the returned descriptor.
        let description =
            unsafe { adapter.GetDesc1() }.map_err(|error| Error::Backend(error.to_string()))?;
        Ok(Dx12AdapterDescription {
            name: String::from_utf16_lossy(&description.Description)
                .trim_end_matches('\0')
                .to_string(),
            vendor_id: description.VendorId,
            device_id: description.DeviceId,
            dedicated_video_memory: description.DedicatedVideoMemory,
            software: description.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0,
        })
    }

    fn fallback_adapter_rank(
        dedicated_video_memory: usize,
        power_preference: PowerPreference,
    ) -> usize {
        match power_preference {
            PowerPreference::LowPower => dedicated_video_memory,
            PowerPreference::HighPerformance => usize::MAX.saturating_sub(dedicated_video_memory),
        }
    }

    fn create_device(
        adapter: &IDXGIAdapter1,
    ) -> Result<windows::Win32::Graphics::Direct3D12::ID3D12Device> {
        let mut device = None;
        // SAFETY: Adapter is a valid DXGI adapter and output interface is initialized on success.
        unsafe { D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_11_0, &raw mut device) }
            .map_err(|error| Error::Backend(error.to_string()))?;
        device.ok_or_else(|| Error::Backend("D3D12CreateDevice returned no device".to_string()))
    }

    fn create_command_queue(
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    ) -> Result<ID3D12CommandQueue> {
        create_command_queue_of_type(device, D3D12_COMMAND_LIST_TYPE_DIRECT)
    }

    fn create_native_queue(
        device: &ID3D12Device,
        kind: D3D12_COMMAND_LIST_TYPE,
    ) -> Result<Dx12NativeQueue> {
        let queue = create_command_queue_of_type(device, kind)?;
        let fence = create_fence(device)?;
        // Query once during queue creation, never once per meshing batch.
        // COMPUTE and DIRECT queues may have different native timestamp rates.
        let timestamp_frequency_hz = unsafe { queue.GetTimestampFrequency() }
            .ok()
            .filter(|frequency| *frequency > 0);
        Ok(Dx12NativeQueue {
            queue,
            fence,
            next_fence_value: 1,
            timestamp_frequency_hz,
        })
    }

    fn create_command_queue_of_type(
        device: &ID3D12Device,
        kind: D3D12_COMMAND_LIST_TYPE,
    ) -> Result<ID3D12CommandQueue> {
        let desc = D3D12_COMMAND_QUEUE_DESC {
            Type: kind,
            Priority: 0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: Device is valid and queue descriptor is self-contained.
        unsafe { device.CreateCommandQueue(&raw const desc) }
            .map_err(|error| Error::Backend(error.to_string()))
    }

    fn create_fence(
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    ) -> Result<ID3D12Fence> {
        // SAFETY: Device is valid and output interface is initialized on success.
        unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|error| Error::Backend(error.to_string()))
    }

    fn query_resource_binding_tier(
        device: &ID3D12Device,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BINDING_TIER> {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS,
        };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: Node zero belongs to this live device; the output struct matches
        // the requested feature and its declared size.
        unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                (&raw mut options).cast(),
                std::mem::size_of_val(&options) as u32,
            )
        }
        .ok()?;
        Some(options.ResourceBindingTier)
    }

    /// Creates a descriptor heap at `requested` capacity, halving down to
    /// `minimum` when the driver cannot reserve the larger heap. The old fixed
    /// capacity failed large streamed scenes; the fallback keeps constrained
    /// devices usable.
    fn create_capped_descriptor_heap(
        device: &ID3D12Device,
        heap_type: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE,
        requested: u32,
        minimum: u32,
        shader_visible: bool,
    ) -> Result<DescriptorHeapAllocator> {
        let floor = minimum.max(1);
        let mut capacity = requested.max(floor);
        loop {
            match DescriptorHeapAllocator::new(device, heap_type, capacity, shader_visible) {
                Ok(heap) => return Ok(heap),
                Err(error) if capacity > floor => {
                    let next = (capacity / 2).max(floor);
                    log::warn!(
                        "nova-gfx DX12 descriptor heap with {capacity} descriptors failed; retrying with {next}: {error}"
                    );
                    capacity = next;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn create_command_allocator(device: &ID3D12Device) -> Result<ID3D12CommandAllocator> {
        // SAFETY: Device is valid and allocator type is direct.
        unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
            .map_err(|error| Error::Backend(error.to_string()))
    }

    fn create_command_list(
        device: &ID3D12Device,
        allocator: &ID3D12CommandAllocator,
    ) -> Result<ID3D12GraphicsCommandList> {
        // SAFETY: Device and allocator are valid; no initial pipeline state is bound here.
        unsafe {
            device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                allocator,
                Option::<&ID3D12PipelineState>::None,
            )
        }
        .map_err(|error| Error::Backend(error.to_string()))
    }

    fn create_empty_root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature> {
        let parameter = draw_step_constants_parameter();
        let root_signature_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: 1,
            pParameters: &raw const parameter,
            NumStaticSamplers: 0,
            pStaticSamplers: ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        let mut root_signature_blob = None;
        let mut error_blob = None;
        // SAFETY: Root signature descriptor is self-contained and output blobs are initialized on success.
        match unsafe {
            D3D12SerializeRootSignature(
                &raw const root_signature_desc,
                D3D_ROOT_SIGNATURE_VERSION_1,
                &raw mut root_signature_blob,
                Some(&raw mut error_blob),
            )
        } {
            Ok(()) => {
                let blob = root_signature_blob.ok_or_else(|| {
                    Error::Backend("D3D12SerializeRootSignature returned no blob".to_string())
                })?;
                // SAFETY: Blob pointer and size are valid for the duration of this read-only view.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    )
                };
                // SAFETY: Serialized root signature bytes are produced by D3D12 itself.
                unsafe { device.CreateRootSignature(0, bytes) }
                    .map_err(|error| Error::Backend(error.to_string()))
            }
            Err(error) => {
                let message = error_blob
                    .as_ref()
                    .map_or_else(|| error.to_string(), blob_message);
                Err(Error::Backend(message))
            }
        }
    }

    const FNV1A64_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV1A64_PRIME: u64 = 0x100000001b3;

    fn stable_hash_bytes(bytes: &[u8]) -> u64 {
        let mut hash = FNV1A64_OFFSET;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV1A64_PRIME);
        }
        hash
    }

    fn stable_hash_debug(value: &impl core::fmt::Debug) -> u64 {
        stable_hash_bytes(format!("{value:?}").as_bytes())
    }

    fn extend_stable_hash(hash: &mut u64, bytes: &[u8]) {
        for byte in bytes {
            *hash ^= u64::from(*byte);
            *hash = hash.wrapping_mul(FNV1A64_PRIME);
        }
    }

    fn dx12_pipeline_cache_dir(
        root: Option<&Path>,
        adapter: &Dx12AdapterDescription,
    ) -> Option<PathBuf> {
        let root = root?;
        let dir = root.join("dx12").join(format!(
            "{:04x}-{:04x}",
            adapter.vendor_id, adapter.device_id
        ));
        match fs::create_dir_all(&dir) {
            Ok(()) => Some(dir),
            Err(error) => {
                log::warn!(
                    "nova-gfx DX12 pipeline cache disabled: path={} error={error}",
                    dir.display()
                );
                None
            }
        }
    }

    fn shader_module_cache_key(stage: ShaderStage, entry_point: &str, bytecode: &[u8]) -> u64 {
        let mut hash = FNV1A64_OFFSET;
        extend_stable_hash(
            &mut hash,
            &[match stage {
                ShaderStage::Vertex => 0,
                ShaderStage::Fragment => 1,
                ShaderStage::Compute => 2,
            }],
        );
        extend_stable_hash(&mut hash, entry_point.as_bytes());
        extend_stable_hash(&mut hash, bytecode);
        hash
    }

    fn pipeline_cache_key(
        pipeline_layout_cache_key: u64,
        vertex_shader: &Dx12ShaderModule,
        fragment_shader: &Dx12ShaderModule,
        color_targets: &[ColorTargetState],
        depth_format: Option<Format>,
        depth_state: Option<DepthState>,
    ) -> u64 {
        let mut hash = FNV1A64_OFFSET;
        extend_stable_hash(&mut hash, &pipeline_layout_cache_key.to_le_bytes());
        extend_stable_hash(&mut hash, &vertex_shader.cache_key.to_le_bytes());
        extend_stable_hash(&mut hash, &fragment_shader.cache_key.to_le_bytes());
        extend_stable_hash(
            &mut hash,
            format!("{color_targets:?}|{depth_format:?}|{depth_state:?}").as_bytes(),
        );
        hash
    }

    fn read_pipeline_cache_blob(path: &Path, limit_bytes: u64) -> Option<Vec<u8>> {
        let bytes = fs::read(path).ok()?;
        if bytes.is_empty() || bytes.len() as u64 > limit_bytes {
            return None;
        }
        Some(bytes)
    }

    fn persist_pipeline_cache_blob(
        path: &Path,
        pipeline_state: &ID3D12PipelineState,
        limit_bytes: u64,
    ) {
        // SAFETY: The pipeline state is live and D3D12 owns the returned blob.
        let Ok(blob) = (unsafe { pipeline_state.GetCachedBlob() }) else {
            return;
        };
        // SAFETY: Blob pointer and size are valid for the duration of this read-only view.
        let bytes = unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
        };
        if bytes.is_empty() || bytes.len() as u64 > limit_bytes {
            return;
        }
        if let Err(error) = fs::write(path, bytes) {
            log::debug!(
                "nova-gfx DX12 pipeline cache write skipped: path={} error={error}",
                path.display()
            );
        }
    }

    #[expect(
        clippy::field_reassign_with_default,
        reason = "windows-rs D3D12 PSO structs are clearer when filled field-by-field"
    )]
    fn create_pipeline_state(
        device: &ID3D12Device,
        root_signature: &ID3D12RootSignature,
        vertex_shader: &Dx12ShaderModule,
        fragment_shader: &Dx12ShaderModule,
        color_targets: &[ColorTargetState],
        depth_format: Option<Format>,
        sample_count: u32,
        depth_state: Option<DepthState>,
        raster: gfx_core::RasterState,
        pipeline_layout_cache_key: u64,
        pipeline_cache_dir: Option<&Path>,
        pipeline_cache_limit_bytes: u64,
    ) -> Result<ID3D12PipelineState> {
        let mut blend_desc = D3D12_BLEND_DESC {
            AlphaToCoverageEnable: false.into(),
            IndependentBlendEnable: (color_targets.len() > 1).into(),
            ..Default::default()
        };
        for (index, target) in color_targets.iter().enumerate() {
            blend_desc.RenderTarget[index] =
                render_target_blend_desc(target.blend, target.write_mask);
        }
        let rasterizer_desc = D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: match raster.cull_mode {
                None => D3D12_CULL_MODE_NONE,
                Some(gfx_core::Face::Front) => {
                    windows::Win32::Graphics::Direct3D12::D3D12_CULL_MODE_FRONT
                }
                Some(gfx_core::Face::Back) => {
                    windows::Win32::Graphics::Direct3D12::D3D12_CULL_MODE_BACK
                }
            },
            FrontCounterClockwise: (raster.front_face == gfx_core::FrontFace::Ccw).into(),
            DepthBias: D3D12_DEFAULT_DEPTH_BIAS,
            DepthBiasClamp: D3D12_DEFAULT_DEPTH_BIAS_CLAMP,
            SlopeScaledDepthBias: D3D12_DEFAULT_SLOPE_SCALED_DEPTH_BIAS,
            DepthClipEnable: true.into(),
            MultisampleEnable: (sample_count > 1).into(),
            AntialiasedLineEnable: false.into(),
            ForcedSampleCount: 0,
            ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
        };
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC::default();
        desc.pRootSignature = core::mem::ManuallyDrop::new(Some(root_signature.clone()));
        desc.VS = shader_bytecode(vertex_shader.bytecode.as_slice());
        desc.PS = shader_bytecode(fragment_shader.bytecode.as_slice());
        desc.StreamOutput = D3D12_STREAM_OUTPUT_DESC::default();
        desc.BlendState = blend_desc;
        desc.SampleMask = u32::MAX;
        desc.RasterizerState = rasterizer_desc;
        desc.DepthStencilState =
            depth_state.map_or_else(D3D12_DEPTH_STENCIL_DESC::default, |depth_state| {
                D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: if depth_state.write_enabled {
                        D3D12_DEPTH_WRITE_MASK_ALL
                    } else {
                        D3D12_DEPTH_WRITE_MASK_ZERO
                    },
                    DepthFunc: depth_compare_function(depth_state.compare),
                    StencilEnable: depth_state.stencil.is_some().into(),
                    StencilReadMask: depth_state.stencil.map_or(0xff, |s| s.read_mask as u8),
                    StencilWriteMask: depth_state.stencil.map_or(0xff, |s| s.write_mask as u8),
                    FrontFace: depth_state
                        .stencil
                        .map(stencil_face_to_dx12)
                        .unwrap_or_default(),
                    BackFace: depth_state
                        .stencil
                        .map(stencil_face_to_dx12)
                        .unwrap_or_default(),
                    ..Default::default()
                }
            });
        desc.SampleDesc = DXGI_SAMPLE_DESC {
            Count: sample_count,
            Quality: dx12_msaa_quality(sample_count),
        };
        desc.InputLayout = D3D12_INPUT_LAYOUT_DESC {
            pInputElementDescs: ptr::null(),
            NumElements: 0,
        };
        desc.IBStripCutValue = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED;
        desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        desc.NumRenderTargets = u32::try_from(color_targets.len())
            .map_err(|error| Error::InvalidInput(error.to_string()))?;
        for (index, target) in color_targets.iter().enumerate() {
            desc.RTVFormats[index] = format_to_dxgi(target.format);
        }
        desc.DSVFormat = depth_format.map_or(DXGI_FORMAT_UNKNOWN, format_to_dxgi);
        desc.NodeMask = 0;
        desc.Flags = D3D12_PIPELINE_STATE_FLAG_NONE;

        let cache_path = pipeline_cache_dir.map(|dir| {
            dir.join(format!(
                "{:016x}-{:?}-{:?}.pso",
                pipeline_cache_key(
                    pipeline_layout_cache_key,
                    vertex_shader,
                    fragment_shader,
                    color_targets,
                    depth_format,
                    depth_state,
                ),
                raster.front_face,
                raster.cull_mode
            ))
        });
        let cached_blob = cache_path
            .as_deref()
            .and_then(|path| read_pipeline_cache_blob(path, pipeline_cache_limit_bytes));
        if let Some(bytes) = cached_blob.as_deref() {
            desc.CachedPSO = D3D12_CACHED_PIPELINE_STATE {
                pCachedBlob: bytes.as_ptr().cast(),
                CachedBlobSizeInBytes: bytes.len(),
            };
        }

        clear_d3d12_messages(device);
        // SAFETY: Pipeline state description points to live root signature and shader blobs.
        let first_attempt = unsafe { device.CreateGraphicsPipelineState(&raw const desc) };
        let mut rejected_cached_blob = false;
        let pipeline_state = if first_attempt.is_err() && cached_blob.is_some() {
            rejected_cached_blob = true;
            log::debug!(
                "nova-gfx DX12 rejected cached PSO; retrying uncached: path={}",
                cache_path
                    .as_ref()
                    .map_or_else(|| "<none>".to_string(), |path| path.display().to_string())
            );
            desc.CachedPSO = D3D12_CACHED_PIPELINE_STATE::default();
            clear_d3d12_messages(device);
            // SAFETY: Same live descriptor as above, with the stale cached blob removed.
            unsafe { device.CreateGraphicsPipelineState(&raw const desc) }
        } else {
            first_attempt
        };

        // SAFETY: The descriptor owns one temporary cloned COM reference for the calls above.
        unsafe {
            core::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        }

        let pipeline_state = pipeline_state.map_err(|error| {
            let messages = d3d12_messages(device);
            let suffix = if messages.is_empty() {
                String::new()
            } else {
                format!("; debug_messages={messages}")
            };
            Error::Backend(format!(
                "ID3D12Device::CreateGraphicsPipelineState failed: {error}{suffix}"
            ))
        })?;

        // Only pipeline construction (not the 3D frame/DrawIndirect path)
        // reaches here. Persist the driver-produced PSO blob so a later
        // launch avoids recompilation; failures do not affect rendering.
        if (cached_blob.is_none() || rejected_cached_blob)
            && let Some(cache_path) = cache_path.as_deref()
        {
            persist_pipeline_cache_blob(cache_path, &pipeline_state, pipeline_cache_limit_bytes);
        }

        Ok(pipeline_state)
    }

    fn depth_compare_function(compare: CompareFunction) -> D3D12_COMPARISON_FUNC {
        match compare {
            CompareFunction::Never => D3D12_COMPARISON_FUNC_NEVER,
            CompareFunction::Less => D3D12_COMPARISON_FUNC_LESS,
            CompareFunction::Equal => D3D12_COMPARISON_FUNC_EQUAL,
            CompareFunction::LessEqual => D3D12_COMPARISON_FUNC_LESS_EQUAL,
            CompareFunction::Greater => D3D12_COMPARISON_FUNC_GREATER,
            CompareFunction::NotEqual => D3D12_COMPARISON_FUNC_NOT_EQUAL,
            CompareFunction::GreaterEqual => D3D12_COMPARISON_FUNC_GREATER_EQUAL,
            CompareFunction::Always => D3D12_COMPARISON_FUNC_ALWAYS,
        }
    }

    fn stencil_op_to_dx12(op: StencilOp) -> D3D12_STENCIL_OP {
        match op {
            StencilOp::Keep => D3D12_STENCIL_OP_KEEP,
            StencilOp::Zero => D3D12_STENCIL_OP_ZERO,
            StencilOp::Replace => D3D12_STENCIL_OP_REPLACE,
            StencilOp::IncrementClamp => D3D12_STENCIL_OP_INCR_SAT,
            StencilOp::DecrementClamp => D3D12_STENCIL_OP_DECR_SAT,
            StencilOp::Invert => D3D12_STENCIL_OP_INVERT,
            StencilOp::IncrementWrap => D3D12_STENCIL_OP_INCR,
            StencilOp::DecrementWrap => D3D12_STENCIL_OP_DECR,
        }
    }

    fn stencil_face_to_dx12(stencil: StencilState) -> D3D12_DEPTH_STENCILOP_DESC {
        use windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCILOP_DESC;
        D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: stencil_op_to_dx12(stencil.front.fail_op),
            StencilDepthFailOp: stencil_op_to_dx12(stencil.front.depth_fail_op),
            StencilPassOp: stencil_op_to_dx12(stencil.front.pass_op),
            StencilFunc: depth_compare_function(stencil.front.compare),
        }
    }

    fn shader_bytecode(bytecode: &[u8]) -> D3D12_SHADER_BYTECODE {
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytecode.as_ptr().cast(),
            BytecodeLength: bytecode.len(),
        }
    }

    fn color_write_mask(write_mask: ColorWrites) -> u8 {
        let mut native = 0_u8;
        if write_mask.contains(ColorWrites::RED) {
            native |= D3D12_COLOR_WRITE_ENABLE_RED.0 as u8;
        }
        if write_mask.contains(ColorWrites::GREEN) {
            native |= D3D12_COLOR_WRITE_ENABLE_GREEN.0 as u8;
        }
        if write_mask.contains(ColorWrites::BLUE) {
            native |= D3D12_COLOR_WRITE_ENABLE_BLUE.0 as u8;
        }
        if write_mask.contains(ColorWrites::ALPHA) {
            native |= D3D12_COLOR_WRITE_ENABLE_ALPHA.0 as u8;
        }
        native
    }

    fn color_targets_match(
        render_pass: &Dx12RenderPass,
        color_targets: &[ColorTargetState],
    ) -> bool {
        color_targets.len() == render_pass.color_formats.len()
            && color_targets
                .iter()
                .zip(render_pass.color_formats.iter())
                .all(|(target, format)| target.format == *format)
    }

    fn render_target_blend_desc(
        blend_mode: BlendMode,
        write_mask: ColorWrites,
    ) -> D3D12_RENDER_TARGET_BLEND_DESC {
        let (blend_enable, src_blend, dest_blend, src_blend_alpha, dest_blend_alpha) =
            match blend_mode {
                BlendMode::Replace => (
                    false.into(),
                    D3D12_BLEND_ONE,
                    D3D12_BLEND_ZERO,
                    D3D12_BLEND_ONE,
                    D3D12_BLEND_ZERO,
                ),
                BlendMode::Alpha => (
                    true.into(),
                    D3D12_BLEND_SRC_ALPHA,
                    D3D12_BLEND_INV_SRC_ALPHA,
                    D3D12_BLEND_ONE,
                    D3D12_BLEND_INV_SRC_ALPHA,
                ),
                BlendMode::PremultipliedAlpha => (
                    true.into(),
                    D3D12_BLEND_ONE,
                    D3D12_BLEND_INV_SRC_ALPHA,
                    D3D12_BLEND_ONE,
                    D3D12_BLEND_INV_SRC_ALPHA,
                ),
                BlendMode::AdditiveAlpha => (
                    true.into(),
                    D3D12_BLEND_ONE,
                    D3D12_BLEND_INV_SRC_ALPHA,
                    D3D12_BLEND_ONE,
                    D3D12_BLEND_ONE,
                ),
                BlendMode::SubpixelDualSource => (
                    true.into(),
                    D3D12_BLEND_SRC1_COLOR,
                    D3D12_BLEND_INV_SRC1_COLOR,
                    D3D12_BLEND_ONE,
                    D3D12_BLEND_ZERO,
                ),
            };
        D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: blend_enable,
            LogicOpEnable: false.into(),
            SrcBlend: src_blend,
            DestBlend: dest_blend,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: src_blend_alpha,
            DestBlendAlpha: dest_blend_alpha,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: color_write_mask(write_mask),
        }
    }

    fn primitive_topology_to_dx12(topology: PrimitiveTopology) -> D3D_PRIMITIVE_TOPOLOGY {
        match topology {
            PrimitiveTopology::TriangleList => D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            PrimitiveTopology::TriangleStrip => D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
        }
    }

    fn dx12_rect_from_scissor(
        scissor: gfx_core::ScissorRect,
        extent: gfx_core::Extent2d,
    ) -> Result<windows::Win32::Foundation::RECT> {
        let x = scissor.x.min(extent.width());
        let y = scissor.y.min(extent.height());
        let right = scissor.x.saturating_add(scissor.width).min(extent.width());
        let bottom = scissor
            .y
            .saturating_add(scissor.height)
            .min(extent.height());
        Ok(windows::Win32::Foundation::RECT {
            left: i32::try_from(x)
                .map_err(|error| Error::InvalidInput(format!("scissor x overflow: {error}")))?,
            top: i32::try_from(y)
                .map_err(|error| Error::InvalidInput(format!("scissor y overflow: {error}")))?,
            right: i32::try_from(right)
                .map_err(|error| Error::InvalidInput(format!("scissor right overflow: {error}")))?,
            bottom: i32::try_from(bottom).map_err(|error| {
                Error::InvalidInput(format!("scissor bottom overflow: {error}"))
            })?,
        })
    }

    fn union_scissor_rects(left: ScissorRect, right: ScissorRect) -> ScissorRect {
        let x = left.x.min(right.x);
        let y = left.y.min(right.y);
        let right_edge = left
            .x
            .saturating_add(left.width)
            .max(right.x.saturating_add(right.width));
        let bottom_edge = left
            .y
            .saturating_add(left.height)
            .max(right.y.saturating_add(right.height));
        ScissorRect {
            x,
            y,
            width: right_edge.saturating_sub(x),
            height: bottom_edge.saturating_sub(y),
        }
    }

    fn intersect_scissor_rects(left: ScissorRect, right: ScissorRect) -> ScissorRect {
        let x = left.x.max(right.x);
        let y = left.y.max(right.y);
        let right_edge = left
            .x
            .saturating_add(left.width)
            .min(right.x.saturating_add(right.width));
        let bottom_edge = left
            .y
            .saturating_add(left.height)
            .min(right.y.saturating_add(right.height));
        ScissorRect {
            x,
            y,
            width: right_edge.saturating_sub(x),
            height: bottom_edge.saturating_sub(y),
        }
    }

    fn rebuild_render_targets(device: &ID3D12Device, swapchain: &mut Dx12Swapchain) -> Result<()> {
        let image_count = swapchain.image_count;
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: image_count,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: Device is valid and descriptor heap desc is self-contained.
        let rtv_heap: ID3D12DescriptorHeap =
            unsafe { device.CreateDescriptorHeap(&raw const heap_desc) }
                .map_err(|error| Error::Backend(error.to_string()))?;
        // SAFETY: Device is valid and returns a static descriptor size for RTV heaps.
        let descriptor_size =
            unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) };
        // SAFETY: Descriptor heap is valid and owns CPU descriptors.
        let heap_start = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
        let mut render_targets = Vec::with_capacity(image_count as usize);
        for index in 0..image_count {
            // SAFETY: Backbuffer index is within BufferCount.
            let resource: ID3D12Resource = unsafe { swapchain.swapchain.GetBuffer(index) }
                .map_err(|error| Error::Backend(error.to_string()))?;
            let handle = descriptor_handle_at(heap_start, descriptor_size, index)?;
            // SAFETY: Resource is a swapchain backbuffer and handle points into the RTV heap.
            unsafe {
                device.CreateRenderTargetView(&resource, None, handle);
            }
            render_targets.push(resource);
        }
        // SAFETY: Swapchain is valid.
        swapchain.frame_index = unsafe { swapchain.swapchain.GetCurrentBackBufferIndex() };
        swapchain.rtv_heap = Some(rtv_heap);
        swapchain.render_targets = render_targets;
        swapchain.rtv_descriptor_size = descriptor_size;
        swapchain.pending_damage = vec![Dx12BackBufferDamage::Full; image_count as usize];
        Ok(())
    }

    fn descriptor_handle_at(
        start: D3D12_CPU_DESCRIPTOR_HANDLE,
        increment: u32,
        index: u32,
    ) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE> {
        let offset = usize::try_from(u64::from(increment) * u64::from(index)).map_err(|error| {
            Error::InvalidInput(format!("descriptor handle offset overflow: {error}"))
        })?;
        let ptr = start
            .ptr
            .checked_add(offset)
            .ok_or_else(|| Error::InvalidInput("descriptor handle offset overflow".to_string()))?;
        Ok(D3D12_CPU_DESCRIPTOR_HANDLE { ptr })
    }

    fn transition_barrier(
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: core::mem::ManuallyDrop::new(Some(resource.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    fn record_transition_barrier(
        command_list: &ID3D12GraphicsCommandList,
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) {
        let mut barrier = transition_barrier(resource, before, after);
        // SAFETY: Command list is open and the barrier references a live resource for this call.
        unsafe { command_list.ResourceBarrier(std::slice::from_ref(&barrier)) };
        release_transition_barrier_resource(&mut barrier);
    }

    fn release_transition_barrier_resource(barrier: &mut D3D12_RESOURCE_BARRIER) {
        // SAFETY: `transition_barrier` always constructs the Transition variant and owns exactly
        // one cloned COM reference in pResource. Dropping it after ResourceBarrier releases only
        // the temporary reference, not the original resource held by the registry.
        unsafe {
            let transition = &mut *barrier.Anonymous.Transition;
            core::mem::ManuallyDrop::drop(&mut transition.pResource);
        }
    }

    fn release_texture_copy_location_resource(location: &mut D3D12_TEXTURE_COPY_LOCATION) {
        // SAFETY: The copy location owns exactly one cloned COM reference in pResource. The D3D12
        // call has already copied the location data into the command stream.
        unsafe {
            core::mem::ManuallyDrop::drop(&mut location.pResource);
        }
    }

    fn present_mode_to_dxgi(mode: PresentMode, supports_tearing: bool) -> (u32, DXGI_PRESENT) {
        match mode {
            PresentMode::Immediate => (
                0,
                if supports_tearing {
                    DXGI_PRESENT_ALLOW_TEARING
                } else {
                    DXGI_PRESENT::default()
                },
            ),
            // Flip-model present with sync interval 0 and no tearing flag gives
            // latest-frame-wins semantics at the next vblank (true mailbox).
            PresentMode::Mailbox => (0, DXGI_PRESENT::default()),
            PresentMode::Fifo => (1, DXGI_PRESENT::default()),
        }
    }

    fn blob_message(blob: &ID3DBlob) -> String {
        // SAFETY: D3DBlob pointer and size are valid for the lifetime of the blob COM object.
        let bytes = unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
        };
        String::from_utf8_lossy(bytes).into_owned()
    }

    struct FenceEvent(HANDLE);

    impl FenceEvent {
        fn new() -> Result<Self> {
            // SAFETY: Requesting an unnamed manual-reset event with initial non-signaled state.
            let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
                .map_err(|error| Error::Backend(error.to_string()))?;
            Ok(Self(handle))
        }
    }

    impl Backend for Dx12Device {
        const BACKEND_KIND: BackendKind = BackendKind::Dx12;

        fn adapter_name(&self) -> &str {
            &self.adapter_name
        }
    }

    impl SurfaceDevice for Dx12Device {
        type SurfaceTarget = dyn Dx12SurfaceTarget;

        fn create_surface(
            &mut self,
            target: &Self::SurfaceTarget,
            desc: &SurfaceDescriptor,
        ) -> Result<SurfaceId> {
            Self::create_surface(self, target, desc)
        }

        fn create_swapchain(
            &mut self,
            surface: SurfaceId,
            config: SurfaceConfig,
        ) -> Result<SwapchainId> {
            Self::create_swapchain(self, surface, config)
        }

        fn prepare_swapchain_resize(&mut self, swapchain: SwapchainId) -> Result<bool> {
            self.poll_swapchain_resize(swapchain)
        }

        fn set_swapchain_source_extent(
            &mut self,
            swapchain: SwapchainId,
            extent: gfx_core::Extent2d,
        ) -> Result<()> {
            Self::set_swapchain_source_extent(self, swapchain, extent)
        }

        fn resize_swapchain(
            &mut self,
            swapchain: SwapchainId,
            size: gfx_core::Extent2d,
        ) -> Result<()> {
            Self::resize_swapchain(self, swapchain, size.width(), size.height())
        }

        fn recreate_swapchain(
            &mut self,
            swapchain: SwapchainId,
            config: SurfaceConfig,
        ) -> Result<SwapchainId> {
            Self::recreate_swapchain(self, swapchain, config)
        }

        fn destroy_swapchain(&mut self, swapchain: SwapchainId) -> Result<()> {
            Self::destroy_swapchain(self, swapchain)
        }

        fn destroy_surface(&mut self, surface: SurfaceId) -> Result<()> {
            Self::destroy_surface(self, surface)
        }
    }

    impl ResourceDevice for Dx12Device {
        fn texture_volume_capabilities(&self) -> gfx_core::TextureVolumeCapabilities {
            // Feature-level 11.0 has a mandated 3D dimension limit.
            // Native texture3D SRV/UAV creation is implemented in the
            // resource-table path below.
            gfx_core::TextureVolumeCapabilities {
                max_dimension_3d:
                    windows::Win32::Graphics::Direct3D12::D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION,
                sampled: true,
                storage: true,
            }
        }

        fn texture_array_capabilities(&self) -> gfx_core::TextureArrayCapabilities {
            // FL11.0 guarantees these D3D12 resource limits; they are not
            // queryable per adapter. Dynamic indexed sampling for Generated
            // Mesh stays disabled until its shader path is wired.
            gfx_core::TextureArrayCapabilities {
                max_dimension_2d:
                    windows::Win32::Graphics::Direct3D12::D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION,
                max_array_layers:
                    windows::Win32::Graphics::Direct3D12::D3D12_REQ_TEXTURE2D_ARRAY_AXIS_DIMENSION,
                array_resources: true,
                layer_uploads: true,
                indexed_sampling: false,
            }
        }

        fn max_color_attachments(&self) -> u32 {
            // D3D12 feature level 11.0 guarantees eight simultaneous render targets.
            gfx_core::MAX_COLOR_ATTACHMENTS as u32
        }

        fn multisample_capabilities(&self) -> gfx_core::MultisampleCapabilities {
            dx12_multisample_capabilities(&self.device)
        }

        fn sample_zero_position(&self, sample_count: u32) -> Option<[f32; 2]> {
            match sample_count {
                1 => Some([0.5, 0.5]),
                // Both the resource and its PSO use the explicit standard
                // 4x pattern, so a depth load at sample zero has a fixed UV.
                4 => Some([0.375, 0.125]),
                _ => None,
            }
        }

        fn buffer_binding_limits(&self) -> gfx_core::BufferBindingLimits {
            // Raw SRV/UAV views use u32 element indices of four-byte units.
            // Native CBV offsets use 256-byte alignment and 64 KiB ranges.
            gfx_core::BufferBindingLimits {
                storage_offset_alignment: 4,
                max_storage_binding_bytes: u64::from(u32::MAX) * 4,
                uniform_offset_alignment: 256,
                max_uniform_binding_bytes: 64 * 1024,
            }
        }

        fn compute_capabilities(&self) -> gfx_core::ComputeCapabilities {
            compute::capabilities()
        }
        fn compute_bind_group_capabilities(&self) -> gfx_core::ComputeBindGroupCapabilities {
            gfx_core::ComputeBindGroupCapabilities {
                buffers: true,
                sampled_textures: true,
                samplers: true,
                storage_textures: true,
            }
        }
        fn dispatch_compute(&mut self, dispatch: &gfx_core::ComputeDispatch<'_>) -> Result<()> {
            self.dispatch_buffers(dispatch)
        }

        fn dispatch_compute_bind_group(
            &mut self,
            dispatch: &gfx_core::ComputeBindGroupDispatch,
        ) -> Result<()> {
            self.dispatch_resource_set_profiled(dispatch, dispatch.gpu_work_tag)
        }
        fn dispatch_compute_batch(
            &mut self,
            dispatches: &[gfx_core::ComputeDispatch<'_>],
        ) -> Result<()> {
            self.dispatch_buffer_batch(dispatches)
        }
        fn gpu_work_timestamps_supported(&self) -> bool {
            self.timestamp_frequency.is_some()
        }
        fn dispatch_compute_batch_profiled(
            &mut self,
            dispatches: &[gfx_core::ComputeDispatch<'_>],
            tag: gfx_core::GpuTimestampTag,
        ) -> Result<()> {
            self.dispatch_buffer_batch_profiled(dispatches, Some(tag))
        }
        fn dispatch_compute_batch_tagged(
            &mut self, dispatches: &[gfx_core::ComputeDispatch<'_>],
            tags: &[Option<gfx_core::GpuTimestampTag>],
        ) -> Result<()> {
            if dispatches.len() != tags.len() {
                return Err(Error::InvalidInput("compute tag count mismatch".into()));
            }
            if tags.iter().all(Option::is_none) {
                return self.dispatch_buffer_batch(dispatches);
            }
            self.dispatch_buffer_batch_impl(dispatches, None, None, tags).map(|_| ())
        }
        fn write_buffer_batch_profiled<'a>(
            &mut self,
            writes: impl IntoIterator<Item = BufferWrite<'a>>,
            tag: gfx_core::GpuTimestampTag,
        ) -> Result<BufferUploadStats> {
            self.upload_buffer_batch_profiled(writes, Some(tag))
        }
        fn drain_gpu_work_timestamps(
            &mut self,
            output: &mut Vec<gfx_core::GpuTimestampSample>,
        ) -> Result<()> {
            self.poll_cleanup();
            output.append(&mut self.gpu_work_samples);
            Ok(())
        }
        fn texture_copy_limits(&self) -> gfx_core::TextureCopyLimits {
            // D3D12 placed footprints pad rows to 256 bytes and place them on a 512-byte
            // boundary; both are spec constants rather than queryable limits.
            gfx_core::TextureCopyLimits {
                row_pitch_alignment: 256,
                buffer_offset_alignment: 512,
            }
        }

        fn copy_texture_buffer_batch(
            &mut self,
            copies: &[gfx_core::TextureBufferCopy],
        ) -> Result<()> {
            self.copy_texture_buffer_regions(copies)
        }

        fn copy_texture_batch(&mut self, copies: &[gfx_core::TextureCopy]) -> Result<()> {
            self.copy_texture_regions(copies)
        }

        fn create_buffer(&mut self, desc: &BufferDescriptor) -> Result<BufferId> {
            Self::create_buffer(self, desc)
        }

        fn write_buffer(&mut self, buffer: BufferId, offset: u64, data: &[u8]) -> Result<()> {
            Self::write_buffer(self, buffer, offset, data)
        }

        fn write_buffer_batch<'a>(
            &mut self,
            writes: impl IntoIterator<Item = BufferWrite<'a>>,
        ) -> Result<BufferUploadStats> {
            self.upload_buffer_batch(writes)
        }

        fn create_texture(&mut self, desc: &TextureDescriptor) -> Result<TextureId> {
            Self::create_texture(self, desc)
        }

        fn write_texture(&mut self, desc: TextureWriteDescriptor, data: &[u8]) -> Result<()> {
            Self::write_texture(self, desc, data)
        }

        fn write_texture_array_layer(
            &mut self,
            desc: gfx_core::TextureArrayLayerWriteDescriptor,
            data: &[u8],
        ) -> Result<()> {
            self.write_texture_array_batch(&[(desc, data)])
        }

        fn write_texture_array_batch(
            &mut self,
            writes: &[(gfx_core::TextureArrayLayerWriteDescriptor, &[u8])],
        ) -> Result<()> {
            let caps = self.texture_array_capabilities();
            let mut plans = Vec::with_capacity(writes.len());
            for &(desc, data) in writes {
                let texture = self.textures.get(desc.texture)?;
                desc.validate_against(&texture.desc, caps, data.len())?;
                let slice = desc.upload;
                let descriptor = TextureWriteDescriptor {
                    texture: desc.texture,
                    mip_level: slice.mip_level,
                    origin: slice.origin,
                    size: slice.extent,
                    layout: slice.layout,
                };
                let format = texture.desc.format;
                plans.push(Dx12TextureCopyPlan {
                    subresource_index: desc.subresource_index(texture.desc.mip_level_count)?,
                    write: TextureWrite { descriptor, data },
                    texture: texture.resource.clone().ok_or_else(|| {
                        Error::Backend("DX12 layered texture has no resource".into())
                    })?,
                    old_state: texture.state,
                    format,
                    upload_layout: texture_upload_layout(descriptor, format)?,
                });
            }
            self.submit_texture_copies(plans)
        }

        fn write_texture_batch<'a>(
            &mut self,
            writes: impl IntoIterator<Item = TextureWrite<'a>>,
        ) -> Result<()> {
            Self::write_texture_batch(self, writes)
        }

        fn create_texture_view(&mut self, desc: &TextureViewDescriptor) -> Result<TextureViewId> {
            Self::create_texture_view(self, desc)
        }

        fn create_sampler(&mut self, desc: &SamplerDescriptor) -> Result<SamplerId> {
            Self::create_sampler(self, desc)
        }

        fn create_bind_group_layout(
            &mut self,
            desc: &BindGroupLayoutDescriptor,
        ) -> Result<BindGroupLayoutId> {
            Self::create_bind_group_layout(self, desc)
        }

        fn create_bind_group(&mut self, desc: &BindGroupDescriptor) -> Result<BindGroupId> {
            Self::create_bind_group(self, desc)
        }

        fn destroy_buffer(&mut self, buffer: BufferId) -> Result<()> {
            Self::destroy_buffer(self, buffer)
        }

        fn destroy_texture(&mut self, texture: TextureId) -> Result<()> {
            Self::destroy_texture(self, texture)
        }

        fn destroy_texture_view(&mut self, view: TextureViewId) -> Result<()> {
            Self::destroy_texture_view(self, view)
        }

        fn destroy_sampler(&mut self, sampler: SamplerId) -> Result<()> {
            Self::destroy_sampler(self, sampler)
        }

        fn destroy_bind_group_layout(&mut self, layout: BindGroupLayoutId) -> Result<()> {
            Self::destroy_bind_group_layout(self, layout)
        }

        fn destroy_bind_group(&mut self, bind_group: BindGroupId) -> Result<()> {
            Self::destroy_bind_group(self, bind_group)
        }
    }

    impl PipelineDevice for Dx12Device {
        fn create_pipeline_layout(
            &mut self,
            desc: &PipelineLayoutDescriptor,
        ) -> Result<PipelineLayoutId> {
            Self::create_pipeline_layout(self, desc)
        }

        fn create_shader_module(
            &mut self,
            desc: &ShaderModuleDescriptor,
        ) -> Result<ShaderModuleId> {
            Self::create_shader_module(self, desc)
        }

        fn create_render_pass(&mut self, desc: &RenderPassDescriptor) -> Result<RenderPassId> {
            Self::create_render_pass(self, desc)
        }

        fn create_render_pipeline(
            &mut self,
            desc: &RenderPipelineDescriptor,
            viewport_extent: gfx_core::Extent2d,
        ) -> Result<RenderPipelineId> {
            Self::create_render_pipeline(self, desc, viewport_extent)
        }

        fn destroy_pipeline_layout(&mut self, layout: PipelineLayoutId) -> Result<()> {
            Self::destroy_pipeline_layout(self, layout)
        }

        fn destroy_shader_module(&mut self, shader: ShaderModuleId) -> Result<()> {
            Self::destroy_shader_module(self, shader)
        }

        fn destroy_render_pass(&mut self, render_pass: RenderPassId) -> Result<()> {
            Self::destroy_render_pass(self, render_pass)
        }

        fn destroy_render_pipeline(&mut self, pipeline: RenderPipelineId) -> Result<()> {
            Self::destroy_render_pipeline(self, pipeline)
        }
    }

    impl CommandDevice for Dx12Device {
        fn create_command_encoder(
            &mut self,
            desc: &CommandEncoderDescriptor,
        ) -> Result<CommandEncoderId> {
            Self::create_command_encoder(self, desc)
        }

        fn record_draw_desc(
            &mut self,
            encoder: CommandEncoderId,
            draw: DrawDescriptor,
        ) -> Result<()> {
            Self::record_draw_desc(self, encoder, &draw)
        }

        fn submit(&mut self, encoder: CommandEncoderId) -> Result<()> {
            Self::submit(self, encoder)
        }

        fn destroy_command_encoder(&mut self, encoder: CommandEncoderId) -> Result<()> {
            Self::destroy_command_encoder(self, encoder)
        }
    }

    impl SubmissionDevice for Dx12Device {
        fn independent_queue(&self, stage: gfx_core::GpuWorkStage) -> Option<gfx_core::GpuQueueId> {
            let index = match stage {
                gfx_core::GpuWorkStage::Graphics if self.sidecar_queue.is_some() => 1,
                // Prefer the actual dedicated COMPUTE hardware queue with
                // typed native command lists, DIRECT release barriers, and
                // GPU-side input/output waits. Fall back to the second DIRECT
                // queue only when the hardware cannot allocate COMPUTE.
                gfx_core::GpuWorkStage::Compute if self.async_compute.is_some() => 2,
                gfx_core::GpuWorkStage::Compute if self.sidecar_queue.is_some() => 1,
                gfx_core::GpuWorkStage::Transfer if self.async_transfer.is_some() => 3,
                _ => return None,
            };
            Some(gfx_core::GpuQueueId { family: 0, index })
        }

        fn checkpoint_gpu_queue(&mut self, queue: gfx_core::GpuQueueId) -> Result<SubmissionId> {
            if queue == gfx_core::GpuQueueId::PRIMARY {
                return self.checkpoint_ordered_queue(gfx_core::GpuWorkStage::Graphics);
            }
            let (native, fence, fence_value, kind) = match (queue.family, queue.index) {
                (0, 1) => {
                    let native = self.sidecar_queue.clone().ok_or_else(|| {
                        Error::Unavailable("DX12 independent DIRECT queue is unavailable".into())
                    })?;
                    let fence = self.sidecar_fence.clone().ok_or_else(|| {
                        Error::Unavailable(
                            "DX12 independent DIRECT queue fence is unavailable".into(),
                        )
                    })?;
                    let value = self.next_sidecar_fence_value;
                    self.next_sidecar_fence_value = value.checked_add(1).ok_or_else(|| {
                        Error::InvalidInput("DX12 sidecar timeline exhausted".into())
                    })?;
                    (native, fence, value, Dx12SubmissionQueue::Sidecar)
                }
                (0, 2) | (0, 3) => {
                    let native = if queue.index == 2 {
                        &mut self.async_compute
                    } else {
                        &mut self.async_transfer
                    }
                    .as_mut()
                    .ok_or_else(|| {
                        Error::Unavailable("DX12 requested dedicated queue is unavailable".into())
                    })?;
                    let value = native.next_fence_value;
                    native.next_fence_value = value.checked_add(1).ok_or_else(|| {
                        Error::InvalidInput("DX12 dedicated queue timeline exhausted".into())
                    })?;
                    let kind = if queue.index == 2 {
                        Dx12SubmissionQueue::Compute
                    } else {
                        Dx12SubmissionQueue::Transfer
                    };
                    (native.queue.clone(), native.fence.clone(), value, kind)
                }
                _ => {
                    return Err(Error::Unavailable(
                        "DX12 checkpoint target does not exist on this device".into(),
                    ));
                }
            };
            // SAFETY: The native queue and fence belong to the same device.
            // Signal is a GPU-side operation that completes after every prior
            // native command/wait on this physical queue; no CPU wait occurs.
            unsafe { native.Signal(&fence, fence_value) }.map_err(|error| {
                Error::Backend(format!("DX12 native {:?} checkpoint Signal: {error}", kind,))
            })?;
            self.check_device_removed("DX12 native queue checkpoint")?;
            Ok(self.submissions.insert(Dx12Submission {
                fence_value,
                queue: kind,
                ready_wake: None,
            }))
        }

        fn submit_compute(&mut self, submit: gfx_core::ComputeSubmit<'_>) -> Result<SubmissionId> {
            let gfx_core::ComputeSubmit {
                queue,
                dispatches,
                timestamp_tag,
            } = submit;
            // The dedicated COMPUTE path uses a COMPUTE-typed allocator
            // and command list with PRIMARY release to COMMON and a native
            // COMPUTE->Graphics GPU-side wait. The independent DIRECT queue
            // remains an opt-in fallback and may share the 3D sidecar.
            if queue != gfx_core::GpuQueueId::PRIMARY
                && queue
                    != (gfx_core::GpuQueueId {
                        family: 0,
                        index: 1,
                    })
                && queue
                    != (gfx_core::GpuQueueId {
                        family: 0,
                        index: 2,
                    })
            {
                return Err(Error::Unavailable(
                    "DX12 requested Compute queue is not supported".into(),
                ));
            }
            self.dispatch_buffer_batch_on_queue(dispatches, timestamp_tag, Some(queue))?
                .ok_or_else(|| {
                    Error::Unavailable("DX12 native Compute submit has no completion fence".into())
                })
        }

        fn submit_buffer_copies_on_queue(
            &mut self,
            queue: gfx_core::GpuQueueId,
            copies: &[gfx_core::GpuBufferCopy],
        ) -> Result<SubmissionId> {
            self.submit_copy_buffer_batch_native(queue, copies)
        }

        fn enqueue_gpu_queue_wait(
            &mut self,
            target_queue: gfx_core::GpuQueueId,
            producer: SubmissionId,
        ) -> Result<gfx_core::GpuNativeWaitProof> {
            let (producer_kind, producer_value) = {
                let accepted = self.submissions.get(producer)?;
                (accepted.queue, accepted.fence_value)
            };
            let source_queue = match producer_kind {
                Dx12SubmissionQueue::Primary => gfx_core::GpuQueueId::PRIMARY,
                Dx12SubmissionQueue::Sidecar => gfx_core::GpuQueueId {
                    family: 0,
                    index: 1,
                },
                Dx12SubmissionQueue::Compute => gfx_core::GpuQueueId {
                    family: 0,
                    index: 2,
                },
                Dx12SubmissionQueue::Transfer => gfx_core::GpuQueueId {
                    family: 0,
                    index: 3,
                },
            };
            if target_queue == source_queue {
                return Err(Error::InvalidInput(
                    "cross-queue GPU wait must target a distinct physical queue".into(),
                ));
            }
            let source_fence = self.submission_fence(producer_kind)?;
            let consumer = if target_queue == gfx_core::GpuQueueId::PRIMARY {
                self.graphics_queue.clone()
            } else {
                match (target_queue.family, target_queue.index) {
                    (0, 1) => self.sidecar_queue.clone(),
                    (0, 2) => self.async_compute.as_ref().map(|q| q.queue.clone()),
                    (0, 3) => self.async_transfer.as_ref().map(|q| q.queue.clone()),
                    _ => None,
                }
                .ok_or_else(|| {
                    Error::Unavailable("DX12 target native queue is unavailable".into())
                })?
            };
            // SAFETY: The producer has already enqueued Signal for precisely
            // this queue-specific fence value. Both COM queues and the fence
            // belong to this device. ID3D12CommandQueue::Wait is GPU-side and
            // never stalls the CPU or spuriously completes the producer.
            unsafe { consumer.Wait(&source_fence, producer_value) }.map_err(|error| {
                Error::Backend(format!("DX12 native cross-queue GPU Wait: {error}"))
            })?;
            // SAFETY: The specific native consumer GPU queue successfully
            // enqueued its Wait of the source queue's fence value.
            Ok(unsafe { gfx_core::GpuNativeWaitProof::after_native_wait(producer, target_queue) })
        }

        fn checkpoint_ordered_queue(
            &mut self,
            _stage: gfx_core::GpuWorkStage,
        ) -> Result<SubmissionId> {
            // The DIRECT queue serializes upload, compute and graphics. A
            // Signal after those commands is an actual native GPU completion
            // point, not a CPU-side submit timestamp.
            let fence_value = self.signal_frame()?;
            self.check_device_removed("DX12 ordered queue checkpoint")?;
            Ok(self.submissions.insert(Dx12Submission {
                fence_value,
                queue: Dx12SubmissionQueue::Primary,
                ready_wake: None,
            }))
        }

        fn wait_queue_idle(&mut self) -> Result<()> {
            self.wait_for_gpu()
        }

        fn async_capabilities(&self) -> gfx_core::AsyncCapabilities {
            gfx_core::AsyncCapabilities {
                threading_mode: ThreadingMode::MultiThreadDeviceProxy,
                async_submission: true,
                async_wait: true,
                async_presentation: true,
            }
        }

        fn submit_deferred(&mut self, encoder: CommandEncoderId) -> Result<SubmissionId> {
            Self::submit_deferred(self, encoder)
        }

        fn poll_submission(&mut self, submission: SubmissionId) -> Result<SubmissionStatus> {
            Self::poll_submission(self, submission)
        }

        fn request_submission_ready(
            &mut self,
            submission: SubmissionId,
            callback: Box<dyn FnOnce() + Send + 'static>,
        ) -> Result<bool> {
            let record = self.submissions.get(submission)?;
            if let Some(wake) = &record.ready_wake {
                wake.arm(callback);
                return Ok(true);
            }
            let fence = self.submission_fence(record.queue)?;
            let value = record.fence_value;
            // SAFETY: The live queue's fence is retained for this submission.
            if unsafe { fence.GetCompletedValue() } >= value {
                callback();
                return Ok(true);
            }
            let wake = SubmissionWake::register(fence, value, callback)?;
            self.submissions.get_mut(submission)?.ready_wake = Some(wake);
            Ok(true)
        }

        fn poll_submission_with_frame_timestamps(&mut self, submission: SubmissionId)
            -> Result<(SubmissionStatus, Option<FrameGpuTimestamps>)> {
            let native = self.submissions.get(submission)?;
            let key = (native.queue == Dx12SubmissionQueue::Primary).then_some(native.fence_value);
            let status = Self::poll_submission(self, submission)?;
            if status != SubmissionStatus::Complete {
                return Ok((status, None));
            }
            let Some(key) = key else { return Ok((status, None)); };
            let sample = self.completed_frame_probes.iter().position(|(id, _)| *id == key)
                .and_then(|index| self.completed_frame_probes.remove(index)).map(|(_, sample)| sample);
            Ok((status, sample))
        }

        fn wait_submission(&mut self, submission: SubmissionId) -> Result<()> {
            Self::wait_submission(self, submission)
        }
    }

    impl PresentationDevice for Dx12Device {
        fn exact_offscreen_region_clear_supported(&self) -> bool { true }

        fn presentation_feedback(&self, swapchain: SwapchainId) -> Option<gfx_core::PresentationFeedback> {
            let chain = self.swapchains.get(swapchain).ok()?;
            let mut stats = windows::Win32::Graphics::Dxgi::DXGI_FRAME_STATISTICS::default();
            // SAFETY: the swapchain is live and stats is writable native storage.
            unsafe { chain.swapchain.GetFrameStatistics(&mut stats) }.ok()?;
            Some(gfx_core::PresentationFeedback::Dxgi {
                present_count: stats.PresentCount,
                present_refresh_count: stats.PresentRefreshCount,
                sync_refresh_count: stats.SyncRefreshCount,
                sync_qpc_ticks: stats.SyncQPCTime,
            })
        }

        fn ordered_mixed_graphics_compute_supported(&self) -> bool {
            // Both normal graphics encoders and resource-set compute dispatch
            // use the owning direct queue and transition native resource states.
            // Mixed work must not take the independent sidecar graphics queue.
            true
        }

        fn set_frame_latency_limit(&mut self, swapchain: SwapchainId, requested: u32) -> Result<Option<u32>> {
            let chain = self.swapchains.get(swapchain)?;
            if chain.frame_latency_waitable.is_none() {
                return Ok(None);
            }
            let limit = requested.clamp(1, chain.image_count.saturating_sub(1).max(1));
            let native = &chain.swapchain;
            let current = unsafe { native.GetMaximumFrameLatency() }
                .map_err(|error| Error::Backend(error.to_string()))?;
            if current != limit {
                unsafe { native.SetMaximumFrameLatency(limit) }
                    .map_err(|error| Error::Backend(error.to_string()))?;
            }
            Ok(Some(limit))
        }

        fn request_frame_ready(
            &mut self,
            swapchain: SwapchainId,
            callback: Box<dyn FnOnce() + Send + 'static>,
        ) -> Result<bool> {
            let record = self.swapchains.get_mut(swapchain)?;
            let Some(handle) = record.frame_latency_waitable else {
                return Ok(false);
            };
            record.frame_pacing.arm(handle, callback)?;
            Ok(true)
        }

        fn surface_capabilities(&self, swapchain: SwapchainId) -> gfx_core::SurfaceCapabilities {
            self.swapchains.get(swapchain).map_or_else(
                |_| Default::default(),
                |swapchain| gfx_core::SurfaceCapabilities {
                    partial_presentation: swapchain.partial_presentation,
                    frame_ready_notification: swapchain.frame_latency_waitable.is_some(),
                },
            )
        }

        fn poll_present_readiness(&mut self, swapchain: SwapchainId) -> Result<bool> {
            self.swapchain_frame_ready(swapchain)
        }

        fn reset_present_readiness(&mut self, swapchain: SwapchainId) -> Result<bool> {
            let record = self.swapchains.get_mut(swapchain)?;
            if record.frame_latency_waitable.is_none() {
                return Ok(false);
            }
            record.frame_pacing.force_ready();
            Ok(true)
        }

        fn set_content_stretch(
            &mut self,
            swapchain: SwapchainId,
            scale: Option<[f32; 2]>,
        ) -> Result<()> {
            let record = self.swapchains.get_mut(swapchain)?;
            let Some(composition) = record.composition.as_mut() else {
                return Ok(());
            };
            let [scale_x, scale_y] = scale.unwrap_or([1.0, 1.0]);
            if composition.scale == [scale_x, scale_y] {
                return Ok(());
            }
            let matrix = Matrix3x2 {
                M11: scale_x,
                M12: 0.0,
                M21: 0.0,
                M22: scale_y,
                M31: 0.0,
                M32: 0.0,
            };
            // SAFETY: The composition device, visual, and transform are live members
            // of the swapchain record and outlive this call.
            unsafe {
                composition
                    .transform
                    .SetMatrix(&raw const matrix)
                    .map_err(|error| Error::Backend(error.to_string()))?;
                composition
                    .visual
                    .SetTransform(&composition.transform)
                    .map_err(|error| Error::Backend(error.to_string()))?;
                Self::commit_composition(composition)?;
            }
            composition.scale = [scale_x, scale_y];
            Ok(())
        }

        fn render_and_present(
            &mut self,
            frame: &PresentFrameDescriptor<'_>,
        ) -> Result<Option<gfx_core::PresentedFrame>> {
            let LoadOp::Clear(clear_color) = frame.color_load_op else {
                return Err(Error::Unavailable(
                    "DX12 swapchain LoadOp::Load is not implemented".to_string(),
                ));
            };
            let (submission, timings) = self.record_and_present_timed(
                frame.swapchain,
                frame.render_pass,
                frame.commands,
                clear_color,
                frame.depth_attachment,
                frame.present_region,
            )?;
            Ok(Some(gfx_core::PresentedFrame {
                submission: Some(submission),
                timings: Some(timings),
            }))
        }

        fn indirect_draw_count_limit(&self) -> Option<u32> {
            Some(u32::MAX)
        }

        fn render_to_texture_counted(
            &mut self, pass: &RenderPassCommands<'_>, counts: &[gfx_core::IndirectCountBinding],
        ) -> Result<()> {
            self.render_to_texture_counted_profiled(pass, counts, None)
        }

        fn render_to_texture_counted_profiled(
            &mut self, pass: &RenderPassCommands<'_>, counts: &[gfx_core::IndirectCountBinding],
            tag: Option<gfx_core::GpuTimestampTag>,
        ) -> Result<()> {
            self.render_to_textures_counted_profiled(
                std::slice::from_ref(pass), std::slice::from_ref(&counts), std::slice::from_ref(&tag),
            ).map(|_| ())
        }

        fn render_to_textures_counted_profiled(
            &mut self, passes: &[RenderPassCommands<'_>], counts: &[&[gfx_core::IndirectCountBinding]],
            tags: &[Option<gfx_core::GpuTimestampTag>],
        ) -> Result<Option<SubmissionId>> {
            if passes.len() != counts.len() || passes.len() != tags.len() {
                return Err(Error::InvalidInput("DX12 counted pass metadata length mismatch".into()));
            }
            for (pass, &table) in passes.iter().zip(counts) {
                let mut previous = None;
                for &count in table {
                    if previous.is_some_and(|index| index >= count.command_index) {
                        return Err(Error::InvalidInput("DX12 count bindings must be strictly ordered".into()));
                    }
                    previous = Some(count.command_index);
                    let (arguments, offset) = match pass.commands.get(count.command_index) {
                        Some(RenderCommand::DrawIndirect(draw)) => (draw.arguments, draw.offset),
                        Some(RenderCommand::DrawIndexedIndirect(draw)) => {
                            self.index_buffer_view(draw.index_buffer, 0, 1)?;
                            (draw.arguments, draw.offset)
                        }
                        _ => return Err(Error::InvalidInput("DX12 count binding requires an indirect draw".into())),
                    };
                    let args = self.buffers.get(arguments)?;
                    let counter = self.buffers.get(count.count_buffer)?;
                    if !args.desc.usage.contains(BufferUsage::INDIRECT) || !counter.desc.usage.contains(BufferUsage::INDIRECT) {
                        return Err(Error::InvalidInput("DX12 counted buffers require INDIRECT usage".into()));
                    }
                    count.validate_ranges(offset, args.desc.size, counter.desc.size, 32, u32::MAX)?;
                }
            }
            self.record_texture_passes(passes, Some(tags), false, counts, &[])
        }

        fn compact_draw_run_limit(&self) -> u32 { 65535 * 64 }

        fn render_to_textures_runs_profiled(
            &mut self, passes: &[RenderPassCommands<'_>],
            owners: &[Arc<[RenderCommand]>], supplied: &[Option<Arc<gfx_core::DrawRunPlan>>],
            tables: &[Option<BindGroupId>], tags: &[Option<gfx_core::GpuTimestampTag>],
        ) -> Result<Option<SubmissionId>> {
            if supplied.len() != passes.len() || passes.len() != owners.len() || passes.len() != tags.len()
                || (!tables.is_empty() && tables.len() != passes.len())
                || passes.iter().zip(owners).any(|(pass, owner)| !std::ptr::eq(pass.commands, owner.as_ref()))
            { return Err(Error::InvalidInput("DX12 representative stream metadata mismatch".into())); }
            if tables.iter().any(Option::is_some) {
                return Err(Error::Unavailable("DX12 pass-level sampled table unsupported".into()));
            }
            let limit = PresentationDevice::compact_draw_run_limit(self);
            if supplied.iter().zip(owners).any(|(plan, owner)| plan.as_ref().is_some_and(|plan|
                !plan.matches_backend(owner, limit, BackendKind::Dx12)))
            { return Err(Error::InvalidInput("DX12 representative stream identity or limit mismatch".into())); }
            if supplied.iter().all(Option::is_none) {
                return self.render_to_textures_owned_profiled(passes, owners, tables, tags);
            }
            let plans = owners.iter().zip(supplied).map(|(owner, supplied)| {
                supplied.clone().unwrap_or_else(|| Arc::new(gfx_core::DrawRunPlan::new_packed(owner, u32::MAX)))
            }).collect::<Vec<_>>();
            self.record_texture_passes(passes, Some(tags), false, &[], &plans)
        }

        fn render_to_textures_owned_profiled(
            &mut self, passes: &[RenderPassCommands<'_>],
            owners: &[Arc<[RenderCommand]>], tables: &[Option<BindGroupId>],
            tags: &[Option<gfx_core::GpuTimestampTag>],
        ) -> Result<Option<SubmissionId>> {
            if passes.len() != owners.len() || passes.len() != tags.len()
                || (!tables.is_empty() && tables.len() != passes.len())
                || passes.iter().zip(owners).any(|(pass, owner)| !std::ptr::eq(pass.commands, owner.as_ref()))
            { return Err(Error::InvalidInput("DX12 owned draw stream metadata mismatch".into())); }
            if tables.iter().any(Option::is_some) {
                return Err(Error::Unavailable("DX12 pass-level sampled table unsupported".into()));
            }
            self.draw_run_plans.retain(|plan| plan.is_live());
            let mut plans = Vec::with_capacity(owners.len());
            for owner in owners {
                if let Some(index) = self.draw_run_plans.iter().position(|plan| plan.matches_packed(owner, u32::MAX)) {
                    let plan = self.draw_run_plans.remove(index);
                    plans.push(Arc::clone(&plan));
                    self.draw_run_plans.push(plan);
                } else {
                    let plan = Arc::new(gfx_core::DrawRunPlan::new_packed(owner, u32::MAX));
                    plans.push(Arc::clone(&plan));
                    if self.draw_run_plans.len() >= 32 { self.draw_run_plans.remove(0); }
                    self.draw_run_plans.push(plan);
                }
            }
            self.record_texture_passes(passes, Some(tags), false, &[], &plans)
        }

        fn render_to_texture(&mut self, pass: &RenderPassCommands<'_>) -> Result<()> {
            self.record_texture_passes(std::slice::from_ref(pass), None, false, &[], &[])
                .map(|_| ())
        }

        fn render_to_textures(
            &mut self,
            passes: &[RenderPassCommands<'_>],
        ) -> Result<Option<SubmissionId>> {
            self.record_texture_passes(passes, None, false, &[], &[])
        }

        fn render_to_textures_on_queue(
            &mut self,
            passes: &[RenderPassCommands<'_>],
            tags: &[Option<gfx_core::GpuTimestampTag>],
            _queue: gfx_core::OffscreenQueuePreference,
        ) -> Result<Option<SubmissionId>> {
            self.record_texture_passes(passes, Some(tags), false, &[], &[])
        }

        fn independent_graphics_queue_available(&self) -> bool {
            self.sidecar_queue.is_some() && self.sidecar_fence.is_some()
        }

        fn render_to_textures_independent(
            &mut self,
            passes: &[RenderPassCommands<'_>],
            tags: &[Option<gfx_core::GpuTimestampTag>],
            _queue: gfx_core::OffscreenQueuePreference,
        ) -> Result<Option<SubmissionId>> {
            self.record_texture_passes(
                passes,
                Some(tags),
                self.independent_graphics_queue_available(),
                &[],
                &[],
            )
        }
    }

    impl DiagnosticsDevice for Dx12Device {
        fn resource_stats(&self) -> ResourceStats {
            Self::resource_stats(self)
        }

        fn memory_architecture(&self) -> Result<gfx_core::MemoryArchitecture> {
            use windows::Win32::Graphics::Direct3D12::{
                D3D12_FEATURE_ARCHITECTURE, D3D12_FEATURE_DATA_ARCHITECTURE,
            };
            let mut architecture = D3D12_FEATURE_DATA_ARCHITECTURE::default();
            // SAFETY: Node zero belongs to this live device; the output struct matches the feature
            // and size.
            unsafe {
                self.device.CheckFeatureSupport(
                    D3D12_FEATURE_ARCHITECTURE,
                    (&raw mut architecture).cast(),
                    std::mem::size_of_val(&architecture) as u32,
                )
            }
            .map_err(|error| Error::Backend(error.to_string()))?;
            Ok(if architecture.UMA.as_bool() {
                gfx_core::MemoryArchitecture::Unified
            } else {
                gfx_core::MemoryArchitecture::Discrete
            })
        }

        fn memory_budget(&self) -> Result<Option<DeviceMemoryBudget>> {
            let Ok(adapter) = self
                ._adapter
                .cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter3>()
            else {
                return Ok(None);
            };
            let query = |segment| {
                let mut info =
                    windows::Win32::Graphics::Dxgi::DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                // SAFETY: the selected adapter is live; this query does not wait on a fence.
                unsafe { adapter.QueryVideoMemoryInfo(0, segment, &mut info) }
                    .map_err(|error| Error::Backend(error.to_string()))?;
                Ok::<_, Error>(MemoryBudget {
                    usage_bytes: info.CurrentUsage,
                    budget_bytes: info.Budget,
                })
            };
            Ok(Some(DeviceMemoryBudget {
                local: Some(query(
                    windows::Win32::Graphics::Dxgi::DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
                )?),
                non_local: Some(query(
                    windows::Win32::Graphics::Dxgi::DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
                )?),
            }))
        }

        fn frame_gpu_timestamps_supported(&self) -> bool {
            self.timestamp_frequency.is_some()
        }

        fn last_frame_gpu_timestamps(&mut self) -> Result<Option<gfx_core::FrameGpuTimestamps>> {
            self.poll_cleanup();
            Ok(self.last_frame_gpu_timestamps)
        }
    }

    impl TextureTransferDevice for Dx12Device {
        fn supports_transfer_timestamps(&self) -> bool {
            self.timestamp_frequency.is_some()
        }

        fn wait_texture_transfers(&mut self) -> Result<()> {
            self.wait_for_pending_work()
        }

        fn last_texture_transfer_time(&self) -> Option<Duration> {
            self.last_texture_transfer_time
        }

        fn read_texture(&mut self, texture: TextureId) -> Result<TextureReadback> {
            self.read_texture_pixels(texture)
        }
    }

    impl Drop for FenceEvent {
        fn drop(&mut self) {
            // SAFETY: The event handle is owned by this wrapper and may be closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    /// Compiles HLSL source to Direct3D shader bytecode for one entry point.
    ///
    /// The returned bytes are a `vs_5_1`/`ps_5_1` DXBC blob: they are tied to the
    /// shader stage and entry point that produced them, but not to a device, a
    /// swapchain, or a process. A caller may therefore compile once and reuse the
    /// blob for any number of devices, windows, or runs, which is how build
    /// scripts embed precompiled DX12 shaders.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidInput`] when `entry_point` contains a NUL byte,
    /// and [`Error::Shader`] when `D3DCompile` rejects the source.
    #[cfg(feature = "shader-compiler")]
    pub fn compile_hlsl_to_dx_bytecode(
        source: &str,
        entry_point: &str,
        stage: ShaderStage,
    ) -> Result<Vec<u8>> {
        let target = match stage {
            ShaderStage::Vertex => b"vs_5_1\0",
            ShaderStage::Fragment => b"ps_5_1\0",
            ShaderStage::Compute => b"cs_5_1\0",
        };
        let entry_point = std::ffi::CString::new(entry_point)
            .map_err(|error| Error::InvalidInput(error.to_string()))?;
        let mut bytecode = None;
        let mut errors = None;
        // SAFETY: Source, entry point, and target pointers remain valid for the call duration.
        unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                PCSTR::null(),
                None,
                None,
                PCSTR(entry_point.as_ptr().cast()),
                PCSTR(target.as_ptr()),
                0,
                0,
                &raw mut bytecode,
                Some(&raw mut errors),
            )
        }
        .map_err(|error| Error::Shader(error.to_string()))?;
        let bytecode = bytecode.ok_or_else(|| {
            Error::Shader("D3DCompile did not return shader bytecode".to_string())
        })?;
        // SAFETY: D3DCompile returned a valid blob; the pointer and size are read-only here.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                bytecode.GetBufferPointer().cast::<u8>(),
                bytecode.GetBufferSize(),
            )
        };
        Ok(bytes.to_vec())
    }

    fn create_root_signature(
        device: &ID3D12Device,
        layouts: &[BindGroupLayoutDescriptor],
    ) -> Result<ID3D12RootSignature> {
        // Naga's HLSL backend lowers every sampler to one shared sampler heap plus a per-resource-set
        // sampler-index buffer. A layout may bind several samplers (for example the material sampler
        // and the environment sampler), so emit exactly one SAMPLER range and one sampler-index SRV
        // range per resource-set group instead of one pair per sampler binding.
        let mut ranges = Vec::new();
        let mut parameters = Vec::new();
        for (group_index, layout) in layouts.iter().enumerate() {
            let sampler_index_register = sampler_index_buffer_register(group_index)?;
            let mut sampler_emitted = false;
            for entry in &layout.entries {
                if entry.binding_type == BindingType::Sampler {
                    if sampler_emitted {
                        continue;
                    }
                    sampler_emitted = true;
                    ranges.push(D3D12_DESCRIPTOR_RANGE {
                        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
                        NumDescriptors: NAGA_HLSL_SAMPLER_HEAP_SIZE,
                        BaseShaderRegister: 0,
                        RegisterSpace: 0,
                        OffsetInDescriptorsFromTableStart: 0,
                    });
                    parameters.push((ranges.len() - 1, shader_stages_to_dx12(entry.stages)));
                    ranges.push(D3D12_DESCRIPTOR_RANGE {
                        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                        NumDescriptors: 1,
                        BaseShaderRegister: sampler_index_register,
                        RegisterSpace: NAGA_HLSL_SAMPLER_INDEX_SPACE,
                        OffsetInDescriptorsFromTableStart: 0,
                    });
                    parameters.push((ranges.len() - 1, shader_stages_to_dx12(entry.stages)));
                    continue;
                }
                let range_type = match entry.binding_type {
                    BindingType::UniformBuffer => D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
                    BindingType::StorageBuffer | BindingType::SampledTexture => {
                        D3D12_DESCRIPTOR_RANGE_TYPE_SRV
                    }
                    BindingType::StorageBufferReadWrite => D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                    BindingType::StorageTexture { .. } => D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                    BindingType::Sampler => unreachable!("sampler handled above"),
                };
                ranges.push(D3D12_DESCRIPTOR_RANGE {
                    RangeType: range_type,
                    NumDescriptors: 1,
                    BaseShaderRegister: entry.binding,
                    RegisterSpace: PHASE1_RESOURCE_SET_SPACE,
                    OffsetInDescriptorsFromTableStart: 0,
                });
                parameters.push((ranges.len() - 1, shader_stages_to_dx12(entry.stages)));
            }
        }
        let mut root_parameters = Vec::with_capacity(parameters.len().saturating_add(1));
        for (range_index, visibility) in parameters {
            root_parameters.push(D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable:
                        windows::Win32::Graphics::Direct3D12::D3D12_ROOT_DESCRIPTOR_TABLE {
                            NumDescriptorRanges: 1,
                            pDescriptorRanges: &raw const ranges[range_index],
                        },
                },
                ShaderVisibility: visibility,
            });
        }
        root_parameters.push(draw_step_constants_parameter());
        serialize_root_signature(device, &root_parameters)
    }
    fn sampler_index_buffer_register(group_index: usize) -> Result<u32> {
        u32::try_from(group_index).map_err(|error| {
            Error::InvalidInput(format!("bind group group index overflow: {error}"))
        })
    }

    fn draw_step_constants_root_index(layouts: &[BindGroupLayoutDescriptor]) -> Result<u32> {
        let mut root_index = 0_u32;
        for layout in layouts {
            let mut sampler_emitted = false;
            for entry in &layout.entries {
                if entry.binding_type == BindingType::Sampler {
                    if sampler_emitted {
                        continue;
                    }
                    sampler_emitted = true;
                    root_index = root_index.checked_add(2).ok_or_else(|| {
                        Error::InvalidInput("root parameter index overflow".to_string())
                    })?;
                    continue;
                }
                root_index = root_index.checked_add(1).ok_or_else(|| {
                    Error::InvalidInput("root parameter index overflow".to_string())
                })?;
            }
        }
        Ok(root_index)
    }

    fn draw_step_constants_parameter() -> D3D12_ROOT_PARAMETER {
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: NAGA_HLSL_SPECIAL_CONSTANTS_REGISTER,
                    RegisterSpace: NAGA_HLSL_SPECIAL_CONSTANTS_SPACE,
                    Num32BitValues: 3,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        }
    }

    fn serialize_root_signature(
        device: &ID3D12Device,
        parameters: &[D3D12_ROOT_PARAMETER],
    ) -> Result<ID3D12RootSignature> {
        let root_signature_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: u32::try_from(parameters.len()).map_err(|error| {
                Error::InvalidInput(format!("root parameter count overflow: {error}"))
            })?,
            pParameters: parameters.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        let mut root_signature_blob = None;
        let mut error_blob = None;
        // SAFETY: Root signature descriptor references live parameter and range arrays.
        match unsafe {
            D3D12SerializeRootSignature(
                &raw const root_signature_desc,
                D3D_ROOT_SIGNATURE_VERSION_1,
                &raw mut root_signature_blob,
                Some(&raw mut error_blob),
            )
        } {
            Ok(()) => {
                let blob = root_signature_blob.ok_or_else(|| {
                    Error::Backend("D3D12SerializeRootSignature returned no blob".to_string())
                })?;
                // SAFETY: Blob pointer and size are valid for the duration of this read-only view.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    )
                };
                // SAFETY: Serialized root signature bytes are produced by D3D12 itself.
                unsafe { device.CreateRootSignature(0, bytes) }.map_err(|error| {
                    Error::Backend(format!("ID3D12Device::CreateRootSignature failed: {error}"))
                })
            }
            Err(error) => {
                let message = error_blob
                    .as_ref()
                    .map_or_else(|| error.to_string(), blob_message);
                Err(Error::Backend(format!(
                    "D3D12SerializeRootSignature failed: {message}"
                )))
            }
        }
    }

    fn shader_stages_to_dx12(_stages: ShaderStages) -> D3D12_SHADER_VISIBILITY {
        D3D12_SHADER_VISIBILITY_ALL
    }

    fn composite_alpha_to_dxgi(alpha_mode: CompositeAlphaMode) -> DXGI_ALPHA_MODE {
        match alpha_mode {
            CompositeAlphaMode::Auto => DXGI_ALPHA_MODE_UNSPECIFIED,
            CompositeAlphaMode::Opaque => DXGI_ALPHA_MODE_IGNORE,
            CompositeAlphaMode::Premultiplied => DXGI_ALPHA_MODE_PREMULTIPLIED,
            CompositeAlphaMode::Postmultiplied => DXGI_ALPHA_MODE_STRAIGHT,
            CompositeAlphaMode::Inherit => DXGI_ALPHA_MODE_UNSPECIFIED,
        }
    }

    fn enable_debug_layer() {
        #[cfg(debug_assertions)]
        {
            if !recording::debug_layer_enabled(
                std::env::var("GFX_DX12_DEBUG_LAYER").ok().as_deref(),
                true,
            ) {
                return;
            }
            let mut debug = None;
            // SAFETY: D3D12 initializes the output interface on success.
            if unsafe { D3D12GetDebugInterface::<ID3D12Debug>(&raw mut debug) }.is_ok()
                && let Some(debug) = debug
            {
                // SAFETY: The debug interface is valid and may be enabled before device creation.
                unsafe {
                    debug.EnableDebugLayer();
                }
            }
        }
    }

    fn clear_d3d12_messages(device: &ID3D12Device) {
        if let Ok(info_queue) = device.cast::<ID3D12InfoQueue>() {
            // SAFETY: Info queue belongs to the live device.
            unsafe {
                info_queue.ClearStoredMessages();
            }
        }
    }

    fn d3d12_messages(device: &ID3D12Device) -> String {
        let Ok(info_queue) = device.cast::<ID3D12InfoQueue>() else {
            return String::new();
        };
        // SAFETY: Info queue belongs to the live device.
        let count = unsafe { info_queue.GetNumStoredMessages() };
        if count == 0 {
            return String::new();
        }
        let start = count.saturating_sub(8);
        let mut messages = Vec::new();
        for index in start..count {
            if let Some(message) = d3d12_message(&info_queue, index) {
                messages.push(message);
            }
        }
        messages.join(" | ")
    }

    fn d3d12_message(info_queue: &ID3D12InfoQueue, index: u64) -> Option<String> {
        let mut byte_length = 0;
        // SAFETY: A null message pointer asks D3D12 for the required size.
        unsafe { info_queue.GetMessage(index, None, &raw mut byte_length) }.ok()?;
        if byte_length == 0 {
            return None;
        }
        let word_count = byte_length.div_ceil(std::mem::size_of::<usize>());
        let mut storage = vec![0usize; word_count];
        let message_pointer = storage.as_mut_ptr().cast::<D3D12_MESSAGE>();
        // SAFETY: Storage is aligned and large enough for the returned message bytes.
        unsafe { info_queue.GetMessage(index, Some(message_pointer), &raw mut byte_length) }
            .ok()?;
        // SAFETY: D3D12 wrote a valid D3D12_MESSAGE structure into message_pointer.
        let message = unsafe { &*message_pointer };
        // SAFETY: Description pointer/length are part of the returned message blob.
        let bytes = unsafe {
            std::slice::from_raw_parts(message.pDescription, message.DescriptionByteLength)
        };
        let description = str::from_utf8(bytes).map_or_else(
            |_| String::new(),
            |text| text.trim_end_matches('\0').to_string(),
        );
        Some(format!(
            "severity={:?} id={:?}: {description}",
            message.Severity, message.ID
        ))
    }

    fn create_buffer_resource(
        device: &ID3D12Device,
        desc: &BufferDescriptor,
    ) -> Result<ID3D12Resource> {
        if desc.usage.contains(BufferUsage::STORAGE_WRITE)
            && desc.memory_location != MemoryLocation::GpuOnly
        {
            return Err(Error::InvalidInput(
                "DX12 writable storage requires GPU-only memory".into(),
            ));
        }
        let heap_type = match desc.memory_location {
            MemoryLocation::CpuToGpu => D3D12_HEAP_TYPE_UPLOAD,
            MemoryLocation::GpuToCpu => D3D12_HEAP_TYPE_READBACK,
            MemoryLocation::GpuOnly => D3D12_HEAP_TYPE_DEFAULT,
        };
        let heap_properties = D3D12_HEAP_PROPERTIES {
            Type: heap_type,
            ..Default::default()
        };
        let resource_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: align_to(desc.size, 256),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if desc.usage.contains(BufferUsage::STORAGE_WRITE) {
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
        };
        let initial_state = initial_buffer_state(desc);
        let mut resource = None;
        // SAFETY: Device, heap properties, and resource desc are valid for committed resource creation.
        unsafe {
            device.CreateCommittedResource(
                &raw const heap_properties,
                D3D12_HEAP_FLAG_NONE,
                &raw const resource_desc,
                initial_state,
                None,
                &raw mut resource,
            )
        }
        .map_err(|error| Error::Backend(error.to_string()))?;
        resource
            .ok_or_else(|| Error::Backend("CreateCommittedResource returned no buffer".to_string()))
    }

    fn create_texture_resource(
        device: &ID3D12Device,
        desc: &TextureDescriptor,
    ) -> Result<ID3D12Resource> {
        let heap_properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut resource_flags = D3D12_RESOURCE_FLAG_NONE;
        if desc.usage.contains(TextureUsage::COLOR_ATTACHMENT) {
            resource_flags |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        }
        if desc.usage.contains(TextureUsage::DEPTH_ATTACHMENT) {
            resource_flags |= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        }
        if desc.usage.contains(TextureUsage::STORAGE) {
            resource_flags |=
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        }
        let resource_desc = D3D12_RESOURCE_DESC {
            Dimension: if matches!(desc.dimension, TextureDimension::D3 { .. }) {
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D
            } else {
                D3D12_RESOURCE_DIMENSION_TEXTURE2D
            },
            Alignment: 0,
            Width: u64::from(desc.size.width()),
            Height: desc.size.height(),
            DepthOrArraySize: u16::try_from(
                desc.dimension.layers().max(desc.dimension.mip_depth(0)),
            )
            .map_err(|_| {
                Error::InvalidInput("D3D12 texture Z extent/array layers exceeds u16".into())
            })?,
            MipLevels: u16::try_from(desc.mip_level_count).map_err(|error| {
                Error::InvalidInput(format!("texture mip level count overflow: {error}"))
            })?,
            // Depth maps are sampled through typed views (R32_FLOAT for the SRV,
            // D32_FLOAT for the DSV), so the resource itself stays typeless.
            Format: if desc.format == Format::Depth32Float
                && desc.usage.contains(TextureUsage::SAMPLED)
            {
                DXGI_FORMAT_R32_TYPELESS
            } else {
                format_to_dxgi(desc.format)
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: desc.sample_count,
                Quality: dx12_msaa_quality(desc.sample_count),
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: resource_flags,
        };
        let mut resource = None;
        // SAFETY: Device, heap properties, and texture desc are valid for committed resource creation.
        unsafe {
            device.CreateCommittedResource(
                &raw const heap_properties,
                D3D12_HEAP_FLAG_NONE,
                &raw const resource_desc,
                initial_texture_state(desc),
                None,
                &raw mut resource,
            )
        }
        .map_err(|error| Error::Backend(error.to_string()))?;
        resource.ok_or_else(|| {
            Error::Backend("CreateCommittedResource returned no texture".to_string())
        })
    }

    // D3D12 requires the resource and the graphics PSO to agree on both
    // sample count and quality. Keep the policy in one native helper.
    fn dx12_msaa_quality(sample_count: u32) -> u32 {
        if sample_count == 4 {
            windows::Win32::Graphics::Dxgi::Common::DXGI_STANDARD_MULTISAMPLE_QUALITY_PATTERN
        } else {
            0
        }
    }

    fn dx12_multisample_capabilities(device: &ID3D12Device) -> gfx_core::MultisampleCapabilities {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
        // A multisampled pass needs its color *and* depth attachments at one sample count, so
        // the reported maximum is the intersection across the formats the stack actually uses.
        let mut max_sample_count = u32::MAX;
        for format in [
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_D32_FLOAT,
        ] {
            let mut format_max = 1;
            for sample_count in [1, 2, 4, 8, 16, 32, 64] {
                let mut levels = D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS {
                    Format: format,
                    SampleCount: sample_count,
                    Flags: D3D12_MULTISAMPLE_QUALITY_LEVEL_FLAGS::default(),
                    ..Default::default()
                };
                // SAFETY: The descriptor matches the feature struct and node zero is valid.
                let ok = unsafe {
                    device.CheckFeatureSupport(
                        D3D12_FEATURE_MULTISAMPLE_QUALITY_LEVELS,
                        (&raw mut levels).cast(),
                        std::mem::size_of_val(&levels) as u32,
                    )
                }
                .is_ok();
                if ok && levels.NumQualityLevels > 0 {
                    format_max = sample_count;
                } else {
                    break;
                }
            }
            max_sample_count = max_sample_count.min(format_max);
        }
        gfx_core::MultisampleCapabilities {
            max_sample_count: max_sample_count.max(1),
            stencil_supported: true,
        }
    }

    /// Resource state a buffer starts in for its memory placement.
    ///
    /// Upload-heap buffers are CPU writable and readable by the GPU immediately. Buffers that
    /// live in device-local or readback memory start as a copy destination, because the only way
    /// to fill them is a copy from an upload page.
    fn initial_buffer_state(desc: &BufferDescriptor) -> D3D12_RESOURCE_STATES {
        match desc.memory_location {
            MemoryLocation::CpuToGpu => D3D12_RESOURCE_STATE_GENERIC_READ,
            // Immutable shader inputs may be populated on COPY. Promotion
            // from COMMON and decay at the join allow a later DIRECT read.
            MemoryLocation::GpuOnly if desc.usage == (BufferUsage::STORAGE | BufferUsage::COPY_DST) =>
                D3D12_RESOURCE_STATE_COMMON,
            MemoryLocation::GpuToCpu | MemoryLocation::GpuOnly => D3D12_RESOURCE_STATE_COPY_DEST,
        }
    }

    fn initial_texture_state(desc: &TextureDescriptor) -> D3D12_RESOURCE_STATES {
        if matches!(desc.dimension, TextureDimension::D2Array { .. })
            && desc.usage == (TextureUsage::SAMPLED | TextureUsage::COPY_DST)
        {
            D3D12_RESOURCE_STATE_COMMON
        } else if desc.usage.contains(TextureUsage::DEPTH_ATTACHMENT) {
            D3D12_RESOURCE_STATE_DEPTH_WRITE
        } else {
            D3D12_RESOURCE_STATE_COPY_DEST
        }
    }

    /// One buffer-to-buffer copy performed through a temporary command list.
    struct BufferRegionCopy<'a> {
        source: &'a ID3D12Resource,
        source_state: D3D12_RESOURCE_STATES,
        source_offset: u64,
        destination: &'a ID3D12Resource,
        destination_state: D3D12_RESOURCE_STATES,
        /// State the destination is left in.
        ///
        /// Readback-heap buffers must stay a copy destination: D3D12 rejects an explicit
        /// transition away from `COPY_DEST` for them.
        destination_final_state: D3D12_RESOURCE_STATES,
        destination_offset: u64,
        len: u64,
    }

    fn upload_textures_2d(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        copies: &[Dx12TextureCopyOwned],
        recycled: Option<Dx12UploadCommands>,
        timestamps_enabled: bool,
    ) -> Result<Option<Dx12SubmittedCommandList>> {
        if copies.is_empty() {
            return Ok(None);
        }
        for copy in copies {
            validate_dx12_texture_copy(copy.upload_offset, copy.row_pitch)?;
        }
        let commands = match recycled {
            Some(commands) => {
                // SAFETY: Pooled objects only re-enter circulation after their
                // previous submission's fence completed, so Reset is safe here.
                unsafe { commands.allocator.Reset() }
                    .map_err(|error| Error::Backend(error.to_string()))?;
                // SAFETY: The pooled command list was closed after its previous
                // submission; Reset reopens it against the reset allocator.
                unsafe {
                    commands
                        .graphics_command_list
                        .Reset(&commands.allocator, None)
                }
                .map_err(|error| Error::Backend(error.to_string()))?;
                commands
            }
            None => create_dx12_upload_commands(device, timestamps_enabled)?,
        };
        let command_list = &commands.graphics_command_list;
        if let Some(timestamps) = &commands.timestamps {
            // SAFETY: The command list is recording and query slot zero is valid.
            unsafe { command_list.EndQuery(&timestamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0) };
        }
        record_dx12_texture_copies(command_list, copies);
        if let Some(timestamps) = &commands.timestamps {
            // SAFETY: Both timestamp slots and the 16-byte readback range are valid.
            unsafe {
                command_list.EndQuery(&timestamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                command_list.ResolveQueryData(
                    &timestamps.heap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    2,
                    &timestamps.readback,
                    0,
                );
            }
        }
        // SAFETY: Command list was opened by create_command_list and is ready to close.
        unsafe { command_list.Close() }.map_err(|error| Error::Backend(error.to_string()))?;
        let executable: ID3D12CommandList = commands
            .graphics_command_list
            .cast()
            .map_err(|error| Error::Backend(error.to_string()))?;
        // SAFETY: Command list is closed and ready to execute.
        unsafe {
            queue.ExecuteCommandLists(&[Some(executable.clone())]);
        }
        Ok(Some(Dx12SubmittedCommandList {
            commands,
            _command_list: executable,
            gpu_work_tag: None,
        }))
    }

    fn record_dx12_texture_copies(
        command_list: &ID3D12GraphicsCommandList,
        copies: &[Dx12TextureCopyOwned],
    ) {
        let mut transitioned_textures = Vec::new();
        for copy in copies {
            if !transitioned_textures.contains(&copy.texture_id) {
                if copy.old_state != D3D12_RESOURCE_STATE_COPY_DEST {
                    record_transition_barrier(
                        command_list,
                        &copy.texture,
                        copy.old_state,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    );
                }
                transitioned_textures.push(copy.texture_id);
            }
            record_texture_region(command_list, copy);
        }
        let mut restored_textures = Vec::new();
        for copy in copies {
            if restored_textures.contains(&copy.texture_id) {
                continue;
            }
            record_transition_barrier(
                command_list,
                &copy.texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            );
            restored_textures.push(copy.texture_id);
        }
    }

    fn record_texture_region(command_list: &ID3D12GraphicsCommandList, copy: &Dx12TextureCopyOwned) {
        let footprint =
            windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: copy.upload_offset,
                Footprint: windows::Win32::Graphics::Direct3D12::D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format_to_dxgi(copy.format),
                    Width: copy.desc.size.width(),
                    Height: copy.desc.size.height(),
                    Depth: 1,
                    RowPitch: copy.row_pitch,
                },
            };
        let mut source = D3D12_TEXTURE_COPY_LOCATION {
            pResource: core::mem::ManuallyDrop::new(Some(copy.upload.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let mut destination = D3D12_TEXTURE_COPY_LOCATION {
            pResource: core::mem::ManuallyDrop::new(Some(copy.texture.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: copy.subresource_index,
            },
        };
        // SAFETY: Command list is open and copy locations reference live resources.
        unsafe {
            command_list.CopyTextureRegion(
                &raw const destination,
                copy.desc.origin.x,
                copy.desc.origin.y,
                0,
                &raw const source,
                None,
            );
        }
        release_texture_copy_location_resource(&mut source);
        release_texture_copy_location_resource(&mut destination);
    }

    fn create_dx12_upload_commands(
        device: &ID3D12Device,
        timestamps_enabled: bool,
    ) -> Result<Dx12UploadCommands> {
        let allocator = create_command_allocator(device)?;
        let graphics_command_list = create_command_list(device, &allocator)?;
        let timestamps = if timestamps_enabled {
            Some(create_dx12_timestamp_queries(
                device,
                "nova-gfx DX12 upload timestamps",
            )?)
        } else {
            None
        };
        Ok(Dx12UploadCommands {
            allocator,
            graphics_command_list,
            timestamps,
        })
    }

    fn trace_queue_timeline() -> bool {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var("GFX_DX12_QUEUE_TIMELINE").as_deref() == Ok("1"))
    }

    // Emit raw calibration pairs. Comparison uses QPC ticks, never a subtraction
    // between different queues' GPU clocks or a CPU fence-wait duration.
    fn trace_interval(kind: &str, queue: &ID3D12CommandQueue, start: u64, end: u64) {
        let (mut gpu, mut qpc) = (0u64, 0u64);
        // SAFETY: both outputs are writable for the duration of the call.
        unsafe {
            if let Ok(hz) = queue.GetTimestampFrequency()
                && queue.GetClockCalibration(&raw mut gpu, &raw mut qpc).is_ok()
            {
                eprintln!("gfx-dx12 timeline kind={kind} start={start} end={end} gpu={gpu} qpc={qpc} hz={hz}");
            }
        }
    }

    fn copy_timestamp_queries(device: &ID3D12Device) -> Option<Dx12TimestampQueries> {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_FEATURE_D3D12_OPTIONS3, D3D12_FEATURE_DATA_D3D12_OPTIONS3,
            D3D12_QUERY_HEAP_TYPE_COPY_QUEUE_TIMESTAMP,
        };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
        // SAFETY: the options struct and byte length match the queried feature.
        unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3,
                (&raw mut options).cast(), std::mem::size_of_val(&options) as u32)
        }.ok()?;
        if !options.CopyQueueTimestampQueriesSupported.as_bool() { return None; }
        timestamp_queries_for_heap(device, "DX12 COPY timestamps",
            D3D12_QUERY_HEAP_TYPE_COPY_QUEUE_TIMESTAMP).ok()
    }

    fn create_dx12_timestamp_queries(
        device: &ID3D12Device,
        label: &str,
    ) -> Result<Dx12TimestampQueries> {
        timestamp_queries_for_heap(device, label, D3D12_QUERY_HEAP_TYPE_TIMESTAMP)
    }

    fn timestamp_queries_for_heap(
        device: &ID3D12Device,
        label: &str,
        heap_type: windows::Win32::Graphics::Direct3D12::D3D12_QUERY_HEAP_TYPE,
    ) -> Result<Dx12TimestampQueries> {
        let query_desc = D3D12_QUERY_HEAP_DESC {
            Type: heap_type,
            Count: 2,
            NodeMask: 0,
        };
        let mut heap = None;
        // SAFETY: The descriptor and output slot are valid and the device is live.
        unsafe { device.CreateQueryHeap(&raw const query_desc, &raw mut heap) }
            .map_err(|error| Error::Backend(error.to_string()))?;
        let heap = heap.ok_or_else(|| {
            Error::Backend("DX12 timestamp query heap creation returned null".to_string())
        })?;
        let readback_desc = BufferDescriptor {
            label: Some(label.to_string()),
            size: 16,
            usage: BufferUsage::COPY_DST,
            memory_location: MemoryLocation::GpuToCpu,
        };
        let readback = create_buffer_resource(device, &readback_desc)?;
        Ok(Dx12TimestampQueries { heap, readback })
    }

    fn read_dx12_timestamp_ticks(readback: &ID3D12Resource) -> Result<(u64, u64)> {
        let mut mapped = ptr::null_mut();
        let read_range = D3D12_RANGE { Begin: 0, End: 16 };
        // SAFETY: The resource is a readback buffer containing two resolved u64 timestamps.
        unsafe { readback.Map(0, Some(&raw const read_range), Some(&raw mut mapped)) }
            .map_err(|error| Error::Backend(error.to_string()))?;
        let Some(mapped) = NonNull::new(mapped.cast::<u64>()) else {
            let written_range = D3D12_RANGE { Begin: 0, End: 0 };
            // SAFETY: Map succeeded above and must be balanced before returning.
            unsafe { readback.Unmap(0, Some(&raw const written_range)) };
            return Err(Error::Backend(
                "DX12 timestamp mapping returned a null pointer".to_string(),
            ));
        };
        // SAFETY: The mapped range contains two u64 values written by ResolveQueryData.
        let (start, end) = unsafe {
            (
                ptr::read_unaligned(mapped.as_ptr()),
                ptr::read_unaligned(mapped.as_ptr().add(1)),
            )
        };
        let written_range = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: The mapping was used for reads and is balanced once.
        unsafe { readback.Unmap(0, Some(&raw const written_range)) };
        Ok((start, end))
    }

    fn read_dx12_timestamps(readback: &ID3D12Resource, frequency: u64) -> Result<Duration> {
        let (start, end) = read_dx12_timestamp_ticks(readback)?;
        let elapsed_nanoseconds = u128::from(end.saturating_sub(start))
            .saturating_mul(1_000_000_000)
            .checked_div(u128::from(frequency))
            .unwrap_or(0);
        Ok(Duration::from_nanos(
            u64::try_from(elapsed_nanoseconds).unwrap_or(u64::MAX),
        ))
    }

    fn factory_supports_tearing(factory: &IDXGIFactory4) -> bool {
        let Ok(factory5) = factory.cast::<IDXGIFactory5>() else {
            return false;
        };
        let mut allow_tearing = BOOL::default();
        // SAFETY: Output pointer and size describe a single BOOL as required by
        // DXGI_FEATURE_PRESENT_ALLOW_TEARING.
        let supported = unsafe {
            factory5.CheckFeatureSupport(
                DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                (&raw mut allow_tearing).cast(),
                u32::try_from(size_of::<BOOL>()).unwrap_or(0),
            )
        };
        supported.is_ok() && allow_tearing.as_bool()
    }

    fn validate_dx12_texture_copy(upload_offset: u64, row_pitch: u32) -> Result<()> {
        if upload_offset % DX12_TEXTURE_DATA_PLACEMENT_ALIGNMENT != 0 {
            return Err(Error::InvalidInput(format!(
                "DX12 texture upload offset {upload_offset} is not aligned to {DX12_TEXTURE_DATA_PLACEMENT_ALIGNMENT} bytes"
            )));
        }
        if u64::from(row_pitch) % DX12_TEXTURE_DATA_PITCH_ALIGNMENT != 0 {
            return Err(Error::InvalidInput(format!(
                "DX12 texture upload row pitch {row_pitch} is not aligned to {DX12_TEXTURE_DATA_PITCH_ALIGNMENT} bytes"
            )));
        }
        Ok(())
    }

    fn align_to(value: u64, alignment: u64) -> u64 {
        value.div_ceil(alignment) * alignment
    }

    fn align_to_u32(value: u64, alignment: u64) -> Result<u32> {
        u32::try_from(align_to(value, alignment))
            .map_err(|error| Error::InvalidInput(format!("aligned size overflow: {error}")))
    }

    fn validate_uniform_buffer_binding(binding: BufferBinding, buffer_size: u64) -> Result<()> {
        const CONSTANT_BUFFER_ALIGNMENT: u64 = 256;
        if binding.offset % CONSTANT_BUFFER_ALIGNMENT != 0 {
            return Err(Error::InvalidInput(
                "DX12 constant buffer offset must be aligned to 256 bytes".to_string(),
            ));
        }
        let aligned_size = checked_align_to(
            binding.size,
            CONSTANT_BUFFER_ALIGNMENT,
            "constant buffer size",
        )?;
        let physical_buffer_size = checked_align_to(
            buffer_size,
            CONSTANT_BUFFER_ALIGNMENT,
            "constant buffer resource",
        )?;
        let end = binding.offset.checked_add(aligned_size).ok_or_else(|| {
            Error::InvalidInput("DX12 constant buffer binding range overflow".to_string())
        })?;
        if end > physical_buffer_size {
            return Err(Error::InvalidInput(format!(
                "DX12 constant buffer aligned range {}..{} exceeds physical buffer size {}",
                binding.offset, end, physical_buffer_size
            )));
        }
        Ok(())
    }

    fn checked_align_to(value: u64, alignment: u64, label: &str) -> Result<u64> {
        value
            .checked_add(alignment.saturating_sub(1))
            .map(|value| value / alignment)
            .and_then(|value| value.checked_mul(alignment))
            .ok_or_else(|| Error::InvalidInput(format!("DX12 {label} alignment overflow")))
    }

    fn validate_storage_buffer_binding(binding: BufferBinding) -> Result<()> {
        if binding.offset % 4 != 0 || binding.size % 4 != 0 {
            return Err(Error::InvalidInput(
                "DX12 storage buffer offset and size must align to 4 bytes".to_string(),
            ));
        }
        Ok(())
    }

    // Both callers validate that source offsets, pitch and rows fit the input slice.
    fn texture_upload_layout(
        desc: TextureWriteDescriptor,
        format: Format,
    ) -> Result<Dx12TextureUploadLayout> {
        let row_bytes = u64::from(desc.size.width()) * u64::from(format.bytes_per_pixel());
        // The native footprint holds copied pixels, regardless of source row padding.
        let row_pitch = align_to_u32(row_bytes, DX12_TEXTURE_DATA_PITCH_ALIGNMENT)?;
        Ok(Dx12TextureUploadLayout {
            source_row_pitch: desc.layout.bytes_per_row.get() as usize,
            source_offset: desc.layout.offset as usize,
            row_bytes: row_bytes as usize,
            row_pitch,
            row_pitch_usize: row_pitch as usize,
            height: desc.size.height() as usize,
            upload_size: u64::from(row_pitch) * u64::from(desc.size.height()),
        })
    }

    fn sampler_index_values(
        sampler_tables: &[Dx12DescriptorTable],
        layout: &BindGroupLayoutDescriptor,
    ) -> Result<Vec<u32>> {
        let count = layout_sampler_index_count(layout)?;
        let mut indices = vec![
            0u32;
            usize::try_from(count).map_err(|error| {
                Error::InvalidInput(format!("sampler index count overflow: {error}"))
            })?
        ];
        for table in sampler_tables {
            let index = usize::try_from(table.binding).map_err(|error| {
                Error::InvalidInput(format!("sampler binding index overflow: {error}"))
            })?;
            let slot = indices.get_mut(index).ok_or_else(|| {
                Error::InvalidInput(format!(
                    "sampler binding {} is out of sampler index range",
                    table.binding
                ))
            })?;
            *slot = table.descriptor_index;
        }
        Ok(indices)
    }

    fn create_sampler_index_buffer(
        device: &ID3D12Device,
        indices: &[u32],
    ) -> Result<ID3D12Resource> {
        let mut bytes = Vec::with_capacity(indices.len() * std::mem::size_of::<u32>());
        for index in indices {
            bytes.extend_from_slice(&index.to_ne_bytes());
        }
        let buffer_desc = BufferDescriptor {
            label: Some("nova-gfx dx12 sampler index buffer".to_string()),
            size: u64::try_from(bytes.len()).map_err(|error| {
                Error::InvalidInput(format!("sampler index buffer size overflow: {error}"))
            })?,
            usage: gfx_core::BufferUsage::COPY_SRC,
            memory_location: MemoryLocation::CpuToGpu,
        };
        let buffer = create_buffer_resource(device, &buffer_desc)?;
        Dx12UploadPage::new(buffer.clone(), buffer_desc.size)?.write(0, &bytes)?;
        Ok(buffer)
    }

    fn layout_sampler_index_count(layout: &BindGroupLayoutDescriptor) -> Result<u32> {
        let max_binding = layout
            .entries
            .iter()
            .filter(|entry| entry.binding_type == BindingType::Sampler)
            .map(|entry| entry.binding)
            .max()
            .ok_or_else(|| Error::InvalidInput("bind group has no samplers".to_string()))?;
        max_binding
            .checked_add(1)
            .ok_or_else(|| Error::InvalidInput("sampler binding count overflow".to_string()))
    }

    fn sampler_desc_to_dx12(sampler: &Dx12Sampler) -> D3D12_SAMPLER_DESC {
        use windows::Win32::Graphics::Direct3D12 as d3d12;
        D3D12_SAMPLER_DESC {
            Filter: if sampler.anisotropic {
                if sampler.compare.is_some() {
                    d3d12::D3D12_FILTER_COMPARISON_ANISOTROPIC
                } else {
                    d3d12::D3D12_FILTER_ANISOTROPIC
                }
            } else if sampler.compare.is_some() {
                use d3d12::{
                    D3D12_FILTER_COMPARISON_MIN_LINEAR_MAG_MIP_POINT,
                    D3D12_FILTER_COMPARISON_MIN_LINEAR_MAG_POINT_MIP_LINEAR,
                    D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT,
                    D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR,
                    D3D12_FILTER_COMPARISON_MIN_MAG_MIP_POINT,
                    D3D12_FILTER_COMPARISON_MIN_MAG_POINT_MIP_LINEAR,
                    D3D12_FILTER_COMPARISON_MIN_POINT_MAG_LINEAR_MIP_POINT,
                    D3D12_FILTER_COMPARISON_MIN_POINT_MAG_MIP_LINEAR,
                };
                match (
                    sampler.min_filter,
                    sampler.mag_filter,
                    sampler.mipmap_filter,
                ) {
                    (FilterMode::Nearest, FilterMode::Nearest, FilterMode::Nearest) => {
                        D3D12_FILTER_COMPARISON_MIN_MAG_MIP_POINT
                    }
                    (FilterMode::Nearest, FilterMode::Nearest, FilterMode::Linear) => {
                        D3D12_FILTER_COMPARISON_MIN_MAG_POINT_MIP_LINEAR
                    }
                    (FilterMode::Nearest, FilterMode::Linear, FilterMode::Nearest) => {
                        D3D12_FILTER_COMPARISON_MIN_POINT_MAG_LINEAR_MIP_POINT
                    }
                    (FilterMode::Nearest, FilterMode::Linear, FilterMode::Linear) => {
                        D3D12_FILTER_COMPARISON_MIN_POINT_MAG_MIP_LINEAR
                    }
                    (FilterMode::Linear, FilterMode::Nearest, FilterMode::Nearest) => {
                        D3D12_FILTER_COMPARISON_MIN_LINEAR_MAG_MIP_POINT
                    }
                    (FilterMode::Linear, FilterMode::Nearest, FilterMode::Linear) => {
                        D3D12_FILTER_COMPARISON_MIN_LINEAR_MAG_POINT_MIP_LINEAR
                    }
                    (FilterMode::Linear, FilterMode::Linear, FilterMode::Nearest) => {
                        D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT
                    }
                    (FilterMode::Linear, FilterMode::Linear, FilterMode::Linear) => {
                        D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR
                    }
                }
            } else {
                match (
                    sampler.min_filter,
                    sampler.mag_filter,
                    sampler.mipmap_filter,
                ) {
                    (FilterMode::Nearest, FilterMode::Nearest, FilterMode::Nearest) => {
                        d3d12::D3D12_FILTER_MIN_MAG_MIP_POINT
                    }
                    (FilterMode::Nearest, FilterMode::Nearest, FilterMode::Linear) => {
                        d3d12::D3D12_FILTER_MIN_MAG_POINT_MIP_LINEAR
                    }
                    (FilterMode::Nearest, FilterMode::Linear, FilterMode::Nearest) => {
                        d3d12::D3D12_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT
                    }
                    (FilterMode::Nearest, FilterMode::Linear, FilterMode::Linear) => {
                        d3d12::D3D12_FILTER_MIN_POINT_MAG_MIP_LINEAR
                    }
                    (FilterMode::Linear, FilterMode::Nearest, FilterMode::Nearest) => {
                        d3d12::D3D12_FILTER_MIN_LINEAR_MAG_MIP_POINT
                    }
                    (FilterMode::Linear, FilterMode::Nearest, FilterMode::Linear) => {
                        d3d12::D3D12_FILTER_MIN_LINEAR_MAG_POINT_MIP_LINEAR
                    }
                    (FilterMode::Linear, FilterMode::Linear, FilterMode::Nearest) => {
                        d3d12::D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT
                    }
                    (FilterMode::Linear, FilterMode::Linear, FilterMode::Linear) => {
                        d3d12::D3D12_FILTER_MIN_MAG_MIP_LINEAR
                    }
                }
            },
            AddressU: address_mode_to_dx12(&sampler.address_mode_u),
            AddressV: address_mode_to_dx12(&sampler.address_mode_v),
            AddressW: address_mode_to_dx12(&sampler.address_mode_w),
            MipLODBias: sampler.lod_bias,
            MaxAnisotropy: if sampler.anisotropic { 16 } else { 1 },
            ComparisonFunc: sampler
                .compare
                .map(depth_compare_function)
                .unwrap_or(D3D12_COMPARISON_FUNC_ALWAYS),
            BorderColor: sampler.border_color,
            MinLOD: sampler.lod_min_clamp,
            MaxLOD: sampler.lod_max_clamp,
        }
    }

    fn address_mode_to_dx12(
        mode: &AddressMode,
    ) -> windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_ADDRESS_MODE {
        use windows::Win32::Graphics::Direct3D12 as d3d12;
        match mode {
            AddressMode::ClampToEdge => d3d12::D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressMode::Repeat => d3d12::D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressMode::MirrorRepeat => d3d12::D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
            AddressMode::ClampToBorder => d3d12::D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        }
    }

    fn validate_resource_set_layout_count(expected: usize, actual: usize) -> Result<()> {
        if expected != actual {
            return Err(Error::InvalidInput(format!(
                "DX12 pipeline expects {expected} bind groups, got {actual}"
            )));
        }
        Ok(())
    }

    fn validate_resource_set_layout_id(
        set_index: usize,
        expected: BindGroupLayoutId,
        actual: BindGroupLayoutId,
    ) -> Result<()> {
        if expected != actual {
            return Err(Error::InvalidInput(format!(
                "DX12 bind group {set_index} layout does not match pipeline layout"
            )));
        }
        Ok(())
    }

    fn bind_root_table(
        command: &ID3D12GraphicsCommandList,
        state: &mut bindings::State,
        slot: u32,
        table: &Dx12DescriptorTable,
    ) {
        let key = table.resource.map_or(
            bindings::TableKey::Native(table.gpu_handle.ptr),
            bindings::TableKey::Resource,
        );
        if state.set_table(slot, key) {
            // SAFETY: root order is validated against the active root signature; descriptor heaps remain bound throughout the pass.
            unsafe {
                command.SetGraphicsRootDescriptorTable(slot, table.gpu_handle);
            }
        }
    }

    fn bind_resource_sets(
        command_list: &ID3D12GraphicsCommandList,
        device: &Dx12Device,
        expected_layouts: &[BindGroupLayoutId],
        bind_groups: &[BindGroupId],
        state: &mut bindings::State,
    ) -> Result<()> {
        validate_resource_set_layout_count(expected_layouts.len(), bind_groups.len())?;
        let mut root_index = 0;
        for (set_index, (bind_group, expected_layout)) in
            bind_groups.iter().zip(expected_layouts).enumerate()
        {
            let set = device.bind_groups.get(*bind_group)?;
            validate_resource_set_layout_id(set_index, *expected_layout, set.layout)?;
            device.bind_group_layouts.get(*expected_layout)?;
            // Only the first sampler consumes root parameters. All samplers
            // share its heap and the index table, independent of binding ID.
            let (before, after) = set.resource_tables.split_at(set.sampler_root);
            let mut bind = |table: &Dx12DescriptorTable| {
                bind_root_table(command_list, state, root_index, table);
                root_index += 1;
            };
            before.iter().for_each(&mut bind);
            if let Some(sampler) = set.sampler_tables.first() {
                bind(sampler);
                bind(set.sampler_index_table.as_ref().ok_or_else(|| {
                    Error::InvalidInput("DX12 bind group is missing sampler index table".into())
                })?);
            }
            after.iter().for_each(bind);
        }
        Ok(())
    }

    fn bind_draw_step_constants(
        command_list: &ID3D12GraphicsCommandList,
        root_index: u32,
        first_vertex: u32,
        first_instance: u32,
        other: u32,
    ) {
        let constants = [first_vertex, first_instance, other];
        // SAFETY: The active root signature always appends the 3-u32 Naga HLSL
        // special-constants slot at `root_index`, and the pointer remains valid for the call.
        unsafe {
            command_list.SetGraphicsRoot32BitConstants(root_index, 3, constants.as_ptr().cast(), 0);
        }
    }

    // Naga lowers WGSL vertex_index/instance_index offsets into root constants for HLSL.
    // Nova feeds vertices from shader resources instead of IA vertex buffers, so the IA
    // offsets stay zero and the shader-visible offsets carry the WebGPU/Vulkan semantics.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct NonIndexedDrawOffsets {
        shader_first_vertex: u32,
        shader_first_instance: u32,
        start_vertex_location: u32,
        start_instance_location: u32,
    }

    const fn non_indexed_draw_offsets(
        first_vertex: u32,
        first_instance: u32,
    ) -> NonIndexedDrawOffsets {
        NonIndexedDrawOffsets {
            shader_first_vertex: first_vertex,
            shader_first_instance: first_instance,
            start_vertex_location: 0,
            start_instance_location: 0,
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct IndexedDrawOffsets {
        shader_first_vertex: u32,
        shader_first_instance: u32,
        base_vertex_location: i32,
        start_instance_location: u32,
    }

    fn indexed_draw_offsets(base_vertex: i32, first_instance: u32) -> Result<IndexedDrawOffsets> {
        let shader_first_vertex = u32::try_from(base_vertex).map_err(|error| {
            Error::InvalidInput(format!(
                "negative DX12 indexed draw base vertex is unsupported by HLSL vertex_index constants: {error}"
            ))
        })?;
        Ok(IndexedDrawOffsets {
            shader_first_vertex,
            shader_first_instance: first_instance,
            base_vertex_location: 0,
            start_instance_location: 0,
        })
    }

    fn validate_index_buffer_range(
        usage: BufferUsage,
        buffer_size: u64,
        binding: IndexBufferBinding,
        first_index: u32,
        index_count: u32,
    ) -> Result<()> {
        if !usage.contains(BufferUsage::INDEX) {
            return Err(Error::InvalidInput(
                "index buffer must include INDEX usage".to_string(),
            ));
        }
        let stride = index_format_size(binding.format);
        if binding.offset % stride != 0 {
            return Err(Error::InvalidInput(
                "index buffer offset must be aligned to the index format size".to_string(),
            ));
        }
        let first_index_byte = u64::from(first_index)
            .checked_mul(stride)
            .ok_or_else(|| Error::InvalidInput("first index byte offset overflow".to_string()))?;
        let index_bytes = u64::from(index_count)
            .checked_mul(stride)
            .ok_or_else(|| Error::InvalidInput("index buffer range overflow".to_string()))?;
        let byte_end = binding
            .offset
            .checked_add(first_index_byte)
            .and_then(|start| start.checked_add(index_bytes))
            .ok_or_else(|| Error::InvalidInput("index buffer range overflow".to_string()))?;
        if byte_end > buffer_size {
            return Err(Error::InvalidInput(
                "index buffer range is out of bounds".to_string(),
            ));
        }
        Ok(())
    }

    fn index_format_size(format: IndexFormat) -> u64 {
        match format {
            IndexFormat::Uint16 => 2,
            IndexFormat::Uint32 => 4,
        }
    }

    fn index_format_to_dxgi(
        format: IndexFormat,
    ) -> windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT};
        match format {
            IndexFormat::Uint16 => DXGI_FORMAT_R16_UINT,
            IndexFormat::Uint32 => DXGI_FORMAT_R32_UINT,
        }
    }

    pub(crate) fn format_to_dxgi(
        format: Format,
    ) -> windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_FORMAT_D32_FLOAT,
            DXGI_FORMAT_R8_UINT, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UINT,
            DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8G8B8A8_UINT, DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R16_FLOAT, DXGI_FORMAT_R16G16_FLOAT,
            DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        };
        match format {
            Format::R8Unorm => DXGI_FORMAT_R8_UNORM,
            Format::Bgra8Unorm => DXGI_FORMAT_B8G8R8A8_UNORM,
            Format::Bgra8UnormSrgb => DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
            Format::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
            Format::Rgba8UnormSrgb => DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            Format::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
            Format::Depth32Float => DXGI_FORMAT_D32_FLOAT,
            Format::Rg8Unorm => DXGI_FORMAT_R8G8_UNORM,
            Format::R16Float => DXGI_FORMAT_R16_FLOAT,
            Format::Rg16Float => DXGI_FORMAT_R16G16_FLOAT,
            Format::R32Float => DXGI_FORMAT_R32_FLOAT,
            Format::Rgba32Float => DXGI_FORMAT_R32G32B32A32_FLOAT,
            Format::R8Uint => DXGI_FORMAT_R8_UINT,
            Format::Rg8Uint => DXGI_FORMAT_R8G8_UINT,
            Format::Rgba8Uint => DXGI_FORMAT_R8G8B8A8_UINT,
        }
    }

    struct Dx12Buffer {
        creation_fence: u64,
        desc: BufferDescriptor,
        // Lazily mapped on the first CPU write. The deferred-release queue
        // owns this mapping with the buffer through its last submission.
        upload: Option<Dx12UploadPage>,
        resource: Option<ID3D12Resource>,
        /// Current resource state, tracked so staging copies can transition the buffer correctly.
        state: D3D12_RESOURCE_STATES,
    }

    #[derive(Clone)]
    struct Dx12Texture {
        creation_fence: u64,
        desc: TextureDescriptor,
        resource: Option<ID3D12Resource>,
        state: D3D12_RESOURCE_STATES,
    }

    struct Dx12UploadPage {
        resource: ID3D12Resource,
        size: u64,
        mapped: NonNull<u8>,
    }

    impl Dx12UploadPage {
        fn new(resource: ID3D12Resource, size: u64) -> Result<Self> {
            let mut mapped = ptr::null_mut();
            let no_reads = D3D12_RANGE { Begin: 0, End: 0 };
            // SAFETY: This is an upload-heap buffer. D3D12 permits persistent mapping, and
            // `Drop` balances the call after submissions using the page have retired.
            unsafe { resource.Map(0, Some(&no_reads), Some(&raw mut mapped)) }
                .map_err(|error| Error::Backend(error.to_string()))?;
            let Some(mapped) = NonNull::new(mapped.cast::<u8>()) else {
                // SAFETY: `Map` succeeded above, so balance it before returning the invalid
                // pointer reported by the driver.
                unsafe { resource.Unmap(0, None) };
                return Err(Error::Backend(
                    "DX12 upload page mapping returned a null pointer".to_string(),
                ));
            };
            Ok(Self {
                resource,
                size,
                mapped,
            })
        }

        #[inline]
        fn write(&self, offset: usize, data: &[u8]) -> Result<()> {
            if offset.checked_add(data.len()).is_none_or(|end| end as u64 > self.size) {
                return Err(Error::InvalidInput("DX12 upload exceeds mapped buffer".into()));
            }
            // SAFETY: The upload heap stays mapped for this object's lifetime.
            // Its pointer is private and only the owning device issues writes.
            unsafe {
                ptr::copy_nonoverlapping(data.as_ptr(), self.mapped.as_ptr().add(offset), data.len());
            }
            Ok(())
        }
    }

    impl Drop for Dx12UploadPage {
        fn drop(&mut self) {
            // SAFETY: This page owns one successful persistent `Map` call from `new`.
            unsafe { self.resource.Unmap(0, None) };
        }
    }

    struct Dx12TextureUpload {
        allocation: UploadAllocation,
        row_pitch: u32,
    }

    #[derive(Clone, Copy)]
    struct Dx12TextureUploadLayout {
        source_row_pitch: usize,
        source_offset: usize,
        row_bytes: usize,
        row_pitch: u32,
        row_pitch_usize: usize,
        height: usize,
        upload_size: u64,
    }

    struct Dx12TextureCopyPlan<'a> {
        subresource_index: u32,
        write: TextureWrite<'a>,
        texture: ID3D12Resource,
        old_state: D3D12_RESOURCE_STATES,
        format: Format,
        upload_layout: Dx12TextureUploadLayout,
    }

    struct Dx12TextureCopyOwned {
        texture_id: TextureId,
        upload: ID3D12Resource,
        texture: ID3D12Resource,
        old_state: D3D12_RESOURCE_STATES,
        desc: TextureWriteDescriptor,
        subresource_index: u32,
        format: Format,
        upload_offset: u64,
        row_pitch: u32,
    }

    struct Dx12UploadCommands {
        allocator: ID3D12CommandAllocator,
        graphics_command_list: ID3D12GraphicsCommandList,
        timestamps: Option<Dx12TimestampQueries>,
    }

    struct Dx12TimestampQueries {
        heap: ID3D12QueryHeap,
        readback: ID3D12Resource,
    }

    struct Dx12SubmittedCommandList {
        commands: Dx12UploadCommands,
        _command_list: ID3D12CommandList,
        gpu_work_tag: Option<gfx_core::GpuTimestampTag>,
    }

    /// GPU resources queued for release once their retire fence completes.
    enum DeferredDx12Release {
        Buffer(Dx12Buffer),
        Texture(Dx12Texture),
        TextureView(Dx12TextureView),
        BindGroup(Dx12ResourceSet),
        Swapchain(Dx12Swapchain),
        CommandEncoder(Dx12CommandEncoder),
    }

    #[derive(Clone, Copy)]
    struct Dx12TextureView {
        texture: TextureId,
        format: Format,
        base_mip_level: u32,
        mip_level_count: u32,
        rtv_slot: Option<DescriptorSlot>,
        dsv_slot: Option<DescriptorSlot>,
    }

    #[derive(Clone, Copy)]
    struct Dx12Sampler {
        mag_filter: FilterMode,
        min_filter: FilterMode,
        mipmap_filter: FilterMode,
        anisotropic: bool,
        address_mode_u: AddressMode,
        address_mode_v: AddressMode,
        address_mode_w: AddressMode,
        compare: Option<CompareFunction>,
        border_color: [f32; 4],
        lod_min_clamp: f32,
        lod_max_clamp: f32,
        lod_bias: f32,
    }

    #[derive(Clone)]
    struct Dx12ResourceSetLayout {
        desc: BindGroupLayoutDescriptor,
    }

    #[derive(Clone)]
    struct Dx12ResourceSet {
        layout: BindGroupLayoutId,
        desc: BindGroupDescriptor,
        sampler_root: usize,
        resource_tables: Vec<Dx12DescriptorTable>,
        sampler_tables: Vec<Dx12DescriptorTable>,
        sampler_index_table: Option<Dx12DescriptorTable>,
        owned_buffers: Vec<ID3D12Resource>,
    }

    #[derive(Clone)]
    struct Dx12PipelineLayout {
        root_signature: ID3D12RootSignature,
        bind_group_layouts: Arc<[BindGroupLayoutId]>,
        draw_step_constants_root_index: u32,
        cache_key: u64,
    }

    #[derive(Clone, Copy)]
    struct Dx12DescriptorTable {
        binding: u32,
        gpu_handle: D3D12_GPU_DESCRIPTOR_HANDLE,
        descriptor_index: u32,
        resource: Option<BindingResource>,
    }

    #[derive(Clone, Copy)]
    struct DescriptorSlot {
        cpu_handle: D3D12_CPU_DESCRIPTOR_HANDLE,
        gpu_handle: D3D12_GPU_DESCRIPTOR_HANDLE,
        index: u32,
    }

    struct DescriptorHeapAllocator {
        heap: ID3D12DescriptorHeap,
        increment: u32,
        capacity: u32,
        next: u32,
        free_indices: Vec<u32>,
        shared: descriptors::DescriptorCache,
    }

    impl DescriptorHeapAllocator {
        fn new(
            device: &ID3D12Device,
            heap_type: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE,
            capacity: u32,
            shader_visible: bool,
        ) -> Result<Self> {
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: heap_type,
                NumDescriptors: capacity,
                Flags: if shader_visible {
                    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
                } else {
                    D3D12_DESCRIPTOR_HEAP_FLAG_NONE
                },
                NodeMask: 0,
            };
            // SAFETY: Descriptor heap desc is self-contained and device is valid.
            let heap = unsafe { device.CreateDescriptorHeap(&raw const desc) }
                .map_err(|error| Error::Backend(error.to_string()))?;
            // SAFETY: Device is valid and returns a static descriptor size for this heap type.
            let increment = unsafe { device.GetDescriptorHandleIncrementSize(heap_type) };
            Ok(Self {
                heap,
                increment,
                capacity,
                next: 0,
                free_indices: Vec::new(),
                shared: descriptors::DescriptorCache::default(),
            })
        }

        fn allocate(&mut self) -> Result<DescriptorSlot> {
            let index = if let Some(index) = self.free_indices.pop() {
                index
            } else {
                if self.next >= self.capacity {
                    return Err(Error::Unavailable(
                        "DX12 descriptor heap capacity exhausted".to_string(),
                    ));
                }
                let index = self.next;
                self.next = self.next.saturating_add(1);
                index
            };
            // SAFETY: Heap is valid and shader-visible when GPU handles are requested.
            let cpu_start = unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() };
            // SAFETY: Heap is valid and shader-visible.
            let gpu_start = unsafe { self.heap.GetGPUDescriptorHandleForHeapStart() };
            let byte_offset = usize::try_from(u64::from(self.increment) * u64::from(index))
                .map_err(|error| {
                    Error::InvalidInput(format!("descriptor offset overflow: {error}"))
                })?;
            Ok(DescriptorSlot {
                cpu_handle: D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu_start.ptr.checked_add(byte_offset).ok_or_else(|| {
                        Error::InvalidInput("descriptor CPU handle overflow".to_string())
                    })?,
                },
                gpu_handle: D3D12_GPU_DESCRIPTOR_HANDLE {
                    ptr: gpu_start
                        .ptr
                        .checked_add(u64::try_from(byte_offset).map_err(|error| {
                            Error::InvalidInput(format!(
                                "descriptor GPU handle offset overflow: {error}"
                            ))
                        })?)
                        .ok_or_else(|| {
                            Error::InvalidInput("descriptor GPU handle overflow".to_string())
                        })?,
                },
                index,
            })
        }

        fn free(&mut self, slot: DescriptorSlot) {
            self.free_index(slot.index);
        }

        fn free_index(&mut self, index: u32) {
            if !self.shared.release(index) {
                return;
            }
            if index < self.capacity && !self.free_indices.contains(&index) {
                self.free_indices.push(index);
            }
        }

        fn gpu_start(&self) -> D3D12_GPU_DESCRIPTOR_HANDLE {
            // SAFETY: Heap is live for the lifetime of the allocator.
            unsafe { self.heap.GetGPUDescriptorHandleForHeapStart() }
        }
    }

    #[derive(Clone)]
    enum Dx12ShaderBytecode {
        Owned(Vec<u8>),
        Static(&'static [u8]),
    }

    impl Dx12ShaderBytecode {
        fn as_slice(&self) -> &[u8] {
            match self {
                Self::Owned(bytes) => bytes,
                Self::Static(bytes) => *bytes,
            }
        }
    }

    #[derive(Clone)]
    struct Dx12ShaderModule {
        stage: ShaderStage,
        entry_point: String,
        bytecode: Dx12ShaderBytecode,
        cache_key: u64,
    }

    #[derive(Clone)]
    struct Dx12RenderPass {
        color_formats: Vec<Format>,
        depth_format: Option<Format>,
        stencil_format: Option<Format>,
        sample_count: u32,
    }

    #[derive(Clone)]
    struct Dx12RenderPipeline {
        indirect_signature: Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandSignature>,
        /// 32-byte native indexed records including the shader draw offsets.
        indirect_signature_indexed:
            Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandSignature>,
        color_targets: Vec<ColorTargetState>,
        primitive_topology: PrimitiveTopology,
        pipeline_state: Option<ID3D12PipelineState>,
        root_signature: Option<ID3D12RootSignature>,
        bind_group_layouts: Arc<[BindGroupLayoutId]>,
        draw_step_constants_root_index: u32,
    }

    #[derive(Default)]
    struct Dx12CommandEncoder {
        /// Native queue compatibility is a hard invariant, not a hint.
        /// DIRECT and COMPUTE allocators must never share a recycle pool.
        command_type: D3D12_COMMAND_LIST_TYPE,
        /// Keep native buffer COM references alive for typed async submits,
        /// even if logical BufferId records are destroyed after an error.
        native_buffer_owners: Vec<ID3D12Resource>,
        buffer_states: std::collections::HashMap<BufferId, D3D12_RESOURCE_STATES>,
        compute_resources: Vec<compute::Resources>,
        indirect_resources: Vec<compute::Indirect>,
        allocator: Option<ID3D12CommandAllocator>,
        command_list: Option<ID3D12GraphicsCommandList>,
        /// Reused two-slot timestamp heap for swapchain frames. Offscreen
        /// encoders own one but never record it.
        timestamps: Option<Dx12TimestampQueries>,
        /// Whether the last submission recorded timestamp probes for a
        /// presented frame. Prevents publishing offscreen work.
        frame_probe: bool,
        gpu_work_tag: Option<gfx_core::GpuTimestampTag>,
        /// Timestamp tick frequency of the queue which actually executes
        /// this encoder (not automatically the primary graphics queue).
        gpu_work_frequency_hz: Option<u64>,
        gpu_draw_queries: Vec<(gfx_core::GpuTimestampTag, Dx12TimestampQueries)>,
        submitted: bool,
        swapchain: Option<(SwapchainId, u64)>,
    }

    struct DeferredDx12CommandEncoder {
        fence_value: u64,
        _encoder: Dx12CommandEncoder,
    }

    /// Queue-specific completion identity. Never poll a Compute/COPY native
    /// fence by reading the primary DIRECT queue's fence counter.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Dx12SubmissionQueue {
        Primary,
        Sidecar,
        Compute,
        Transfer,
    }

    struct Dx12NativeQueue {
        queue: ID3D12CommandQueue,
        fence: ID3D12Fence,
        next_fence_value: u64,
        timestamp_frequency_hz: Option<u64>,
    }

    struct Dx12Submission {
        fence_value: u64,
        queue: Dx12SubmissionQueue,
        ready_wake: Option<Arc<SubmissionWake>>,
    }

    #[derive(Clone)]
    struct Dx12Composition {
        _device: IDCompositionDesktopDevice,
        _target: IDCompositionTarget,
        visual: IDCompositionVisual,
        /// Presentation transform; resize publication keeps it at identity.
        transform: IDCompositionMatrixTransform,
        scale: [f32; 2],
        /// Last successfully published content, retained while a candidate is prepared.
        active_content: Option<IDXGISwapChain3>,
        /// An HWND-to-composition transition keeps its prior opaque presentation alive.
        fallback_hwnd: Option<IDXGISwapChain3>,
    }

    #[derive(Clone)]
    struct Dx12Surface {
        label: Option<String>,
        hwnd: HWND,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Dx12BackBufferDamage {
        Clean,
        Partial(ScissorRect),
        Full,
    }

    impl Dx12BackBufferDamage {
        fn accumulate(&mut self, damage: Option<ScissorRect>) {
            *self = match (*self, damage) {
                (_, None) | (Self::Full, Some(_)) => Self::Full,
                (Self::Clean, Some(damage)) => Self::Partial(damage),
                (Self::Partial(previous), Some(damage)) => {
                    Self::Partial(union_scissor_rects(previous, damage))
                }
            };
        }

        fn present_damage(self) -> Option<ScissorRect> {
            match self {
                Self::Partial(damage) => Some(damage),
                Self::Clean | Self::Full => None,
            }
        }
    }

    struct Dx12Swapchain {
        surface: SurfaceId,
        config: SurfaceConfig,
        source_extent: gfx_core::Extent2d,
        applied_source_extent: Option<gfx_core::Extent2d>,
        swapchain: IDXGISwapChain3,
        composition: Option<Dx12Composition>,
        rtv_heap: Option<ID3D12DescriptorHeap>,
        render_targets: Vec<ID3D12Resource>,
        rtv_descriptor_size: u32,
        frame_index: u32,
        /// DXGI creation flags; ResizeBuffers must pass the same set.
        creation_flags: u32,
        /// Frame-latency waitable object; closed when the swapchain retires.
        frame_latency_waitable: Option<HANDLE>,
        /// Readiness consumed by the wait, retained until a successful Present.
        frame_pacing: FrameLatencyWait,
        /// Flip-sequential swapchains can preserve pixels outside native dirty rectangles.
        partial_presentation: bool,
        /// Rotating swapchain image count fixed at creation.
        image_count: u32,
        /// Damage accumulated since each rotating back buffer was last current.
        pending_damage: Vec<Dx12BackBufferDamage>,
        generation: u64,
        resize_retirement: Option<u64>,
    }

    impl Drop for Dx12Swapchain {
        fn drop(&mut self) {
            // Stop/drain the native wait before releasing the DXGI swapchain or
            // handle, including live registry records dropped with the device.
            self.frame_pacing.reset();
            log::debug!(target: "nova_dx12_surface", "DX12 swapchain drop: frame pacing reset");
            if let Some(handle) = self.frame_latency_waitable.take() {
                // SAFETY: This record uniquely owns the DXGI-returned handle;
                // no wait or callback can still access it after reset.
                if let Err(error) = unsafe { CloseHandle(handle) } {
                    log::warn!("DX12 frame-latency handle cleanup failed: {error}");
                }
            }
            log::debug!(target: "nova_dx12_surface", "DX12 swapchain drop: releasing COM fields");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use gfx_core::{BindGroupLayoutEntry, BufferUsage};

        #[test]
        fn depth_comparison_maps_to_d3d12_functions() {
            let comparisons = [
                (CompareFunction::Never, D3D12_COMPARISON_FUNC_NEVER),
                (CompareFunction::Less, D3D12_COMPARISON_FUNC_LESS),
                (CompareFunction::Equal, D3D12_COMPARISON_FUNC_EQUAL),
                (CompareFunction::LessEqual, D3D12_COMPARISON_FUNC_LESS_EQUAL),
                (CompareFunction::Greater, D3D12_COMPARISON_FUNC_GREATER),
                (CompareFunction::NotEqual, D3D12_COMPARISON_FUNC_NOT_EQUAL),
                (
                    CompareFunction::GreaterEqual,
                    D3D12_COMPARISON_FUNC_GREATER_EQUAL,
                ),
                (CompareFunction::Always, D3D12_COMPARISON_FUNC_ALWAYS),
            ];

            for (comparison, expected) in comparisons {
                assert_eq!(depth_compare_function(comparison), expected);
            }
        }

        #[test]
        fn color_write_mask_maps_channels_to_d3d12_flags() {
            assert_eq!(color_write_mask(ColorWrites::ALL), 15);
            assert_eq!(color_write_mask(ColorWrites::COLOR), 7);
            assert_eq!(color_write_mask(ColorWrites::RED), 1);
            assert_eq!(color_write_mask(ColorWrites::ALPHA), 8);
            assert_eq!(color_write_mask(ColorWrites::RED | ColorWrites::ALPHA), 9);
            assert_eq!(color_write_mask(ColorWrites::empty()), 0);
        }

        #[test]
        fn sampler_compare_enables_dx12_comparison_filter() {
            use windows::Win32::Graphics::Direct3D12::*;
            let desc = sampler_desc_to_dx12(&Dx12Sampler {
                mag_filter: FilterMode::Linear,
                min_filter: FilterMode::Linear,
                mipmap_filter: FilterMode::Linear,
                anisotropic: false,
                address_mode_u: AddressMode::ClampToEdge,
                address_mode_v: AddressMode::ClampToEdge,
                address_mode_w: AddressMode::ClampToEdge,
                compare: Some(CompareFunction::Less),
                border_color: [0.0; 4],
                lod_min_clamp: 0.0,
                lod_max_clamp: f32::MAX,
                lod_bias: 0.0,
            });

            assert_eq!(desc.Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR);
            assert_eq!(desc.ComparisonFunc, D3D12_COMPARISON_FUNC_LESS);
        }

        #[test]
        fn sampler_address_modes_map_to_dx12() {
            use windows::Win32::Graphics::Direct3D12::*;
            assert_eq!(
                address_mode_to_dx12(&AddressMode::ClampToEdge),
                D3D12_TEXTURE_ADDRESS_MODE_CLAMP
            );
            assert_eq!(
                address_mode_to_dx12(&AddressMode::Repeat),
                D3D12_TEXTURE_ADDRESS_MODE_WRAP
            );
            assert_eq!(
                address_mode_to_dx12(&AddressMode::MirrorRepeat),
                D3D12_TEXTURE_ADDRESS_MODE_MIRROR
            );
            assert_eq!(
                address_mode_to_dx12(&AddressMode::ClampToBorder),
                D3D12_TEXTURE_ADDRESS_MODE_BORDER
            );
        }

        #[test]
        fn anisotropic_sampler_uses_dx12_filter_and_limit() {
            let desc = sampler_desc_to_dx12(&Dx12Sampler {
                mag_filter: FilterMode::Linear,
                min_filter: FilterMode::Linear,
                mipmap_filter: FilterMode::Linear,
                anisotropic: true,
                address_mode_u: AddressMode::ClampToEdge,
                address_mode_v: AddressMode::ClampToEdge,
                address_mode_w: AddressMode::ClampToEdge,
                compare: None,
                border_color: [0.0; 4],
                lod_min_clamp: 0.0,
                lod_max_clamp: f32::MAX,
                lod_bias: 0.0,
            });

            assert_eq!(
                desc.Filter,
                windows::Win32::Graphics::Direct3D12::D3D12_FILTER_ANISOTROPIC,
            );
            assert_eq!(desc.MaxAnisotropy, 16);
        }

        #[test]
        fn regular_sampler_keeps_configured_dx12_filters() {
            let desc = sampler_desc_to_dx12(&Dx12Sampler {
                mag_filter: FilterMode::Linear,
                min_filter: FilterMode::Linear,
                mipmap_filter: FilterMode::Linear,
                anisotropic: false,
                address_mode_u: AddressMode::ClampToEdge,
                address_mode_v: AddressMode::ClampToEdge,
                address_mode_w: AddressMode::ClampToEdge,
                compare: None,
                border_color: [0.0; 4],
                lod_min_clamp: 0.0,
                lod_max_clamp: f32::MAX,
                lod_bias: 0.0,
            });

            assert_eq!(
                desc.Filter,
                windows::Win32::Graphics::Direct3D12::D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            );
            assert_eq!(desc.MaxAnisotropy, 1);
        }

        #[test]
        fn maps_bgra_format_to_dxgi() {
            let format = format_to_dxgi(Format::Bgra8Unorm);

            assert_eq!(
                format,
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM
            );
        }

        #[test]
        fn present_damage_maps_to_dxgi_edges() {
            let rect = Dx12Device::damage_to_dxgi_rect(ScissorRect {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            })
            .expect("damage should fit DXGI coordinates");

            assert_eq!(
                (rect.left, rect.top, rect.right, rect.bottom),
                (10, 20, 40, 60)
            );
        }

        #[test]
        fn back_buffer_damage_accumulates_without_copying_previous_buffers() {
            let mut damage = Dx12BackBufferDamage::Clean;

            damage.accumulate(Some(ScissorRect {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            }));
            damage.accumulate(Some(ScissorRect {
                x: 35,
                y: 10,
                width: 20,
                height: 15,
            }));

            assert_eq!(
                damage.present_damage(),
                Some(ScissorRect {
                    x: 10,
                    y: 10,
                    width: 45,
                    height: 50,
                })
            );
            damage.accumulate(None);
            assert_eq!(damage, Dx12BackBufferDamage::Full);
        }

        #[test]
        fn fallback_adapter_rank_respects_power_preference() {
            let integrated_memory = 512 * 1024 * 1024;
            let discrete_memory = 8 * 1024 * 1024 * 1024;

            assert!(
                fallback_adapter_rank(integrated_memory, PowerPreference::LowPower)
                    < fallback_adapter_rank(discrete_memory, PowerPreference::LowPower)
            );
            assert!(
                fallback_adapter_rank(discrete_memory, PowerPreference::HighPerformance)
                    < fallback_adapter_rank(integrated_memory, PowerPreference::HighPerformance)
            );
        }

        #[test]
        fn registry_rejects_stale_handle() {
            let mut registry = ResourceRegistry::new("buffer");
            let id: BufferId = registry.insert(Dx12Buffer {
                creation_fence: 0,
                upload: None,
                desc: BufferDescriptor {
                    label: None,
                    size: 1,
                    usage: BufferUsage::VERTEX,
                    memory_location: MemoryLocation::CpuToGpu,
                },
                resource: None,
                state: D3D12_RESOURCE_STATE_GENERIC_READ,
            });

            let _removed = registry.take(id).expect("handle should be live");

            let error = match registry.get(id) {
                Ok(_) => panic!("stale handle should fail"),
                Err(error) => error,
            };
            assert!(error.to_string().contains("stale or invalid buffer handle"));
        }

        #[test]
        fn gpu_only_buffer_staging_write_round_trips() {
            let mut device = match Dx12Device::new(&gfx_core::DeviceDescriptor::default()) {
                Ok(device) => device,
                Err(Error::Unavailable(reason)) => {
                    eprintln!("NOVA_GFX_SKIP=dx12 unavailable: {reason}");
                    return;
                }
                Err(error) => panic!("DX12 initialization failed: {error}"),
            };
            let bytes: Vec<u8> = (0..4096u32).map(|value| (value % 251) as u8).collect();
            let size = u64::try_from(bytes.len()).expect("fixture size fits in u64");
            let gpu_buffer = device
                .create_buffer(&BufferDescriptor {
                    label: Some("DX12 gpu-only staging contract".to_string()),
                    size,
                    usage: BufferUsage::COPY_SRC | BufferUsage::COPY_DST | BufferUsage::VERTEX,
                    memory_location: MemoryLocation::GpuOnly,
                })
                .expect("device-local buffer creation should succeed");
            device
                .write_buffer(gpu_buffer, 0, &bytes)
                .expect("staging write into device-local memory should succeed");

            let readback = device
                .create_buffer(&BufferDescriptor {
                    label: Some("DX12 buffer readback".to_string()),
                    size,
                    usage: BufferUsage::COPY_DST,
                    memory_location: MemoryLocation::GpuToCpu,
                })
                .expect("readback buffer creation should succeed");
            let source = device
                .buffers
                .get(gpu_buffer)
                .expect("device-local handle should be live")
                .resource
                .clone()
                .expect("device-local buffer should have a native resource");
            let destination = device
                .buffers
                .get(readback)
                .expect("readback handle should be live")
                .resource
                .clone()
                .expect("readback buffer should have a native resource");
            device
                .copy_buffer_region(BufferRegionCopy {
                    source: &source,
                    source_state: D3D12_RESOURCE_STATE_GENERIC_READ,
                    source_offset: 0,
                    destination: &destination,
                    destination_state: D3D12_RESOURCE_STATE_COPY_DEST,
                    destination_final_state: D3D12_RESOURCE_STATE_COPY_DEST,
                    destination_offset: 0,
                    len: size,
                })
                .expect("buffer readback copy should succeed");

            let mut mapped = ptr::null_mut();
            let read_range = D3D12_RANGE {
                Begin: 0,
                End: bytes.len(),
            };
            // SAFETY: The resource is a readback-heap buffer and the range covers the allocation.
            unsafe { destination.Map(0, Some(&raw const read_range), Some(&raw mut mapped)) }
                .expect("readback mapping should succeed");
            let mapped = NonNull::new(mapped.cast::<u8>()).expect("mapping should not be null");
            // SAFETY: The mapped range covers the number of bytes that were copied.
            let observed = unsafe { std::slice::from_raw_parts(mapped.as_ptr(), bytes.len()) };
            assert_eq!(observed, bytes.as_slice());
            let written_range = D3D12_RANGE { Begin: 0, End: 0 };
            // SAFETY: This map was used for reading only and is balanced exactly once.
            unsafe { destination.Unmap(0, Some(&raw const written_range)) };
        }

        #[test]
        fn registry_replace_live_preserves_handle_generation() {
            let mut registry = ResourceRegistry::new("swapchain");
            let id: SwapchainId = registry.insert(1_u32);

            let old = registry
                .replace_live(id, 2_u32)
                .expect("live resource should be replaced");

            assert_eq!(old, 1);
            assert_eq!(
                *registry.get(id).expect("same handle should remain live"),
                2
            );
            assert_eq!(id.generation(), 1);
        }

        #[test]
        fn draw_step_constants_root_index_follows_resource_tables() {
            let layouts = [
                BindGroupLayoutDescriptor {
                    label: None,
                    entries: vec![
                        BindGroupLayoutEntry {
                            binding: 0,
                            binding_type: BindingType::UniformBuffer,
                            stages: ShaderStages::VERTEX,
                        },
                        BindGroupLayoutEntry {
                            binding: 1,
                            binding_type: BindingType::Sampler,
                            stages: ShaderStages::FRAGMENT,
                        },
                    ],
                },
                BindGroupLayoutDescriptor {
                    label: None,
                    entries: vec![BindGroupLayoutEntry {
                        binding: 2,
                        binding_type: BindingType::StorageBuffer,
                        stages: ShaderStages::VERTEX,
                    }],
                },
            ];

            let root_index =
                draw_step_constants_root_index(&layouts).expect("root index should fit in u32");

            assert_eq!(root_index, 4);
        }

        #[test]
        fn sampler_index_buffer_register_follows_naga_group_index() {
            assert_eq!(sampler_index_buffer_register(0).expect("group 0 fits"), 0);
            assert_eq!(sampler_index_buffer_register(1).expect("group 1 fits"), 1);
            assert_eq!(
                sampler_index_buffer_register(255).expect("group 255 fits"),
                255
            );
        }

        #[test]
        fn resource_set_layout_validation_rejects_wrong_count_or_layout() {
            let first = BindGroupLayoutId::from_parts(1, 1);
            let second = BindGroupLayoutId::from_parts(2, 1);

            assert!(validate_resource_set_layout_count(1, 1).is_ok());
            assert!(validate_resource_set_layout_count(1, 2).is_err());
            assert!(validate_resource_set_layout_id(0, first, first).is_ok());
            assert!(validate_resource_set_layout_id(0, first, second).is_err());
        }

        #[test]
        fn dx12_non_indexed_draw_offsets_use_shader_constants_only() {
            let offsets = non_indexed_draw_offsets(7, 11);

            assert_eq!(offsets.shader_first_vertex, 7);
            assert_eq!(offsets.shader_first_instance, 11);
            assert_eq!(offsets.start_vertex_location, 0);
            assert_eq!(offsets.start_instance_location, 0);
        }

        #[test]
        fn dx12_indexed_draw_offsets_use_shader_constants_only() {
            let offsets =
                indexed_draw_offsets(7, 11).expect("positive base vertex should be supported");

            assert_eq!(offsets.shader_first_vertex, 7);
            assert_eq!(offsets.shader_first_instance, 11);
            assert_eq!(offsets.base_vertex_location, 0);
            assert_eq!(offsets.start_instance_location, 0);
        }

        #[test]
        fn dx12_indexed_draw_offsets_reject_negative_base_vertex() {
            let error = indexed_draw_offsets(-1, 0)
                .expect_err("negative base vertex cannot be represented as a WGSL vertex_index");

            assert!(error.to_string().contains("negative DX12 indexed draw"));
        }

        #[test]
        fn dx12_uniform_buffer_binding_validation_rejects_misaligned_offset() {
            let binding = BufferBinding {
                buffer: BufferId::from_parts(1, 1),
                offset: 16,
                size: 16,
                stride: None,
            };

            assert!(validate_uniform_buffer_binding(binding, 512).is_err());
        }

        #[test]
        fn dx12_uniform_buffer_binding_validation_allows_aligned_physical_range() {
            let binding = BufferBinding {
                buffer: BufferId::from_parts(1, 1),
                offset: 256,
                size: 16,
                stride: None,
            };

            assert!(validate_uniform_buffer_binding(binding, 300).is_ok());
        }

        #[test]
        fn dx12_storage_buffer_binding_validation_rejects_unaligned_range() {
            let binding = BufferBinding {
                buffer: BufferId::from_parts(1, 1),
                offset: 2,
                size: 16,
                stride: None,
            };

            assert!(validate_storage_buffer_binding(binding).is_err());
        }

        #[test]
        fn texture_upload_uses_compact_native_pitch_for_padded_source() {
            use gfx_core::{Extent2d, Origin2d, TextureDataLayout};

            let desc = TextureWriteDescriptor {
                texture: TextureId::from_parts(1, 1),
                mip_level: 0,
                origin: Origin2d::ZERO,
                size: Extent2d::new(4, 3).unwrap(),
                layout: TextureDataLayout::new(13, 32768, 3).unwrap(),
            };
            let layout = texture_upload_layout(desc, Format::Bgra8Unorm).unwrap();
            assert_eq!(layout.source_offset, 13);
            assert_eq!(layout.source_row_pitch, 32768);
            assert_eq!(layout.row_bytes, 16);
            assert_eq!(layout.row_pitch, 256);
            assert_eq!(layout.upload_size, 768);
        }

        #[test]
        fn dx12_texture_upload_ring_uses_placement_alignment() {
            let mut ring = UploadRingAllocator::new(UploadRingAllocatorDesc {
                alignment: DX12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
                ..UploadRingAllocatorDesc::default()
            })
            .expect("ring descriptor should be valid");

            let first = ring.allocate(1).expect("first allocation should succeed");
            let second = ring.allocate(1).expect("second allocation should succeed");

            assert_eq!(first.offset, 0);
            assert_eq!(second.offset, DX12_TEXTURE_DATA_PLACEMENT_ALIGNMENT);
        }

        #[test]
        fn dx12_texture_copy_validation_rejects_misaligned_offset() {
            let error = validate_dx12_texture_copy(256, 256)
                .expect_err("misaligned placement should be rejected");

            assert!(error.to_string().contains("not aligned"));
        }

        #[test]
        fn dx12_texture_copy_validation_rejects_misaligned_row_pitch() {
            let error = validate_dx12_texture_copy(512, 128)
                .expect_err("misaligned row pitch should be rejected");

            assert!(error.to_string().contains("row pitch"));
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    use gfx_core::{
        AdapterInfo, Backend, BackendKind, BindGroupDescriptor, BindGroupId,
        BindGroupLayoutDescriptor, BindGroupLayoutId, BufferDescriptor, BufferId, CommandDevice,
        CommandEncoderDescriptor, CommandEncoderId, DeviceDescriptor, DiagnosticsDevice,
        DrawDescriptor, PipelineDevice, PipelineLayoutDescriptor, PipelineLayoutId,
        PresentFrameDescriptor, PresentationDevice, RenderPassDescriptor,
        RenderPassId, RenderPipelineDescriptor, RenderPipelineId, ResourceDevice, ResourceStats,
        SamplerDescriptor, SamplerId, ShaderModuleDescriptor, ShaderModuleId, SubmissionDevice,
        SubmissionId, SubmissionStatus, SurfaceConfig, SurfaceDescriptor, SurfaceDevice, SurfaceId,
        SwapchainId, TextureDescriptor, TextureId, TextureViewDescriptor, TextureViewId,
        TextureWriteDescriptor,
    };

    /// Stub Direct3D 12 device for non-Windows targets.
    pub struct Dx12Device;

    impl Dx12Device {
        /// Returns unavailable on non-Windows targets.
        ///
        /// # Errors
        ///
        /// Always returns [`Error::Unavailable`] on non-Windows targets.
        pub fn new(_desc: &DeviceDescriptor) -> Result<Self> {
            Err(Error::Unavailable(
                "Direct3D 12 backend is only available on Windows".to_string(),
            ))
        }
    }

    /// Returns no Direct3D 12 adapters on non-Windows targets.
    ///
    /// # Errors
    ///
    /// This stub does not fail.
    pub fn enumerate_adapter_info() -> Result<Vec<AdapterInfo>> {
        Ok(Vec::new())
    }

    fn unavailable<T>() -> Result<T> {
        Err(Error::Unavailable(
            "Direct3D 12 backend is only available on Windows".to_string(),
        ))
    }

    impl Backend for Dx12Device {
        const BACKEND_KIND: BackendKind = BackendKind::Dx12;

        fn adapter_name(&self) -> &str {
            "Direct3D 12 (unavailable on this platform)"
        }
    }

    impl SurfaceDevice for Dx12Device {
        type SurfaceTarget = ();

        fn create_surface(
            &mut self,
            _target: &Self::SurfaceTarget,
            _desc: &SurfaceDescriptor,
        ) -> Result<SurfaceId> {
            unavailable()
        }

        fn create_swapchain(
            &mut self,
            _surface: SurfaceId,
            _config: SurfaceConfig,
        ) -> Result<SwapchainId> {
            unavailable()
        }

        fn destroy_swapchain(&mut self, _swapchain: SwapchainId) -> Result<()> {
            unavailable()
        }

        fn destroy_surface(&mut self, _surface: SurfaceId) -> Result<()> {
            unavailable()
        }
    }

    impl ResourceDevice for Dx12Device {
        fn copy_texture_batch(&mut self, _copies: &[gfx_core::TextureCopy]) -> Result<()> {
            unavailable()
        }

        fn create_buffer(&mut self, _desc: &BufferDescriptor) -> Result<BufferId> {
            unavailable()
        }

        fn write_buffer(&mut self, _buffer: BufferId, _offset: u64, _data: &[u8]) -> Result<()> {
            unavailable()
        }

        fn create_texture(&mut self, _desc: &TextureDescriptor) -> Result<TextureId> {
            unavailable()
        }

        fn write_texture(&mut self, _desc: TextureWriteDescriptor, _data: &[u8]) -> Result<()> {
            unavailable()
        }

        fn create_texture_view(&mut self, _desc: &TextureViewDescriptor) -> Result<TextureViewId> {
            unavailable()
        }

        fn create_sampler(&mut self, _desc: &SamplerDescriptor) -> Result<SamplerId> {
            unavailable()
        }

        fn create_bind_group_layout(
            &mut self,
            _desc: &BindGroupLayoutDescriptor,
        ) -> Result<BindGroupLayoutId> {
            unavailable()
        }

        fn create_bind_group(&mut self, _desc: &BindGroupDescriptor) -> Result<BindGroupId> {
            unavailable()
        }

        fn destroy_buffer(&mut self, _buffer: BufferId) -> Result<()> {
            unavailable()
        }

        fn destroy_texture(&mut self, _texture: TextureId) -> Result<()> {
            unavailable()
        }

        fn destroy_texture_view(&mut self, _view: TextureViewId) -> Result<()> {
            unavailable()
        }

        fn destroy_sampler(&mut self, _sampler: SamplerId) -> Result<()> {
            unavailable()
        }

        fn destroy_bind_group_layout(&mut self, _layout: BindGroupLayoutId) -> Result<()> {
            unavailable()
        }

        fn destroy_bind_group(&mut self, _resource_set: BindGroupId) -> Result<()> {
            unavailable()
        }
    }

    impl PipelineDevice for Dx12Device {
        fn create_pipeline_layout(
            &mut self,
            _desc: &PipelineLayoutDescriptor,
        ) -> Result<PipelineLayoutId> {
            unavailable()
        }

        fn create_shader_module(
            &mut self,
            _desc: &ShaderModuleDescriptor,
        ) -> Result<ShaderModuleId> {
            unavailable()
        }

        fn create_render_pass(&mut self, _desc: &RenderPassDescriptor) -> Result<RenderPassId> {
            unavailable()
        }

        fn create_render_pipeline(
            &mut self,
            _desc: &RenderPipelineDescriptor,
            _viewport_extent: gfx_core::Extent2d,
        ) -> Result<RenderPipelineId> {
            unavailable()
        }

        fn destroy_pipeline_layout(&mut self, _layout: PipelineLayoutId) -> Result<()> {
            unavailable()
        }

        fn destroy_shader_module(&mut self, _shader: ShaderModuleId) -> Result<()> {
            unavailable()
        }

        fn destroy_render_pass(&mut self, _render_pass: RenderPassId) -> Result<()> {
            unavailable()
        }

        fn destroy_render_pipeline(&mut self, _pipeline: RenderPipelineId) -> Result<()> {
            unavailable()
        }
    }

    impl CommandDevice for Dx12Device {
        fn create_command_encoder(
            &mut self,
            _desc: &CommandEncoderDescriptor,
        ) -> Result<CommandEncoderId> {
            unavailable()
        }

        fn record_draw_desc(
            &mut self,
            _encoder: CommandEncoderId,
            _draw: DrawDescriptor,
        ) -> Result<()> {
            unavailable()
        }

        fn submit(&mut self, _encoder: CommandEncoderId) -> Result<()> {
            unavailable()
        }

        fn destroy_command_encoder(&mut self, _encoder: CommandEncoderId) -> Result<()> {
            unavailable()
        }
    }

    impl SubmissionDevice for Dx12Device {
        fn submit_deferred(&mut self, _encoder: CommandEncoderId) -> Result<SubmissionId> {
            unavailable()
        }

        fn poll_submission(&mut self, _submission: SubmissionId) -> Result<SubmissionStatus> {
            unavailable()
        }

        fn wait_submission(&mut self, _submission: SubmissionId) -> Result<()> {
            unavailable()
        }
    }

    impl PresentationDevice for Dx12Device {
        fn render_and_present(
            &mut self,
            _frame: &PresentFrameDescriptor<'_>,
        ) -> Result<Option<gfx_core::PresentedFrame>> {
            unavailable()
        }
    }

    impl DiagnosticsDevice for Dx12Device {
        fn resource_stats(&self) -> ResourceStats {
            ResourceStats::default()
        }
    }
}

pub use platform::*;

#[cfg(all(test, not(windows)))]
mod non_windows_stub_tests {
    use super::*;
    use gfx_core::{Backend as _, ResourceDevice as _};

    #[test]
    fn dx12_stub_is_unavailable_without_native_windows() {
        assert!(matches!(
            Dx12Device::new(&gfx_core::DeviceDescriptor::default()),
            Err(Error::Unavailable(_))
        ));
        let mut stub = Dx12Device;
        assert_eq!(stub.adapter_name(), "Direct3D 12 (unavailable on this platform)");
        assert!(matches!(
            stub.copy_texture_batch(&[]),
            Err(Error::Unavailable(_))
        ));
    }
}

// These conformance cases create a real D3D12 device and require Windows
// texture readback support. #[ignore] does not disable type-checking on Linux.
#[cfg(all(test, windows))]
mod conformance_tests {
    use super::*;

    #[test]
    #[ignore = "requires D3D12 hardware"]
    fn msaa_resolve_roundtrip() {
        let mut device =
            Dx12Device::new(&gfx_core::DeviceDescriptor::default()).expect("hardware device");
        gfx_core::conformance::msaa_resolve_roundtrip(&mut device).expect("MSAA resolve roundtrip");
    }

    #[test]
    #[ignore = "requires GPU hardware"]
    fn format_allocation_roundtrip() {
        let mut device =
            Dx12Device::new(&gfx_core::DeviceDescriptor::default()).expect("hardware device");
        gfx_core::conformance::format_allocation_roundtrip(&mut device)
            .expect("format allocation roundtrip");
    }

    #[test]
    #[ignore = "requires GPU hardware"]
    fn texture_buffer_roundtrip() {
        let mut device =
            Dx12Device::new(&gfx_core::DeviceDescriptor::default()).expect("hardware device");
        gfx_core::conformance::texture_buffer_roundtrip(&mut device)
            .expect("texture buffer roundtrip");
    }
}
