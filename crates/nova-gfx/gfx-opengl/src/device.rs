use crate::{
    pipelines::{GraphicsProgram, Pipeline, Shader},
    registry::Registry,
    resources::{BindGroup, Buffer, Texture, TextureAlias, View},
    surface::Swapchain,
};
use gfx_core::*;
use glow::HasContext as _;
use glutin::{
    config::{Config, ConfigSurfaceTypes, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder, PossiblyCurrentContext, Version},
    display::{Display, DisplayApiPreference},
    prelude::*,
    surface::{PbufferSurface, Surface, SurfaceAttributesBuilder, WindowSurface},
};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    ffi::CString,
    num::NonZeroU32,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

#[derive(Clone, Copy)]
enum ProbeTarget {
    Work(GpuTimestampTag),
    Frame(SubmissionId),
}

static NEXT_DEVICE: AtomicU32 = AtomicU32::new(1);
pub(crate) fn native(error: impl std::fmt::Display) -> Error {
    Error::Backend(format!("OpenGL: {error}"))
}

fn context_api() -> ContextApi {
    if cfg!(target_os = "android") {
        ContextApi::Gles(Some(Version::new(3, 2)))
    } else {
        ContextApi::OpenGl(Some(Version::new(4, 5)))
    }
}
pub(crate) fn one() -> NonZeroU32 {
    NonZeroU32::MIN
}

pub(crate) fn native_extent(size: Extent2d) -> Result<(i32, i32)> {
    let width = i32::try_from(size.width())
        .map_err(|_| Error::InvalidInput("OpenGL width exceeds signed 32-bit range".into()))?;
    let height = i32::try_from(size.height())
        .map_err(|_| Error::InvalidInput("OpenGL height exceeds signed 32-bit range".into()))?;
    Ok((width, height))
}

/// Desktop GL4.5 context and resources owned by one graphics thread.
/// The native Linux display connection must outlive its device resources. WGL owns
/// its bootstrap window independently of application windows.
pub struct OpenGlDevice {
    pub(crate) gl: glow::Context,
    pub(crate) context: PossiblyCurrentContext,
    pub(crate) parking: Surface<PbufferSurface>,
    // The graphics-owner context remains bound to this pbuffer between window presents.
    // Rebinding an already-current native EGL/WGL context for every blur pass is expensive.
    parking_is_current: Cell<bool>,
    pub(crate) display: Display,
    pub(crate) config: Config,
    pub(crate) view_texture: Option<unsafe extern "system" fn(u32, u32, u32, u32, u32, u32, u32, u32)>,
    #[cfg(target_os = "android")]
    pub(crate) program_resource: unsafe extern "system" fn(u32, u32, u32, i32, *const u32, i32, *mut i32, *mut i32),
    pub(crate) indirect_count: Option<IndirectCountFns>,
    pub(crate) multi_draw: Option<MultiDrawFns>,
    pub(crate) draw_run_plans: Vec<std::sync::Arc<gfx_core::DrawRunPlan>>,
    pub(crate) index_rebase: RefCell<crate::indirect::IndexRebase>,
    adapter: AdapterInfo,
    pub(crate) vao: glow::NativeVertexArray,
    pub(crate) framebuffer: glow::NativeFramebuffer,
    pub(crate) buffers: Registry<Buffer>,
    pub(crate) textures: Registry<Texture>,
    pub(crate) views: Registry<View>,
    pub(crate) texture_aliases: HashMap<glow::NativeTexture, TextureAlias>,
    pub(crate) samplers: Registry<glow::NativeSampler>,
    pub(crate) layouts: Registry<BindGroupLayoutDescriptor>,
    pub(crate) sets: Registry<BindGroup>,
    pub(crate) pipeline_layouts: Registry<PipelineLayoutDescriptor>,
    pub(crate) shaders: Registry<Shader>,
    pub(crate) passes: Registry<RenderPassDescriptor>,
    pub(crate) pipelines: Registry<Pipeline>,
    pub(crate) programs: HashMap<(ShaderModuleId, ShaderModuleId), std::rc::Rc<GraphicsProgram>>,
    pub(crate) encoders: Registry<Vec<DrawDescriptor>>,
    pub(crate) surfaces: Registry<RawWindowHandle>,
    pub(crate) swapchains: Registry<Swapchain>,
    pending: VecDeque<(u32, glow::NativeFence)>,
    // Lazily created shared-context waiter; no additional fences per frame.
    wakes: crate::wake::Wakes,
    pending_gpu_work: VecDeque<(
        Option<ProbeTarget>,
        glow::NativeQuery,
        glow::NativeQuery,
    )>,
    reusable_gpu_queries: Vec<(glow::NativeQuery, glow::NativeQuery)>,
    gpu_work_samples: Vec<GpuTimestampSample>,
    completed_frame_probes: VecDeque<(SubmissionId, FrameGpuTimestamps)>,
    last_frame_gpu_timestamps: Option<FrameGpuTimestamps>,
    submitted: u32,
    completed: u32,
    generation: u32,
    pub(crate) uniform_alignment: u64,
    pub(crate) storage_alignment: u64,
    pub(crate) binding_limits: BufferBindingLimits,
    pub(crate) texture_array_limits: TextureArrayCapabilities,
    pub(crate) max_color_attachments_cap: u32,
    pub(crate) max_samples_cap: u32,
    pub(crate) sample_zero_4x: Option<[f32; 2]>,
    pub(crate) compute: crate::compute::State,
    pub(crate) binding_cache: RefCell<crate::bindings::Cache>,
    // Last field: the config's native DC must outlive every GL/glutin object.
    #[cfg(target_os = "windows")]
    _bootstrap: crate::bootstrap::Bootstrap,
}

// GL_PARAMETER_BUFFER_ARB is core in GL 4.6, but the extension uses
// identical enums and function signatures on GL 4.5.
pub(crate) const PARAMETER_BUFFER: u32 = 0x80EE;
#[derive(Clone, Copy)]
pub(crate) struct IndirectCountFns {
    pub arrays: unsafe extern "system" fn(u32, *const std::ffi::c_void, isize, i32, i32),
    pub elements: unsafe extern "system" fn(u32, u32, *const std::ffi::c_void, isize, i32, i32),
}

#[derive(Clone, Copy)]
pub(crate) struct MultiDrawFns {
    pub arrays: unsafe extern "system" fn(u32, *const std::ffi::c_void, i32, i32),
    pub elements: unsafe extern "system" fn(u32, u32, *const std::ffi::c_void, i32, i32),
}

// A fixed-location multisample texture is required for a device-wide
// sample-position contract. GL_SAMPLES and glGetMultisamplefv refer to the
// currently bound draw framebuffer, not to the device's maximum sample count.
// Probe the exact HDR/depth formats used by GPUI 3D, once on the owner context
// at device creation. No rendering, readback or per-frame query is involved.
fn probe_sample_zero_4x(
    gl: &glow::Context,
    display: &Display,
    framebuffer: glow::NativeFramebuffer,
) -> Option<[f32; 2]> {
    let proc = display.get_proc_address(c"glGetMultisamplefv");
    if proc.is_null() { return None; }
    // SAFETY: OpenGL 4.5 core context is current; this is the GL API signature.
    let get_sample: unsafe extern "system" fn(u32, u32, *mut f32) =
        unsafe { std::mem::transmute(proc) };
    // SAFETY: the newly allocated owner FBO is empty; all resources here are
    // temporary and deleted even when this format combination is unavailable.
    unsafe {
        let color = gl.create_texture().ok()?;
        let depth = match gl.create_texture() {
            Ok(texture) => texture,
            Err(_) => { gl.delete_texture(color); return None; }
        };
        gl.bind_texture(glow::TEXTURE_2D_MULTISAMPLE, Some(color));
        gl.tex_storage_2d_multisample(glow::TEXTURE_2D_MULTISAMPLE, 4, glow::RGBA16F, 1, 1, true);
        gl.bind_texture(glow::TEXTURE_2D_MULTISAMPLE, Some(depth));
        gl.tex_storage_2d_multisample(glow::TEXTURE_2D_MULTISAMPLE, 4, glow::DEPTH_COMPONENT32F, 1, 1, true);
        gl.bind_texture(glow::TEXTURE_2D_MULTISAMPLE, None);
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D_MULTISAMPLE, Some(color), 0);
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::DEPTH_ATTACHMENT,
            glow::TEXTURE_2D_MULTISAMPLE, Some(depth), 0);
        let mut sample = [f32::NAN; 2];
        if gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE
            && gl.get_parameter_i32(glow::SAMPLES) == 4
        {
            get_sample(glow::SAMPLE_POSITION, 0, sample.as_mut_ptr());
        }
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D_MULTISAMPLE, None, 0);
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::DEPTH_ATTACHMENT,
            glow::TEXTURE_2D_MULTISAMPLE, None, 0);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_texture(color);
        gl.delete_texture(depth);
        // Unsupported native format combinations must not poison later GL
        // commands. This is the only error drain in this startup probe.
        let mut failed = false;
        loop {
            let error = gl.get_error();
            if error == glow::NO_ERROR { break; }
            failed = true;
            if error == glow::CONTEXT_LOST { break; }
        }
        // ClipControl(UPPER_LEFT, ZERO_TO_ONE) maps logical top row to GL
        // framebuffer row zero. The sample offset is in that same row space;
        // do not flip Y a second time.
        (!failed && sample.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)))
            .then_some(sample)
    }
}

impl OpenGlDevice {
    /// Opens desktop OpenGL 4.5 core or, on Android, OpenGL ES 3.2 through EGL.
    ///
    /// WGL retains a private bootstrap HWND. EGL uses the initial window to select
    /// a compatible configuration; the driver selects its native GPU.
    /// A requested adapter name is checked against the driver's renderer string.
    /// # Errors
    /// Returns unavailable for missing versions, formats or buffer limits, or a native
    /// error for context/display allocation. Unsupported platforms have no device export.
    /// # Safety
    /// Native handles must be valid during initialization. On Linux, the native
    /// display connection must also remain valid until this device is dropped.
    pub unsafe fn new(
        desc: &DeviceDescriptor,
        display_handle: RawDisplayHandle,
        window_handle: RawWindowHandle,
    ) -> Result<Self> {
        #[cfg(target_os = "windows")]
        {
            if !matches!(display_handle, RawDisplayHandle::Windows(_)) {
                return Err(Error::InvalidInput("WGL requires a Windows display".into()));
            }
            if !matches!(window_handle, RawWindowHandle::Win32(_)) {
                return Err(Error::InvalidInput("WGL requires a Win32 window".into()));
            }
            Self::new_wgl(desc)
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        // SAFETY: forwarded native handle and display lifetime requirements.
        unsafe {
            Self::initialize(desc, display_handle, window_handle)
        }
    }

    /// Opens a WGL device using its own hidden bootstrap window.
    ///
    /// # Errors
    /// Returns native initialization errors or missing OpenGL 4.5 capabilities.
    #[cfg(target_os = "windows")]
    pub fn new_wgl(desc: &DeviceDescriptor) -> Result<Self> {
        let bootstrap = crate::bootstrap::Bootstrap::new()?;
        let window = bootstrap.window_handle()?;
        let display = RawDisplayHandle::Windows(raw_window_handle::WindowsDisplayHandle::new());
        // SAFETY: the device owns the bootstrap HWND and its DC for the entire WGL lifetime.
        unsafe { Self::initialize(desc, display, window, bootstrap) }
    }

    unsafe fn initialize(
        desc: &DeviceDescriptor,
        display_handle: RawDisplayHandle,
        window_handle: RawWindowHandle,
        #[cfg(target_os = "windows")] bootstrap: crate::bootstrap::Bootstrap,
    ) -> Result<Self> {
        #[cfg(windows)]
        let preference = DisplayApiPreference::Wgl(Some(window_handle));
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let preference = DisplayApiPreference::Egl;
        // SAFETY: caller retains the native connection and window for this owner device.
        let display = unsafe { Display::new(display_handle, preference) }.map_err(native)?;
        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .with_depth_size(0)
            .with_surface_type(ConfigSurfaceTypes::WINDOW | ConfigSurfaceTypes::PBUFFER)
            .compatible_with_native_window(window_handle);
        let template = if cfg!(target_os = "android") {
            template.with_api(glutin::config::Api::GLES3)
        } else {
            template
        }.build();
        let config = unsafe { display.find_configs(template) }
            .map_err(native)?
            .min_by_key(|config| config.num_samples())
            .ok_or_else(|| {
                Error::Unavailable("no compatible OpenGL window/pbuffer format".into())
            })?;
        let attributes = ContextAttributesBuilder::new()
            .with_context_api(context_api())
            .build(Some(window_handle));
        // SAFETY: these owned objects share one display and a live native window.
        let context = unsafe { display.create_context(&config, &attributes) }.map_err(native)?;
        let parking = unsafe {
            display.create_pbuffer_surface(
                &config,
                &SurfaceAttributesBuilder::<PbufferSurface>::new().build(one(), one()),
            )
        }
        .map_err(native)?;
        let context = context.make_current(&parking).map_err(native)?;
        // SAFETY: loader addresses have the ABI of this current owned desktop context.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                display.get_proc_address(&CString::new(name).expect("GL procedure name"))
            })
        };
        let (clip_control, texture_view, required_version) = if cfg!(target_os = "android") {
            let extensions = gl.supported_extensions();
            if !extensions.contains("GL_EXT_texture_format_BGRA8888") {
                return Err(Error::Unavailable("OpenGL ES requires GL_EXT_texture_format_BGRA8888 for BGRA color resources".into()));
            }
            let texture_view = if extensions.contains("GL_EXT_texture_view") {
                display.get_proc_address(c"glTextureViewEXT")
            } else if extensions.contains("GL_OES_texture_view") {
                display.get_proc_address(c"glTextureViewOES")
            } else {
                std::ptr::null()
            };
            // ES shaders do their own clip-space conversion before rasterization.
            (std::ptr::null(), texture_view, 32)
        } else {
            (display.get_proc_address(c"glClipControl"), display.get_proc_address(c"glTextureView"), 45)
        };
        if !cfg!(target_os = "android") && (clip_control.is_null() || texture_view.is_null()) {
            return Err(Error::Unavailable(
                "OpenGL clip-control/texture-view procedures missing".into(),
            ));
        }
        let view_texture = (!texture_view.is_null()).then(|| unsafe {
            std::mem::transmute::<
                *const std::ffi::c_void,
                unsafe extern "system" fn(u32, u32, u32, u32, u32, u32, u32, u32),
            >(texture_view)
        });
        #[cfg(target_os = "android")]
        let program_resource = {
            let address = display.get_proc_address(c"glGetProgramResourceiv");
            if address.is_null() {
                return Err(Error::Unavailable("OpenGL ES program-resource reflection is unavailable".into()));
            }
            // SAFETY: this core ES 3.1 function signature is stable across EGL drivers.
            unsafe { std::mem::transmute::<*const std::ffi::c_void, unsafe extern "system" fn(u32, u32, u32, i32, *const u32, i32, *mut i32, *mut i32)>(address) }
        };
        // SAFETY: GL calls use the current context; integer capabilities describe this driver.
        let (name, vao, framebuffer, uniform_alignment, storage_alignment) = unsafe {
            if gl.get_parameter_i32(glow::MAJOR_VERSION) * 10
                + gl.get_parameter_i32(glow::MINOR_VERSION)
                < required_version
                || gl.get_parameter_i32(glow::MAX_VERTEX_SHADER_STORAGE_BLOCKS) < 6
                || gl.get_parameter_i32(glow::MAX_FRAGMENT_SHADER_STORAGE_BLOCKS) < 6
            {
                return Err(Error::Unavailable(
                    format!("OpenGL {required_version} profile with six vertex and six fragment storage blocks required"),
                ));
            }
            if !clip_control.is_null() {
                let clip_control: unsafe extern "system" fn(u32, u32) = std::mem::transmute(clip_control);
                clip_control(glow::UPPER_LEFT, glow::ZERO_TO_ONE);
            }
            gl.disable(glow::DITHER);
            (
                gl.get_parameter_string(glow::RENDERER),
                gl.create_vertex_array().map_err(native)?,
                gl.create_framebuffer().map_err(native)?,
                gl.get_parameter_i32(glow::UNIFORM_BUFFER_OFFSET_ALIGNMENT) as u64,
                gl.get_parameter_i32(glow::SHADER_STORAGE_BUFFER_OFFSET_ALIGNMENT) as u64,
            )
        };
        if desc
            .adapter_name
            .as_ref()
            .is_some_and(|requested| !name.to_lowercase().contains(&requested.to_lowercase()))
        {
            unsafe {
                gl.delete_vertex_array(vao);
                gl.delete_framebuffer(framebuffer);
            }
            return Err(Error::Unavailable(format!(
                "OpenGL renderer {name} does not match requested adapter"
            )));
        }
        // Query the driver exactly once. Compute dispatches must not issue
        // glGetInteger64v on the hot path of every streamed Section.
        let binding_limits = unsafe {
            BufferBindingLimits {
                storage_offset_alignment: storage_alignment,
                max_storage_binding_bytes: gl
                    .get_parameter_i64(glow::MAX_SHADER_STORAGE_BLOCK_SIZE)
                    .max(0) as u64,
                uniform_offset_alignment: uniform_alignment,
                max_uniform_binding_bytes: gl.get_parameter_i64(glow::MAX_UNIFORM_BLOCK_SIZE).max(0)
                    as u64,
            }
        };
        let texture_array_limits = unsafe {
            TextureArrayCapabilities {
                max_dimension_2d: gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE).max(0) as u32,
                max_array_layers: gl.get_parameter_i32(glow::MAX_ARRAY_TEXTURE_LAYERS).max(0)
                    as u32,
                ..Default::default()
            }
        };
        let compute = crate::compute::State::new(&gl);
        let core_count = unsafe {
            gl.get_parameter_i32(glow::MAJOR_VERSION) * 10 + gl.get_parameter_i32(glow::MINOR_VERSION) >= 46
        };
        let extension_count = gl.supported_extensions().contains("GL_ARB_indirect_parameters");
        let indirect_count = if compute.capabilities.indirect_draw && (core_count || extension_count) {
            let (arrays, elements) = if core_count {
                (display.get_proc_address(c"glMultiDrawArraysIndirectCount"),
                 display.get_proc_address(c"glMultiDrawElementsIndirectCount"))
            } else {
                (display.get_proc_address(c"glMultiDrawArraysIndirectCountARB"),
                 display.get_proc_address(c"glMultiDrawElementsIndirectCountARB"))
            };
            if arrays.is_null() || elements.is_null() { None } else {
                // SAFETY: both entry points are supported by the current context.
                Some(IndirectCountFns {
                    arrays: unsafe { std::mem::transmute::<*const std::ffi::c_void, unsafe extern "system" fn(u32, *const std::ffi::c_void, isize, i32, i32)>(arrays) },
                    elements: unsafe { std::mem::transmute::<*const std::ffi::c_void, unsafe extern "system" fn(u32, u32, *const std::ffi::c_void, isize, i32, i32)>(elements) },
                })
            }
        } else { None };
        let multi_draw = if !cfg!(target_os = "android") && compute.capabilities.indirect_draw {
            let arrays = display.get_proc_address(c"glMultiDrawArraysIndirect");
            let elements = display.get_proc_address(c"glMultiDrawElementsIndirect");
            if arrays.is_null() || elements.is_null() { None } else {
                // SAFETY: this device requires a current OpenGL 4.5 core context.
                Some(MultiDrawFns {
                    arrays: unsafe { std::mem::transmute::<*const std::ffi::c_void, unsafe extern "system" fn(u32, *const std::ffi::c_void, i32, i32)>(arrays) },
                    elements: unsafe { std::mem::transmute::<*const std::ffi::c_void, unsafe extern "system" fn(u32, u32, *const std::ffi::c_void, i32, i32)>(elements) },
                })
            }
        } else { None };
        let max_color_attachments_cap = unsafe {
            let attachments = gl.get_parameter_i32(glow::MAX_COLOR_ATTACHMENTS).max(1) as u32;
            let draw_buffers = gl.get_parameter_i32(glow::MAX_DRAW_BUFFERS).max(1) as u32;
            attachments.min(draw_buffers)
        };
        let max_samples_cap = unsafe { gl.get_parameter_i32(glow::MAX_SAMPLES).max(1) as u32 };
        let sample_zero_4x = if max_samples_cap >= 4 {
            probe_sample_zero_4x(&gl, &display, framebuffer)
        } else { None };
        log::info!("created native OpenGL device: renderer={name} version={}", unsafe { gl.get_parameter_string(glow::VERSION) });
        Ok(Self {
            binding_cache: RefCell::new(crate::bindings::Cache::default()),
            index_rebase: RefCell::new(crate::indirect::IndexRebase::default()),
            gl,
            context,
            parking,
            parking_is_current: Cell::new(true),
            display,
            config,
            view_texture,
            #[cfg(target_os = "android")]
            program_resource,
            indirect_count,
            multi_draw,
            draw_run_plans: Vec::new(),
            adapter: AdapterInfo {
                backend: BackendKind::OpenGl,
                name,
                vendor_id: 0,
                device_id: 0,
                capabilities: BackendCapabilities {
                    surface: true,
                    cpu_visible_memory: true,
                    gpu_only_memory: true,
                },
            },
            vao,
            framebuffer,
            buffers: Registry::default(),
            textures: Registry::default(),
            views: Registry::default(),
            texture_aliases: HashMap::new(),
            samplers: Registry::default(),
            layouts: Registry::default(),
            sets: Registry::default(),
            pipeline_layouts: Registry::default(),
            shaders: Registry::default(),
            passes: Registry::default(),
            pipelines: Registry::default(),
            programs: HashMap::new(),
            encoders: Registry::default(),
            surfaces: Registry::default(),
            swapchains: Registry::default(),
            pending: VecDeque::new(),
            wakes: crate::wake::Wakes::default(),
            pending_gpu_work: VecDeque::new(),
            reusable_gpu_queries: Vec::new(),
            gpu_work_samples: Vec::new(),
            completed_frame_probes: VecDeque::new(),
            last_frame_gpu_timestamps: None,
            submitted: 0,
            completed: 0,
            generation: NEXT_DEVICE.fetch_add(1, Ordering::Relaxed),
            uniform_alignment,
            storage_alignment,
            binding_limits,
            texture_array_limits,
            max_color_attachments_cap,
            max_samples_cap,
            sample_zero_4x,
            compute,
            #[cfg(target_os = "windows")]
            _bootstrap: bootstrap,
        })
    }
    /// Renderer string returned by the selected native OpenGL driver.
    pub fn adapter_name(&self) -> &str {
        &self.adapter.name
    }
    /// Driver identity; PCI IDs are unavailable through the native GL interface.
    pub fn adapter_info(&self) -> &AdapterInfo {
        &self.adapter
    }
    pub(crate) fn check(&self) -> Result<()> {
        // SAFETY: this graphics owner keeps its device context current.
        let error = unsafe { self.gl.get_error() };
        if error == glow::NO_ERROR {
            Ok(())
        } else {
            Err(Error::Backend(format!("OpenGL error 0x{error:04x}")))
        }
    }
    pub(crate) fn park(&self) -> Result<()> {
        if self.parking_is_current.get() {
            return Ok(());
        }
        self.context.make_current(&self.parking).map_err(native)?;
        self.parking_is_current.set(true);
        Ok(())
    }

    pub(crate) fn make_window_current(&self, window: &Surface<WindowSurface>) -> Result<()> {
        self.context.make_current(window).map_err(native)?;
        self.parking_is_current.set(false);
        Ok(())
    }
    /// Records native GPU timestamps on the existing GL command stream.
    /// Completed probes are recycled without requiring a graphics flush.
    /// Begin a native GL_TIMESTAMP window at the current command-stream point.
    /// Query creation and availability polling never wait for GPU completion.
    pub(crate) fn begin_gpu_work(
        &mut self,
        tag: GpuTimestampTag,
    ) -> Result<Option<(GpuTimestampTag, glow::NativeQuery, glow::NativeQuery)>> {
        Ok(self.begin_frame_probe()?.map(|(start, end)| (tag, start, end)))
    }

    // Share the existing bounded timer-query pool with native offscreen probes.
    pub(crate) fn begin_frame_probe(&mut self) -> Result<Option<(glow::NativeQuery, glow::NativeQuery)>> {
        if cfg!(target_os = "android") {
            return Ok(None);
        }
        self.park()?;
        self.retire_gpu_work();
        if self.pending_gpu_work.len() >= 64 {
            return Ok(None);
        }
        let queries = match self.reusable_gpu_queries.pop() {
            Some(pair) => Some(pair),
            None => match unsafe { self.gl.create_query() } {
                Ok(start) => match unsafe { self.gl.create_query() } {
                    Ok(end) => Some((start, end)),
                    Err(_) => {
                        // SAFETY: The query is unsubmitted and belongs to the current context.
                        unsafe { self.gl.delete_query(start) };
                        None
                    }
                },
                Err(_) => None,
            },
        };
        let Some((start, end)) = queries else {
            return Ok(None);
        };
        // SAFETY: These slots have no outstanding GPU users.
        unsafe { self.gl.query_counter(start, glow::TIMESTAMP) };
        Ok(Some((start, end)))
    }

    /// Finish a GPU work window. The result remains pending until nonblocking
    /// GL_QUERY_RESULT_AVAILABLE polling confirms it has completed.
    pub(crate) fn finish_gpu_work(
        &mut self,
        probe: Option<(GpuTimestampTag, glow::NativeQuery, glow::NativeQuery)>,
        succeeded: bool,
    ) {
        if let Some((tag, start, end)) = probe {
            // SAFETY: The current context recorded the matching start probe.
            unsafe { self.gl.query_counter(end, glow::TIMESTAMP) };
            self.pending_gpu_work
                .push_back((succeeded.then_some(ProbeTarget::Work(tag)), start, end));
        }
    }

    pub(crate) fn end_frame_probe(&self, probe: Option<(glow::NativeQuery, glow::NativeQuery)>) {
        if let Some((_, end)) = probe {
            // SAFETY: The start and end belong to the same current GL context.
            unsafe { self.gl.query_counter(end, glow::TIMESTAMP) };
        }
    }

    pub(crate) fn finish_frame_probe(
        &mut self, probe: Option<(glow::NativeQuery, glow::NativeQuery)>,
        submission: Option<SubmissionId>,
    ) {
        if let Some((start, end)) = probe {
            self.pending_gpu_work.push_back((submission.map(ProbeTarget::Frame), start, end));
        }
    }

    pub(crate) fn profile_gpu_work<T>(
        &mut self,
        tag: GpuTimestampTag,
        work: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let probe = self.begin_gpu_work(tag)?;
        let result = work(self);
        self.finish_gpu_work(probe, result.is_ok());
        result
    }

    pub(crate) fn drain_profiled_gpu_work(
        &mut self,
        output: &mut Vec<GpuTimestampSample>,
    ) -> Result<()> {
        self.park()?;
        self.retire_gpu_work();
        output.append(&mut self.gpu_work_samples);
        Ok(())
    }

    fn retire_gpu_work(&mut self) {
        let mut index = 0;
        while index < self.pending_gpu_work.len() {
            let (_, _, end) = self.pending_gpu_work[index];
            // SAFETY: Query availability is non-blocking; only completed
            // timestamps are read through GL_QUERY_RESULT.
            let available = unsafe {
                self.gl
                    .get_query_parameter_u32(end, glow::QUERY_RESULT_AVAILABLE)
            } != 0;
            if !available {
                index += 1;
                continue;
            }
            let Some((tag, start, end)) = self.pending_gpu_work.remove(index) else {
                continue;
            };
            // SAFETY: The available end query follows the earlier start query
            // on the same ordered GL context, so both results have completed.
            let mut first = 0_u64;
            let mut last = 0_u64;
            // SAFETY: glow 0.16 exposes 64-bit query results via the
            // _with_offset entry point, where the offset is an ordinary
            // pointer when GL_QUERY_BUFFER is unbound. The end query is
            // already available and both output addresses are valid u64.
            unsafe {
                self.gl.bind_buffer(glow::QUERY_BUFFER, None);
                self.gl.get_query_parameter_u64_with_offset(
                    start,
                    glow::QUERY_RESULT,
                    (&raw mut first) as usize,
                );
                self.gl.get_query_parameter_u64_with_offset(
                    end,
                    glow::QUERY_RESULT,
                    (&raw mut last) as usize,
                );
            }
            match tag {
                Some(ProbeTarget::Work(tag)) => self.gpu_work_samples.push(GpuTimestampSample {
                    tag,
                    duration_ticks: last.wrapping_sub(first),
                    frequency_hz: 1_000_000_000,
                }),
                Some(ProbeTarget::Frame(id)) if last >= first => {
                    let sample = FrameGpuTimestamps {
                        duration_ticks: last - first,
                        frequency: 1_000_000_000,
                    };
                    self.last_frame_gpu_timestamps = Some(sample);
                    if self.completed_frame_probes.len() >= 128 {
                        self.completed_frame_probes.pop_front();
                    }
                    self.completed_frame_probes.push_back((id, sample));
                }
                _ => {}
            }
            self.reusable_gpu_queries.push((start, end));
        }
    }

    pub(crate) fn signal(&mut self) -> Result<SubmissionId> {
        self.retire()?;
        let serial = self
            .submitted
            .checked_add(1)
            .ok_or_else(|| Error::Unavailable("OpenGL submission IDs exhausted".into()))?;
        // SAFETY: fence covers prior commands on the graphics owner's current context.
        let fence =
            unsafe { self.gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) }.map_err(native)?;
        unsafe {
            self.gl.flush();
        }
        self.submitted = serial;
        self.pending.push_back((serial, fence));
        Ok(SubmissionId::from_parts(serial, self.generation))
    }
    fn retire(&mut self) -> Result<()> {
        self.park()?;
        while let Some((serial, fence)) = self.pending.front() {
            // SAFETY: only this owner polls and deletes its pending sync objects.
            let status = unsafe { self.gl.client_wait_sync(*fence, 0, 0) };
            if status == glow::TIMEOUT_EXPIRED {
                break;
            }
            if status == glow::WAIT_FAILED {
                return Err(Error::Backend("OpenGL GPU fence wait failed".into()));
            }
            self.completed = *serial;
            if let Some((serial, fence)) = self.pending.pop_front() {
                // The waiter may still be inside glClientWaitSync. Only
                // delete the shared handle once its native call has returned.
                if !self.wakes.retire(serial) {
                    unsafe { self.gl.delete_sync(fence); }
                }
            }
        }
        self.wakes.collect(&self.gl);
        Ok(())
    }
    /// Whether earlier work remains in flight.
    /// # Errors
    /// Returns native completion errors.
    pub fn poll_gpu_work(&mut self) -> Result<bool> {
        self.retire()?;
        Ok(!self.pending.is_empty())
    }
    /// Retires completed fences without releasing application-owned resources.
    ///
    /// Moderate pressure trims command storage. Aggressive pressure also compacts CPU registries
    /// without changing
    /// live resource IDs. Native storage placement and fragmentation remain driver-managed.
    /// # Errors
    /// Returns native completion errors.
    pub fn trim_memory(&mut self, level: MemoryTrimLevel) -> Result<()> {
        self.retire()?;
        if level == MemoryTrimLevel::Light { self.draw_run_plans.retain(|plan| plan.is_live()); }
        else { self.draw_run_plans.clear(); }
        if level != MemoryTrimLevel::Light {
            for commands in self.encoders.values_mut() {
                commands.shrink_to_fit();
            }
            // Collect query pairs only after the driver reports both results
            // are available. The open and still-pending probes are not pooled.
            self.retire_gpu_work();
            let retain = usize::from(level == MemoryTrimLevel::Moderate);
            while self.reusable_gpu_queries.len() > retain {
                let (start, end) = self.reusable_gpu_queries.pop().expect("nonempty completed query pool");
                // SAFETY: the currently parked context owns these idle queries.
                unsafe {
                    self.gl.delete_query(start);
                    self.gl.delete_query(end);
                }
            }
        }
        if level == MemoryTrimLevel::Aggressive {
            self.trim_registries();
            self.pending.shrink_to_fit();
            self.reusable_gpu_queries.shrink_to_fit();
        }
        Ok(())
    }

    fn trim_registries(&mut self) {
        self.buffers.trim();
        self.textures.trim();
        self.views.trim();
        self.samplers.trim();
        self.layouts.trim();
        self.sets.trim();
        self.pipeline_layouts.trim();
        self.shaders.trim();
        self.passes.trim();
        self.pipelines.trim();
        self.programs.shrink_to_fit();
        self.encoders.trim();
        self.surfaces.trim();
        self.swapchains.trim();
    }
}
impl Backend for OpenGlDevice {
    const BACKEND_KIND: BackendKind = BackendKind::OpenGl;

    fn adapter_name(&self) -> &str {
        self.adapter_name()
    }
}
impl SubmissionDevice for OpenGlDevice {
    fn checkpoint_ordered_queue(&mut self, _stage: GpuWorkStage) -> Result<SubmissionId> {
        self.park()?;
        self.signal()
    }

    fn wait_queue_idle(&mut self) -> Result<()> {
        self.park()?;
        // SAFETY: explicit queue completion runs on the owner context; ordinary dispatch
        // and drawing remain asynchronous and never call this completion gate.
        unsafe {
            self.gl.finish();
        }
        self.retire()?;
        self.check()
    }
    fn async_capabilities(&self) -> AsyncCapabilities {
        AsyncCapabilities {
            threading_mode: ThreadingMode::OwnerThreadOnly,
            async_submission: true,
            async_wait: false,
            async_presentation: true,
        }
    }
    fn submit_deferred(&mut self, encoder: CommandEncoderId) -> Result<SubmissionId> {
        self.execute_encoder(encoder)?;
        self.signal()
    }
    fn poll_submission(&mut self, id: SubmissionId) -> Result<SubmissionStatus> {
        if id.generation() != self.generation || id.index() == 0 || id.index() > self.submitted {
            return Err(Error::InvalidInput(
                "unknown or foreign OpenGL submission".into(),
            ));
        }
        self.retire()?;
        Ok(if id.index() <= self.completed {
            SubmissionStatus::Complete
        } else {
            SubmissionStatus::Pending
        })
    }
    fn request_submission_ready(
        &mut self, id: SubmissionId, callback: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<bool> {
        if SubmissionDevice::poll_submission(self, id)? == SubmissionStatus::Complete {
            callback();
            return Ok(true);
        }
        if self.wakes.unavailable() {
            return Ok(false);
        }
        if !self.wakes.initialized() {
            #[cfg(windows)]
            let window = Some(self._bootstrap.window_handle()?);
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let window = None;
            let attributes = ContextAttributesBuilder::new()
                .with_context_api(context_api())
                .with_sharing(&self.context)
                .build(window);
            // SAFETY: the same live config/display and a shared context;
            // the new context and its independent pbuffer are not current.
            let created = unsafe {
                self.display.create_context(&self.config, &attributes)
                    .and_then(|context| {
                        self.display.create_pbuffer_surface(&self.config,
                            &SurfaceAttributesBuilder::<PbufferSurface>::new().build(one(), one()))
                            .map(|surface| (context, surface))
                    })
            };
            match created {
                Ok((context, surface)) => self.wakes.start(context, surface, self.display.clone()),
                Err(error) => {
                    log::debug!("OpenGL shared wait context unavailable: {error}");
                    self.wakes.disable();
                }
            }
        }
        let fence = self.pending.iter().find(|(serial, _)| *serial == id.index())
            .map(|(_, fence)| *fence)
            .ok_or_else(|| Error::Backend("OpenGL pending wake fence missing".into()))?;
        Ok(self.wakes.register(id.index(), fence, callback))
    }

    fn poll_submission_with_frame_timestamps(&mut self, id: SubmissionId)
        -> Result<(SubmissionStatus, Option<FrameGpuTimestamps>)> {
        let status = SubmissionDevice::poll_submission(self, id)?;
        if status != SubmissionStatus::Complete {
            return Ok((status, None));
        }
        self.retire_gpu_work();
        let sample = self.completed_frame_probes.iter().position(|(key, _)| *key == id)
            .and_then(|index| self.completed_frame_probes.remove(index)).map(|(_, sample)| sample);
        Ok((status, sample))
    }

    fn wait_submission(&mut self, id: SubmissionId) -> Result<()> {
        if id.generation() != self.generation || id.index() == 0 || id.index() > self.submitted {
            return Err(Error::InvalidInput(
                "unknown or foreign OpenGL submission".into(),
            ));
        }
        loop {
            self.retire()?;
            if id.index() <= self.completed {
                return Ok(());
            }
            let (_, fence) = self
                .pending
                .front()
                .ok_or_else(|| Error::Backend("OpenGL pending submission fence missing".into()))?;
            // Block in the driver for at most 1 ms instead of busy-polling with yield_now.
            // signal() already flushed the commands that produce this fence.
            let status = unsafe { self.gl.client_wait_sync(*fence, 0, 1_000_000) };
            if status == glow::WAIT_FAILED {
                return Err(Error::Backend("OpenGL GPU fence wait failed".into()));
            }
        }
    }
}
impl DiagnosticsDevice for OpenGlDevice {
    fn frame_gpu_timestamps_supported(&self) -> bool {
        // This backend requires desktop GL 4.5; timestamp queries are core.
        !cfg!(target_os = "android")
    }

    fn last_frame_gpu_timestamps(&mut self) -> Result<Option<FrameGpuTimestamps>> {
        self.park()?;
        self.retire_gpu_work();
        Ok(self.last_frame_gpu_timestamps)
    }

    fn resource_stats(&self) -> ResourceStats {
        let binding_mirror_bytes = self
            .sets
            .values()
            .flat_map(|set| &set.mirrors)
            .map(|mirror| mirror.size)
            .sum::<u64>();
        let bytes = self
            .buffers
            .values()
            .map(|buffer| buffer.native_size as u64)
            .sum::<u64>()
            + self.textures.values().map(Texture::bytes).sum::<u64>()
            + binding_mirror_bytes;
        ResourceStats {
            memory_accounting: MemoryAccounting::ResourceSizes,
            binding_mirror_bytes,
            buffers: self.buffers.len(),
            textures: self.textures.len(),
            texture_views: self.views.len(),
            samplers: self.samplers.len(),
            bind_group_layouts: self.layouts.len(),
            bind_groups: self.sets.len(),
            pipeline_layouts: self.pipeline_layouts.len(),
            shader_modules: self.shaders.len(),
            render_passes: self.passes.len(),
            render_pipelines: self.pipelines.len(),
            command_encoders: self.encoders.len(),
            submissions: self.pending.len(),
            surfaces: self.surfaces.len(),
            swapchains: self.swapchains.len(),
            allocated_bytes: bytes,
            reserved_bytes: bytes,
            ..ResourceStats::default()
        }
    }
}
impl TextureTransferDevice for OpenGlDevice {
    fn supports_transfer_timestamps(&self) -> bool {
        false
    }
    fn last_texture_transfer_time(&self) -> Option<Duration> {
        None
    }
    fn wait_texture_transfers(&mut self) -> Result<()> {
        let id = self.signal()?;
        SubmissionDevice::wait_submission(self, id)
    }
    fn read_texture(&mut self, id: TextureId) -> Result<TextureReadback> {
        self.readback(id)
    }
}
impl Drop for OpenGlDevice {
    fn drop(&mut self) {
        // Join before destroying the shared syncs, display or bootstrap HWND.
        self.wakes.shutdown();
        if let Err(error) = self.park() {
            log::warn!("OpenGL cleanup context failed: {error}");
            return;
        }
        self.wakes.collect(&self.gl);
        // SAFETY: context is current; release each remaining owned GL object once.
        unsafe {
            self.gl.finish();
            self.compute.clear(&self.gl);
            self.index_rebase.get_mut().destroy(&self.gl);
            for (_, fence) in &self.pending {
                self.gl.delete_sync(*fence);
            }
            for (_, start, end) in &self.pending_gpu_work {
                self.gl.delete_query(*start);
                self.gl.delete_query(*end);
            }
            for (start, end) in &self.reusable_gpu_queries {
                self.gl.delete_query(*start);
                self.gl.delete_query(*end);
            }
            for program in self.programs.values() {
                self.gl.delete_program(program.native);
            }
            for shader in self.shaders.values() {
                self.gl.delete_shader(shader.native);
            }
            for set in self.sets.values() {
                for buffer in &set.mirrors {
                    self.gl.delete_buffer(buffer.native);
                }
            }
            for sampler in self.samplers.values() {
                self.gl.delete_sampler(*sampler);
            }
            for view in self.views.values() {
                if !view.alias {
                    self.gl.delete_texture(view.native);
                }
            }
            for (&native, alias) in &self.texture_aliases {
                if !alias.source_alive {
                    self.gl.delete_texture(native);
                }
            }
            for texture in self.textures.values() {
                self.gl.delete_texture(texture.native);
            }
            for buffer in self.buffers.values() {
                self.gl.delete_buffer(buffer.native);
            }
            for chain in self.swapchains.values() {
                self.gl.delete_texture(chain.color);
                self.gl.delete_framebuffer(chain.framebuffer);
            }
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_framebuffer(self.framebuffer);
        }
    }
}

// Test-only native connection. The test never maps a window and is run inside
// an independent XWayland session; there is no production X11 dependency here.
#[cfg(all(test, target_os = "linux"))]
mod native_memory_tests {
    use super::*;
    use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
    use std::ptr::NonNull;
    use raw_window_handle::{XlibDisplayHandle, XlibWindowHandle};

    #[link(name = "X11")]
    unsafe extern "C" {
        fn XOpenDisplay(name: *const c_char) -> *mut c_void;
        fn XDefaultScreen(display: *mut c_void) -> c_int;
        fn XRootWindow(display: *mut c_void, screen: c_int) -> c_ulong;
        fn XCreateSimpleWindow(display: *mut c_void, parent: c_ulong, x: c_int, y: c_int,
            width: c_uint, height: c_uint, border_width: c_uint, border: c_ulong, background: c_ulong) -> c_ulong;
        fn XDestroyWindow(display: *mut c_void, window: c_ulong) -> c_int;
        fn XCloseDisplay(display: *mut c_void) -> c_int;
    }

    struct Fixture {
        display: NonNull<c_void>,
        window: c_ulong,
        screen: c_int,
    }

    impl Fixture {
        fn new() -> Self {
            assert!(std::env::var_os("NOVA_GFX_TEST_PRIVATE_X11").is_some(),
                "use an isolated XWayland session");
            // SAFETY: the fixture owns this display and a never-mapped window.
            let display = NonNull::new(unsafe { XOpenDisplay(std::ptr::null()) }).expect("test-only X11");
            let screen = unsafe { XDefaultScreen(display.as_ptr()) };
            let parent = unsafe { XRootWindow(display.as_ptr(), screen) };
            let window = unsafe { XCreateSimpleWindow(display.as_ptr(), parent, 0, 0, 32, 32, 0, 0, 0) };
            assert_ne!(window, 0);
            Self { display, window, screen }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // SAFETY: the OpenGL device has already been dropped.
            unsafe { XDestroyWindow(self.display.as_ptr(), self.window); XCloseDisplay(self.display.as_ptr()); }
        }
    }

    #[test]
    #[ignore = "requires an isolated XWayland session and OpenGL 4.5 hardware"]
    fn memory_trim_releases_completed_queries_and_preserves_open_probes() {
        let fixture=Fixture::new();
        // SAFETY: the fixture outlives the device and owns its live display/window.
        let mut device=unsafe { OpenGlDevice::new(&DeviceDescriptor::default(),
            RawDisplayHandle::Xlib(XlibDisplayHandle::new(Some(fixture.display),fixture.screen)),
            RawWindowHandle::Xlib(XlibWindowHandle::new(fixture.window))) }.expect("OpenGL 4.5 EGL device");
        eprintln!("GL_TRIM_ADAPTER={}",device.adapter_name());
        // Populate the native timer-query cache with genuinely completed query pairs.
        for batch_id in 1..=12 {
            let tag=GpuTimestampTag {batch_id,stage:GpuTimestampStage::Raster};
            // SAFETY: current context owns these native objects, with issued timestamps.
            unsafe {
                let start=device.gl.create_query().unwrap();
                let end=device.gl.create_query().unwrap();
                device.gl.query_counter(start,glow::TIMESTAMP);
                device.gl.query_counter(end,glow::TIMESTAMP);
                device.pending_gpu_work.push_back((Some(ProbeTarget::Work(tag)),start,end));
            }
        }
        SubmissionDevice::wait_queue_idle(&mut device).unwrap();
        device.retire_gpu_work();
        assert_eq!(device.reusable_gpu_queries.len(),12);
        assert_eq!(device.gpu_work_samples.len(),12);
        let probe=device.begin_gpu_work(GpuTimestampTag{batch_id:13,stage:GpuTimestampStage::Raster}).unwrap();
        assert!(probe.is_some());
        device.trim_memory(MemoryTrimLevel::Moderate).unwrap();
        assert_eq!(device.reusable_gpu_queries.len(),1);
        device.trim_memory(MemoryTrimLevel::Aggressive).unwrap();
        assert!(device.reusable_gpu_queries.is_empty());
        assert_eq!(device.gpu_work_samples.len(),12);
        // The open probe was not reusable or idle. Its timed command must still complete.
        device.finish_gpu_work(probe,true);
        SubmissionDevice::wait_queue_idle(&mut device).unwrap();
        device.retire_gpu_work();
        assert_eq!(device.gpu_work_samples.len(),13);
        let probe=device.begin_gpu_work(GpuTimestampTag{batch_id:14,stage:GpuTimestampStage::Raster}).unwrap();
        assert!(probe.is_some());
        device.finish_gpu_work(probe,true);
        SubmissionDevice::wait_queue_idle(&mut device).unwrap();
        device.retire_gpu_work();
        assert_eq!(device.gpu_work_samples.len(),14);
        assert_eq!(device.reusable_gpu_queries.len(),1);
        device.trim_memory(MemoryTrimLevel::Aggressive).unwrap();
        assert!(device.reusable_gpu_queries.is_empty());
        assert_eq!(device.gpu_work_samples.len(),14);
    }
}
