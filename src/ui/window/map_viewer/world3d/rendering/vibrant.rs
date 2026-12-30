use gfx_core::{BackendKind, EmbeddedShader};

#[allow(dead_code)]
mod artifacts {
    include!(concat!(env!("OUT_DIR"), "/shaders_bytes.rs"));
}

pub(super) struct Vibrant;

impl gpui_3d::ScreenShader for Vibrant {
    const LAYERED_SURFACES: bool = true;

    fn lookup(backend: BackendKind, entry: &str) -> Option<EmbeddedShader> {
        match backend {
            #[cfg(target_os = "windows")]
            BackendKind::Dx11 => artifacts::vibrant_dx11_shader(entry),
            #[cfg(target_os = "windows")]
            BackendKind::Dx12 => artifacts::vibrant_dx12_shader(entry),
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            BackendKind::OpenGl => artifacts::vibrant_opengl_shader(entry),
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
            BackendKind::Vulkan => artifacts::vibrant_vulkan_shader(entry),
            #[cfg(target_os = "macos")]
            BackendKind::Metal => artifacts::vibrant_metal_shader(entry),
            _ => None,
        }
    }
}
