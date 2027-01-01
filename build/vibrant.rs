use gfx_shader_build::{
    BackendKind, BackendSelection, Dx12ArtifactPolicy, MslVersion, Shader, ShaderSet, ShaderStage,
};
use std::path::Path;

// Match the baseline in Cargo.toml plus the optional app renderers. Use the
// Cargo target, not cfg!(windows), so cross builds select the target's shaders.
fn shader_backends(target_os: &str) -> BackendSelection {
    BackendSelection::Only(match target_os {
        "windows" => &[
            BackendKind::Dx11,
            #[cfg(feature = "gpui-windows-dx12")]
            BackendKind::Dx12,
            #[cfg(feature = "gpui-windows-vulkan")]
            BackendKind::Vulkan,
            #[cfg(feature = "gpui-opengl")]
            BackendKind::OpenGl,
        ],
        "linux" => &[
            BackendKind::Vulkan,
            #[cfg(feature = "gpui-opengl")]
            BackendKind::OpenGl,
        ],
        "android" | "freebsd" => &[BackendKind::Vulkan],
        "macos" => &[BackendKind::Metal],
        _ => &[],
    })
}

pub fn compile() {
    let engine = Path::new("crates/gpui/gpui_3d/src");
    let effects = engine.join("scene_view/effects");
    let world = Path::new("src/ui/window/map_viewer/world3d/rendering");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").expect("Cargo target OS");
    let mut shaders = ShaderSet::new("vibrant")
        .compress_dx11()
        .backend_selection(shader_backends(&target_os))
        .dx12_artifact_policy(Dx12ArtifactPolicy::RequireBytecode)
        .shader(
            Shader::new("vibrant_fog")
                .msl_version(MslVersion::V2_0)
                .wgsl_file(effects.join("frame.wgsl"))
                .wgsl_file(effects.join("froxel_inject.wgsl"))
                .wgsl_file(world.join("atmosphere.wgsl"))
                .wgsl_file(world.join("fog.wgsl"))
                .entry("cs_froxel_inject", ShaderStage::Compute),
        );
    for (entry, ms, froxel) in [
        ("fs_effects", false, false),
        ("fs_effects_ms", true, false),
        ("fs_effects_froxel", false, true),
        ("fs_effects_froxel_ms", true, true),
    ] {
        let shader = Shader::new(entry)
            .wgsl_file(engine.join("pbr.wgsl"))
            .wgsl_file(effects.join("frame.wgsl"))
            .wgsl_file(effects.join(if ms {
                "screen_depth_ms.wgsl"
            } else {
                "screen_depth.wgsl"
            }))
            .wgsl_file(effects.join("screen.wgsl"))
            .wgsl_file(world.join("atmosphere.wgsl"))
            .wgsl_file(world.join("vibrant.wgsl"))
            .wgsl_file(effects.join(if froxel {
                "froxel_composite.wgsl"
            } else {
                "screen_fog.wgsl"
            }));
        shaders = shaders.shader(shader.entry(entry, ShaderStage::Fragment));
    }
    // The Windows shader compiler exceeds the default executable stack
    // when lowering the MSAA + froxel + layered surface variant.
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || shaders.emit().expect("compile World3D environment shaders"))
        .expect("start shader compiler")
        .join()
        .expect("finish shader compiler");
}
