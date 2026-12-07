#![cfg(target_os = "android")]

mod activity;
#[cfg(all(target_os = "android", feature = "app-ui"))]
mod credentials;
#[cfg(all(target_os = "android", feature = "app-ui"))]
mod packages;
mod preview;

use std::{
    cell::RefCell,
    ffi::{CString, c_char, c_void},
    num::NonZeroU32,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::NonNull,
};

use gfx_core::{ClearColor, Format, ShaderStage, SurfaceConfig};
use gfx_opengl::GlesSurface;
use gfx_shader::compile_wgsl_to_spirv;
use gfx_vulkan::{VulkanTriangle, VulkanTriangleConfig};
use raw_window_handle::{
    AndroidNdkWindowHandle, DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle,
    WindowHandle,
};

#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_fromSurface(env: *mut c_void, surface: *mut c_void) -> *mut c_void;
    fn ANativeWindow_release(window: *mut c_void);
}

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(priority: i32, tag: *const c_char, text: *const c_char) -> i32;
}

struct NativeWindow(NonNull<c_void>);

impl HasWindowHandle for NativeWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: the owned ANativeWindow reference lives as long as self.
        Ok(unsafe { WindowHandle::borrow_raw(AndroidNdkWindowHandle::new(self.0).into()) })
    }
}

impl HasDisplayHandle for NativeWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::android())
    }
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        // SAFETY: this releases the owned reference acquired from Java Surface.
        unsafe { ANativeWindow_release(self.0.as_ptr()) };
    }
}

enum Renderer<'a> {
    Gles(GlesSurface<'a>, i32, i32),
    Vulkan(Box<VulkanTriangle>),
}

impl Renderer<'_> {
    fn present(&mut self) -> Result<String, String> {
        match self {
            Self::Gles(renderer, w, h) => renderer.present(*w, *h),
            Self::Vulkan(renderer) => {
                for _ in 0..8 {
                    renderer
                        .draw_triangle(ClearColor {
                            red: 0.027,
                            green: 0.065,
                            blue: 0.114,
                            alpha: 1.0,
                        })
                        .map_err(to_string)?;
                    if renderer.metrics().submitted_frames != 0 {
                        return Ok("Nova Vulkan".into());
                    }
                }
                Err("Vulkan swapchain never acquired a frame".into())
            }
        }
    }
}

fn to_string(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn vulkan(window: &NativeWindow, width: u32, height: u32) -> Result<VulkanTriangle, String> {
    let wgsl = include_str!("triangle.wgsl");
    let vertex = compile_wgsl_to_spirv(wgsl, ShaderStage::Vertex, "vs_main").map_err(to_string)?;
    let fragment =
        compile_wgsl_to_spirv(wgsl, ShaderStage::Fragment, "fs_main").map_err(to_string)?;
    let mut errors = Vec::new();
    for format in [Format::Rgba8Unorm, Format::Bgra8Unorm] {
        let surface_config = SurfaceConfig::new(width, height, format).map_err(to_string)?;
        match VulkanTriangle::new(
            window,
            &VulkanTriangleConfig {
                application_name: "BMCBL Android Preview".into(),
                surface_config,
                vertex_shader: vertex.clone(),
                fragment_shader: fragment.clone(),
            },
        ) {
            Ok(renderer) => return Ok(renderer),
            Err(error) => errors.push(format!("{format:?}: {error}")),
        }
    }
    Err(errors.join("; "))
}

fn log(priority: i32, value: &str) {
    if let Ok(value) = CString::new(value.replace('\0', " ")) {
        // SAFETY: Android log copies both NUL-terminated strings during the call.
        unsafe { __android_log_write(priority, c"BMCBLAndroid".as_ptr(), value.as_ptr()) };
    }
}

struct Session {
    // Drop order matters even when the owner thread exits unexpectedly.
    _renderer: Renderer<'static>,
    _window: Box<NativeWindow>,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

fn release() {
    SESSION.with(|slot| drop(slot.borrow_mut().take()));
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_PreviewActivity_nativeOpen(
    env: *mut c_void,
    _class: *mut c_void,
    surface: *mut c_void,
    backend: i32,
    width: i32,
    height: i32,
) -> i32 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        release();
        let w = u32::try_from(width)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or("invalid width")?;
        let h = u32::try_from(height)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or("invalid height")?;
        if surface.is_null() {
            return Err("missing Android Surface".into());
        }
        // SAFETY: JNI passes its current JNIEnv and a local android.view.Surface reference.
        let raw = unsafe { ANativeWindow_fromSurface(env, surface) };
        let window = Box::new(NativeWindow(
            NonNull::new(raw).ok_or("missing ANativeWindow")?,
        ));
        let pointer = NonNull::from(window.as_ref());
        // SAFETY: the allocation remains at a stable address when the Box
        // moves into Session. Session drops the renderer before the Box.
        let handle = unsafe { pointer.as_ref() };
        let mut renderer = match backend {
            0 => Renderer::Gles(GlesSurface::new(handle, w, h)?, width, height),
            1 => Renderer::Vulkan(Box::new(vulkan(handle, w.get(), h.get())?)),
            _ => return Err("unknown backend".into()),
        };
        let name = renderer.present()?;
        SESSION.with(|slot| {
            *slot.borrow_mut() = Some(Session {
                _renderer: renderer,
                _window: window,
            })
        });
        log(
            4,
            &format!("presented backend={backend} {name} size={width}x{height}"),
        );
        Ok::<(), String>(())
    }));
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            release();
            log(6, &format!("backend={backend}: {error}"));
            1
        }
        Err(_) => {
            release();
            log(6, "native render panic");
            2
        }
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_PreviewActivity_nativeClose(
    _env: *mut c_void,
    _class: *mut c_void,
) {
    if catch_unwind(AssertUnwindSafe(release)).is_err() {
        log(6, "native release panic");
    }
}
