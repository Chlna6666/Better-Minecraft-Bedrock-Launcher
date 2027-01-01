//! Compiles the scene-view and offscreen-renderer shaders into embedded backend artifacts.
//!
//! The renderers resolve their shader modules from these generated tables, so creating a scene
//! view or an offscreen renderer never runs the WGSL frontend or the Direct3D compiler.

use gfx_shader_build::{
    BackendSelection, Dx12ArtifactPolicy, MslVersion, Shader, ShaderSet, ShaderStage,
};

#[cfg(feature = "gpui-sidecar")]
#[path = "src/sampled_table_capacity.rs"]
mod sampled_table_capacity;

#[cfg(feature = "gpui-sidecar")]
fn sampled_table_variant(source: &str, textures: &[(&str, &str)], entries: &[&str], capacity: u32) -> Shader {
    // Fixed-size variants allow device-limit selection without runtime
    // shader compilation or variable-descriptor-count requirements.
    let mut code = format!("@group(1) @binding(0) var material_images: binding_array<texture_2d<f32>, {capacity}>;\n");
    let source = source.replace("draw_params", "draw");
    for line in source.lines() {
        if textures.iter().any(|(name, _)| {
            line.trim_start().starts_with("@group(0)") &&
            line.contains(&format!("var {name}:"))
        }) {
            continue;
        }
        code.push_str(line);
        code.push('\n');
    }
    for &(name, field) in textures {
        let mut replaced = 0;
        for operation in ["textureSample", "textureSampleGrad"] {
            let from = format!("{operation}({name},");
            let to = format!("{operation}(material_images[draw.{field}],");
            replaced += code.matches(&from).count();
            code = code.replace(&from, &to);
        }
        assert!(replaced > 0, "bindless texture {name} has no sampling sites");
        assert!(!code.contains(&format!("var {name}:")), "legacy texture declaration survived");
    }
    let mut shader = Shader::new(format!("sampled_table_{}_{capacity}", entries[0])).vulkan_sampled_texture_table();
    for entry in entries {
        let from = format!("fn {entry}(");
        let name = format!("{entry}_bindless_{capacity}");
        assert_eq!(code.matches(&from).count(), 1, "missing or ambiguous fragment entry {entry}");
        code = code.replace(&from, &format!("fn {name}("));
        shader = shader.entry(name, ShaderStage::Fragment);
    }
    shader.wgsl(code)
}

#[cfg(feature = "gpui-sidecar")]
fn layered_voxels() -> Shader {
    // Share the exact shading and UV derivatives with the ordinary 2D path.
    let mut code = concat!(include_str!("src/pbr.wgsl"), "\n",
        include_str!("src/scene_view/voxel.wgsl"), "\n",
        include_str!("src/scene_view/voxel_lighting.wgsl")).to_string();
    for (image, index) in [("albedo_texture", "albedo_index"), ("normal_texture", "normal_index"),
        ("material_texture", "metallic_roughness_index")] {
        let declaration = code.lines().find(|line| line.contains(&format!("var {image}:"))).unwrap().to_owned();
        code = code.replace(&declaration, &declaration.replace("texture_2d<", "texture_2d_array<"));
        let site = format!("textureSampleGrad({image},material_sampler,voxel_tiled_uv(input),");
        assert!(code.contains(&site));
        code = code.replace(&site, &format!("{site}i32(draw.{index}),"));
    }
    code = code.replace("textureSample(albedo_texture, material_sampler, vec2<f32>(0.5, 0.5))",
        "textureSample(albedo_texture, material_sampler, vec2<f32>(0.5, 0.5), i32(draw.albedo_index))");
    let mut shader = Shader::new("layered_voxels").target_os("windows").direct3d_only();
    for entry in ["fs_voxel", "fs_voxel_unmasked", "fs_voxel_capture", "fs_voxel_deferred",
        "fs_voxel_deferred_opaque", "fs_voxel_attributes_opaque", "fs_voxel_surface",
        "fs_voxel_albedo", "fs_voxel_attributes_mrt", "fs_voxel_shadow"] {
        let name = format!("{entry}_layers");
        code = code.replace(&format!("fn {entry}("), &format!("fn {name}("));
        shader = shader.entry(name, ShaderStage::Fragment);
    }
    shader.wgsl(code)
}

fn main() {
    // Standalone games need only the offscreen renderer artifacts. The
    // optional GPUI sidecar generates its extra CSM/Froxel/UI shader set
    // solely when the UI adapter feature is enabled.
    #[cfg(feature = "gpui-sidecar")]
    let screen = |name, multisampled, froxel| {
        let mut shader = Shader::new(name)
            .wgsl_file("src/pbr.wgsl")
            .wgsl_file("src/scene_view/effects/frame.wgsl")
            .wgsl_file(if multisampled {
                "src/scene_view/effects/screen_depth_ms.wgsl"
            } else {
                "src/scene_view/effects/screen_depth.wgsl"
            })
            .wgsl_file("src/scene_view/effects/screen.wgsl")
            .wgsl_file("src/scene_view/effects/default_medium.wgsl")
            .wgsl_file("src/scene_view/effects/default_environment.wgsl")
            .wgsl_file(if froxel {
                "src/scene_view/effects/froxel_composite.wgsl"
            } else {
                "src/scene_view/effects/screen_fog.wgsl"
            });
        if multisampled {
            shader = shader.wgsl_file("src/scene_view/effects/screen_ms_entries.wgsl");
        }
        shader
    };
    let backends = if cfg!(feature = "gpui-shader-backends") {
        BackendSelection::FeaturesWithStubs
    } else {
        BackendSelection::Platform
    };
    let mut shaders = ShaderSet::new("scene_view")
        .compress_dx11()
        .dx12_artifact_policy(Dx12ArtifactPolicy::RequireBytecode)
        .backend_selection(backends);
    if !cfg!(feature = "gpui-shader-backends") || cfg!(feature = "nova-gfx-opengl") {
        shaders = shaders.android_gles_artifacts();
    }
    #[cfg(feature = "gpui-sidecar")]
    {
        println!("cargo:rerun-if-changed=src/sampled_table_capacity.rs");
        // Exercise the same selector in both the build script and runtime.
        let max = *sampled_table_capacity::SAMPLED_TABLE_TIERS.last().unwrap();
        assert_eq!(sampled_table_capacity::sampled_table_capacity(max + sampled_table_capacity::FRAGMENT_GEOMETRY_RESOURCES, max), Some(max));
        for capacity in sampled_table_capacity::SAMPLED_TABLE_TIERS {
            shaders = shaders.shader(sampled_table_variant(
            concat!(include_str!("src/pbr.wgsl"), "\n", include_str!("src/scene_view.wgsl")),
            &[("albedo_texture", "albedo_index"), ("normal_map_texture", "normal_index"),
                ("occlusion_texture", "occlusion_index"), ("metallic_roughness_texture", "metallic_roughness_index")],
            &["fs_main", "fs_main_unmasked", "fs_hdr", "fs_hdr_unmasked", "fs_scene_deferred", "fs_scene_deferred_opaque", "fs_scene_attributes_opaque", "fs_scene_surface", "fs_scene_albedo", "fs_scene_attributes_mrt", "fs_scene_shadow"],
            capacity,
        ))
        .shader(sampled_table_variant(
            concat!(include_str!("src/pbr.wgsl"), "\n", include_str!("src/scene_view/voxel.wgsl"), "\n",
                include_str!("src/scene_view/voxel_lighting.wgsl")),
            &[("albedo_texture", "albedo_index"), ("normal_texture", "normal_index"),
                ("material_texture", "metallic_roughness_index")],
            &["fs_voxel", "fs_voxel_unmasked", "fs_voxel_capture", "fs_voxel_deferred", "fs_voxel_deferred_opaque", "fs_voxel_attributes_opaque", "fs_voxel_surface", "fs_voxel_albedo", "fs_voxel_attributes_mrt", "fs_voxel_shadow"],
            capacity,
        ));
        }
        shaders = shaders.shader(layered_voxels()).shader(
            Shader::new("sidecar_composite")
                .wgsl_file("src/scene_view/sidecar_composite.wgsl")
                .entry("vs_sidecar_composite", ShaderStage::Vertex)
                .entry("fs_sidecar_composite", ShaderStage::Fragment),
        )
        .shader(
            screen("screen_effects", false, false)
                .entry("vs_effects", ShaderStage::Vertex)
                .entry("fs_effects", ShaderStage::Fragment)
                .entry("fs_composite", ShaderStage::Fragment),
        )
        // Same body, but the depth inputs are `texture_multisampled_2d`, so the screen
        // composite can read the multisampled geometry depth directly at sample zero.
        .shader(
            screen("screen_effects_ms", true, false)
                .entry("fs_effects_ms", ShaderStage::Fragment)
                .entry("fs_composite_ms", ShaderStage::Fragment),
        )
        // Depth hierarchy is built by ordered GPU raster passes after the
        // opaque geometry pass. It must use real scene depth, NOT the older
        // approximate 128x128 CPU-box culling Hi-Z used for DrawIndirect.
        .shader(
            Shader::new("ssr_hiz")
                .wgsl_file("src/scene_view/effects/ssr_hiz.wgsl")
                .entry("vs_ssr_hiz", ShaderStage::Vertex)
                .entry("fs_ssr_hiz", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("ssr_hiz_ms")
                .wgsl_file("src/scene_view/effects/ssr_hiz_ms.wgsl")
                .entry("fs_ssr_hiz_ms", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("light_tiles")
                .wgsl(concat!(
                    include_str!("src/scene_view/effects/frame.wgsl"),
                    "\n",
                    include_str!("src/scene_view/effects/tiles.wgsl")
                ))
                .entry("cs_clear_light_tiles", ShaderStage::Compute)
                .entry("cs_light_tiles", ShaderStage::Compute),
        )
        .shader(
            screen("screen_effects_froxel", false, true)
                .entry("fs_effects_froxel", ShaderStage::Fragment),
        )
        .shader(
            screen("screen_effects_froxel_ms", true, true)
                .entry("fs_effects_froxel_ms", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("froxel_inject").msl_version(MslVersion::V2_0)
                .wgsl_file("src/scene_view/effects/frame.wgsl")
                .wgsl_file("src/scene_view/effects/froxel_inject.wgsl")
                .wgsl_file("src/scene_view/effects/default_medium.wgsl")
                .wgsl("@compute @workgroup_size(8,8,4) fn cs_froxel_inject(@builtin(global_invocation_id) id:vec3<u32>){inject_medium(id);}")
                .entry("cs_froxel_inject", ShaderStage::Compute),
        )
        .shader(
            Shader::new("froxel_integrate").msl_version(MslVersion::V2_0)
                .wgsl_file("src/scene_view/effects/froxel_integrate.wgsl")
                .entry("cs_froxel_integrate", ShaderStage::Compute),
        )
        .shader(
            Shader::new("scene_view")
                .wgsl(concat!(
                    include_str!("src/pbr.wgsl"),
                    "\n",
                    include_str!("src/scene_view.wgsl")
                ))
                // The scene-view shader uses the `instance_id` attribute, which MSL 1.2 adds.
                .msl_version(MslVersion::V1_2)
                .entry("vs_main", ShaderStage::Vertex)
                .entry("fs_main", ShaderStage::Fragment)
                .entry("fs_main_unmasked", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("scene_attributes")
                .wgsl(concat!(
                    include_str!("src/pbr.wgsl"),
                    "\n",
                    include_str!("src/scene_view.wgsl")
                ))
                .entry("fs_hdr", ShaderStage::Fragment)
                .entry("fs_hdr_unmasked", ShaderStage::Fragment)
                .entry("fs_scene_deferred", ShaderStage::Fragment)
                .entry("fs_scene_deferred_opaque", ShaderStage::Fragment)
                .entry("fs_scene_attributes_opaque", ShaderStage::Fragment)
                .entry("fs_scene_surface", ShaderStage::Fragment)
                .entry("fs_scene_albedo", ShaderStage::Fragment)
                .entry("fs_scene_attributes_mrt", ShaderStage::Fragment)
                .entry("fs_scene_shadow", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("cull")
                .wgsl_file("src/scene_view/cull.wgsl")
                .entry("cs_cull", ShaderStage::Compute)
                .entry("cs_cull_singletons", ShaderStage::Compute),
        )
        .shader(
            Shader::new("generated_runs")
                .wgsl_file("src/scene_view/generated_runs.wgsl")
                .entry("cs_generated_runs", ShaderStage::Compute)
                .entry("cs_order_draws", ShaderStage::Compute),
        )
        .shader(
            Shader::new("draw_compaction")
                .wgsl_file("src/scene_view/draw_compaction.wgsl")
                .entry("cs_compact_draws", ShaderStage::Compute),
        )
        .shader(
            Shader::new("indexed_draw_compaction")
                .wgsl_file("src/scene_view/indexed_draw_compaction.wgsl")
                .entry("cs_compact_indexed_draws", ShaderStage::Compute),
        )
        .shader(
            Shader::new("hiz")
                .wgsl_file("src/scene_view/hiz.wgsl")
                .entry("cs_hiz_clear", ShaderStage::Compute)
                .entry("cs_hiz_raster_32", ShaderStage::Compute)
                .entry("cs_shadow_raster_32", ShaderStage::Compute)
                .entry("cs_hiz_raster_64", ShaderStage::Compute)
                .entry("cs_shadow_raster_64", ShaderStage::Compute)
                .entry("cs_hiz_raster_128", ShaderStage::Compute)
                .entry("cs_shadow_raster_128", ShaderStage::Compute)
                .entry("cs_hiz_reduce", ShaderStage::Compute),
        )
        .shader(
            Shader::new("mesher")
                .wgsl_file("src/scene_view/mesher.wgsl")
                .entry("cs_mesh", ShaderStage::Compute)
                .entry("cs_mesh_static_counts", ShaderStage::Compute)
                .entry("cs_mesh_static_emit", ShaderStage::Compute)
                .entry("cs_mesh_instance_counts", ShaderStage::Compute)
                .entry("cs_mesh_instance_scan", ShaderStage::Compute)
                .entry("cs_mesh_instance_emit", ShaderStage::Compute)
                .entry("cs_mesh_greedy_mask", ShaderStage::Compute)
                .entry("cs_mesh_rows", ShaderStage::Compute)
                .entry("cs_mesh_rows_grouped", ShaderStage::Compute),
        )
        .shader(
            Shader::new("mesher_draws")
                .wgsl_file("src/scene_view/mesher_draws.wgsl")
                .entry("cs_mesh_draws", ShaderStage::Compute),
        )
        .shader(
            Shader::new("mesher_check")
                .wgsl_file("src/scene_view/mesher_check.wgsl")
                .entry("vs_mesh_check", ShaderStage::Vertex)
                .entry("fs_mesh_check", ShaderStage::Fragment)
                .entry("fs_shadow_check", ShaderStage::Fragment)
                .entry("fs_mesh_ao_check", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("voxel")
                .wgsl(concat!(
                    include_str!("src/pbr.wgsl"),
                    "\n",
                    include_str!("src/scene_view/voxel.wgsl"),
                    "\n",
                    include_str!("src/scene_view/voxel_lighting.wgsl")
                ))
                .entry("vs_voxel", ShaderStage::Vertex)
                .entry("vs_voxel_gpu", ShaderStage::Vertex)
                .entry("vs_generated_voxel", ShaderStage::Vertex)
                .entry("vs_generated_runs", ShaderStage::Vertex)
                .entry("fs_voxel", ShaderStage::Fragment)
                .entry("fs_voxel_unmasked", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("voxel_attributes")
                .wgsl(concat!(
                    include_str!("src/pbr.wgsl"),
                    "\n",
                    include_str!("src/scene_view/voxel.wgsl"),
                    "\n",
                    include_str!("src/scene_view/voxel_lighting.wgsl")
                ))
                .entry("fs_voxel_capture", ShaderStage::Fragment)
                .entry("fs_voxel_deferred", ShaderStage::Fragment)
                .entry("fs_voxel_deferred_opaque", ShaderStage::Fragment)
                .entry("fs_voxel_attributes_opaque", ShaderStage::Fragment)
                .entry("fs_voxel_surface", ShaderStage::Fragment)
                .entry("fs_voxel_albedo", ShaderStage::Fragment)
                .entry("fs_voxel_attributes_mrt", ShaderStage::Fragment)
                .entry("fs_voxel_shadow", ShaderStage::Fragment),
        )
        ;
    }

    let shaders = shaders
        .shader(
            Shader::new("offscreen_shadow")
                .wgsl_file("src/render/shadow.wgsl")
                .msl_version(MslVersion::V1_2)
                .entry("vs_shadow_depth", ShaderStage::Vertex)
                .entry("fs_shadow_depth", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("offscreen_scene")
                .wgsl(concat!(
                    include_str!("src/pbr.wgsl"),
                    "\n",
                    include_str!("src/render/scene.wgsl")
                ))
                .msl_version(MslVersion::V1_2)
                .entry("vs_scene", ShaderStage::Vertex)
                .entry("fs_scene", ShaderStage::Fragment)
                .entry("fs_scene_unmasked", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("offscreen_post")
                .wgsl_file("src/render/post.wgsl")
                .msl_version(MslVersion::V1_2)
                .entry("vs_post", ShaderStage::Vertex)
                .entry("fs_post", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("offscreen_bloom")
                .wgsl_file("src/render/bloom.wgsl")
                .msl_version(MslVersion::V1_2)
                .entry("vs_bloom", ShaderStage::Vertex)
                .entry("fs_bloom", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("offscreen_sky")
                .wgsl_file("src/render/sky.wgsl")
                .msl_version(MslVersion::V1_2)
                .entry("vs_sky", ShaderStage::Vertex)
                .entry("fs_sky", ShaderStage::Fragment),
        )
        .shader(
            Shader::new("offscreen_blit")
                .wgsl_file("src/render/blit.wgsl")
                .msl_version(MslVersion::V1_2)
                .entry("vs_blit", ShaderStage::Vertex)
                .entry("fs_blit", ShaderStage::Fragment),
        );

    if let Err(error) = shaders.emit() {
        println!("cargo::error={error}");
        std::process::exit(1);
    }
}
