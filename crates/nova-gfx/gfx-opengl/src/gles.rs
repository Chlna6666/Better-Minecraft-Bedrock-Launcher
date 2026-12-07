//! Minimal Android EGL surface renderer. It is not the desktop OpenGL 4.5 Device.

use std::{ffi::CString, num::NonZeroU32};

use glow::HasContext as _;
use glutin::{
    config::{ConfigSurfaceTypes, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder, PossiblyCurrentContext, Version},
    display::{Display, DisplayApiPreference},
    prelude::*,
    surface::{Surface, SurfaceAttributesBuilder, WindowSurface},
};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

const VERTEX: &str = "#version 300 es
out vec3 color;
const vec2 positions[3] = vec2[3](vec2(0., .65), vec2(-.60, -.55), vec2(.60, -.55));
const vec3 colors[3] = vec3[3](vec3(.20,.77,1.),vec3(.48,.33,1.),vec3(.23,.95,.61));
void main() { gl_Position = vec4(positions[gl_VertexID], 0., 1.); color = colors[gl_VertexID]; }
";
const FRAGMENT: &str = "#version 300 es
precision highp float;
in vec3 color;
out vec4 pixel;
void main() { pixel = vec4(color, 1.); }
";

/// EGL surface and OpenGL ES resources tied to the calling render thread.
pub struct GlesSurface<'window> {
    gl: glow::Context,
    program: glow::NativeProgram,
    vao: glow::NativeVertexArray,
    window: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    _window_lifetime: std::marker::PhantomData<&'window ()>,
}

impl<'window> GlesSurface<'window> {
    /// Opens an Android EGL surface, requesting OpenGL ES 3.0 or later.
    ///
    /// # Errors
    /// Returns an error if EGL, a GLES 3 context, or the shaders are unavailable.
    pub fn new(
        target: &'window (impl HasDisplayHandle + HasWindowHandle),
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<Self, String> {
        let display_handle = target.display_handle().map_err(error)?.as_raw();
        let window_handle = target.window_handle().map_err(error)?.as_raw();
        // SAFETY: target remains borrowed for the lifetime of the EGL surface.
        unsafe {
            let display = Display::new(display_handle, DisplayApiPreference::Egl).map_err(error)?;
            let template = ConfigTemplateBuilder::new()
                .with_surface_type(ConfigSurfaceTypes::WINDOW)
                .compatible_with_native_window(window_handle)
                .build();
            let config = display
                .find_configs(template)
                .map_err(error)?
                .next()
                .ok_or("EGL has no compatible window configuration")?;
            let attrs = ContextAttributesBuilder::new()
                .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
                .build(Some(window_handle));
            let attrs_surface = SurfaceAttributesBuilder::<WindowSurface>::new().build(
                window_handle,
                width,
                height,
            );
            let window = display
                .create_window_surface(&config, &attrs_surface)
                .map_err(error)?;
            let context = display
                .create_context(&config, &attrs)
                .map_err(error)?
                .make_current(&window)
                .map_err(error)?;
            let gl = glow::Context::from_loader_function(|name| {
                CString::new(name).map_or(std::ptr::null(), |name| display.get_proc_address(&name))
            });
            let program = match link(&gl) {
                Ok(program) => program,
                Err(e) => {
                    let _ = context.make_not_current();
                    return Err(e);
                }
            };
            let vao = match gl.create_vertex_array() {
                Ok(vao) => vao,
                Err(e) => {
                    gl.delete_program(program);
                    let _ = context.make_not_current();
                    return Err(e);
                }
            };
            Ok(Self {
                gl,
                program,
                vao,
                window,
                context,
                _window_lifetime: std::marker::PhantomData,
            })
        }
    }

    /// Renders and swaps a diagnostic triangle.
    ///
    /// # Errors
    /// Returns an error if the context, draw, or EGL swap fails.
    pub fn present(&self, width: i32, height: i32) -> Result<String, String> {
        self.context.make_current(&self.window).map_err(error)?;
        // SAFETY: the context and its resources are current on this owner thread.
        unsafe {
            self.gl.viewport(0, 0, width, height);
            self.gl.clear_color(0.027, 0.065, 0.114, 1.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
            self.gl.bind_vertex_array(Some(self.vao));
            self.gl.use_program(Some(self.program));
            self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
            let status = self.gl.get_error();
            if status != glow::NO_ERROR {
                return Err(format!("GLES draw error 0x{status:04x}"));
            }
            self.window.swap_buffers(&self.context).map_err(error)?;
            Ok(self.gl.get_parameter_string(glow::VERSION))
        }
    }
}

impl Drop for GlesSurface<'_> {
    fn drop(&mut self) {
        if self.context.make_current(&self.window).is_ok() {
            // SAFETY: both objects were created in the current context.
            unsafe {
                self.gl.delete_vertex_array(self.vao);
                self.gl.delete_program(self.program);
            }
            let _ = self.context.make_not_current_in_place();
        }
    }
}

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

unsafe fn link(gl: &glow::Context) -> Result<glow::NativeProgram, String> {
    // SAFETY: this helper is called only with the current GLES context.
    unsafe {
        let program = gl.create_program()?;
        let result = (|| {
            for (stage, source) in [
                (glow::VERTEX_SHADER, VERTEX),
                (glow::FRAGMENT_SHADER, FRAGMENT),
            ] {
                let shader = gl.create_shader(stage)?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    let error = gl.get_shader_info_log(shader);
                    gl.delete_shader(shader);
                    return Err(error);
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            Ok(program)
        })();
        if result.is_err() {
            gl.delete_program(program);
        }
        result
    }
}
