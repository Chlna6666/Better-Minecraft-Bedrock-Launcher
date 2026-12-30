use gfx_shader_build::{
    BackendSelection, Dx12ArtifactPolicy, MslVersion, Shader, ShaderSet, ShaderStage,
};
use std::path::Path;

pub fn compile() {
    let engine = Path::new("crates/gpui/gpui_3d/src");
    let effects = engine.join("scene_view/effects");
    let world = Path::new("src/ui/window/map_viewer/world3d/rendering");
    let mut shaders = ShaderSet::new("vibrant")
        .backend_selection(BackendSelection::Platform)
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
