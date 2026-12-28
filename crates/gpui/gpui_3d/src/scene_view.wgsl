struct PackedVertex {
    position: vec3<f32>,
    barycentric_u: f32,
    normal: vec3<f32>,
    barycentric_v: f32,
    uv: vec2<f32>,
    barycentric_w: f32,
    edge_mask: f32,
    color: vec4<f32>,
};

/// Camera and viewport values that change when the camera or the extension bounds move.
///
/// Keeping these out of `DrawParams` lets the renderer upload a few hundred bytes for a camera
/// change instead of re-encoding every draw, instance, and light record.
struct FrameParams {
    view_projection: mat4x4<f32>,
    camera_position: vec3<f32>,
    element_bounds_origin: vec2<f32>,
    element_bounds_size: vec2<f32>,
    render_target_size: vec2<f32>,
    blend_edge_feather_px: f32,
    light_count: u32,
    fog_color: vec4<f32>,
    fog_range: vec4<f32>,
    voxel_settings:vec4<f32>,sun_direction:vec4<f32>,sun_color:vec4<f32>,shadow_matrix:mat4x4<f32>,shadow_settings:vec4<f32>,
};

struct DrawParams {
    base_color: vec4<f32>,
    emissive: vec4<f32>,
    metallic: f32,
    roughness: f32,
    alpha_cutoff: f32,
    normal_mapping_enabled: u32,
    occlusion_strength: f32,
    alpha_mode: u32,
    albedo_index: u32,
    shading_model: u32,
    texture_flags: u32,
    normal_index: u32,
    occlusion_index: u32,
    metallic_roughness_index: u32,
};

struct Instance {
    model: mat4x4<f32>,
    normal_matrix: mat4x4<f32>,
    pixel_offset: vec2<f32>,
    depth_bias: f32,
};

struct Light {
    kind: u32,
    position: vec3<f32>,
    range: f32,
    direction: vec3<f32>,
    color: vec3<f32>,
    intensity: f32,
    outer_cone_cosine: f32,
    inner_cone_cosine: f32,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) world_position: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) vertex_color: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) barycentrics: vec3<f32>,
    @location(5) @interpolate(flat) edge_mask: u32,
    @location(6) world_tangent: vec4<f32>,
    @location(7) @interpolate(flat) draw_index: u32,
};

const ALPHA_MODE_OPAQUE: u32 = 0u;
const ALPHA_MODE_MASK: u32 = 1u;
const ALPHA_MODE_BLEND: u32 = 2u;
const SHADING_MODEL_METALLIC_ROUGHNESS: u32 = 0u;
const SHADING_MODEL_UNLIT: u32 = 1u;
const TEXTURE_FLAG_ALBEDO: u32 = 1u;
const TEXTURE_FLAG_OCCLUSION: u32 = 2u;
/// Draws whose mesh UVs address a texture region; meshes baked to vertex color leave this clear.
const TEXTURE_FLAG_UV: u32 = 4u;
const TEXTURE_FLAG_METALLIC_ROUGHNESS: u32 = 8u;
const LIGHT_KIND_AMBIENT: u32 = 0u;
const LIGHT_KIND_DIRECTIONAL: u32 = 1u;
const LIGHT_KIND_POINT: u32 = 2u;
const LIGHT_KIND_SPOT: u32 = 3u;

@group(0) @binding(0) var<storage, read> vertices: array<PackedVertex>;
@group(0) @binding(1) var<storage, read> draws: array<DrawParams>;
@group(0) @binding(2) var<storage, read> lights: array<Light>;
@group(0) @binding(3) var albedo_texture: texture_2d<f32>;
@group(0) @binding(4) var material_sampler: sampler;
@group(0) @binding(5) var normal_map_texture: texture_2d<f32>;
@group(0) @binding(6) var occlusion_texture: texture_2d<f32>;
@group(0) @binding(7) var<storage, read> tangents: array<vec4<f32>>;
@group(0) @binding(8) var<storage, read> instances: array<Instance>;
@group(0) @binding(9) var<uniform> frame: FrameParams;
@group(0) @binding(10) var metallic_roughness_texture: texture_2d<f32>;
// Standard and voxel pipelines share the resident draw tables. The map is
// identity for non-voxel scenes, but mixed scenes can have retired physical
// holes and reordered logical batches even for ordinary indexed PBR meshes.
@group(0) @binding(16) var<storage, read> draw_slot_indices: array<u32>;

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> VertexOutput {
    let vertex = vertices[vertex_index];
    let slot = draw_slot_indices[instance_index];
    let draw_params = draws[slot];
    let instance = instances[slot];
    let world_position_homogeneous = instance.model * vec4<f32>(vertex.position, 1.0);
    let clip_position = frame.view_projection * world_position_homogeneous;
    let safe_clip_w = select(
        min(clip_position.w, -0.0001),
        max(clip_position.w, 0.0001),
        clip_position.w >= 0.0,
    );
    let ndc = clip_position.xyz / safe_clip_w;
    let screen_position_pixels = frame.element_bounds_origin
        + (ndc.xy * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5)) * frame.element_bounds_size
        + instance.pixel_offset;
    let normalized_target_position = screen_position_pixels
        / max(frame.render_target_size, vec2<f32>(1.0));

    var output: VertexOutput;
    output.draw_index = slot;
    output.position = vec4<f32>(
        (normalized_target_position * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0))
            * clip_position.w,
        (ndc.z - instance.depth_bias) * clip_position.w,
        clip_position.w,
    );
    output.world_position = world_position_homogeneous.xyz;
    let world_normal = normalize(
        (instance.normal_matrix * vec4<f32>(vertex.normal, 0.0)).xyz,
    );
    output.world_normal = world_normal;
    output.world_tangent = vec4<f32>(1.0, 0.0, 0.0, 1.0);
    if (draw_params.normal_mapping_enabled != 0u) {
        let vertex_tangent = tangents[vertex_index];
        let world_tangent = (instance.model * vec4<f32>(vertex_tangent.xyz, 0.0)).xyz;
        let world_bitangent = (instance.model * vec4<f32>(
            cross(vertex.normal, vertex_tangent.xyz) * vertex_tangent.w,
            0.0,
        )).xyz;
        let orthogonal_world_tangent =
            normalize(world_tangent - world_normal * dot(world_normal, world_tangent));
        let tangent_handedness = select(
            -1.0,
            1.0,
            dot(cross(world_normal, orthogonal_world_tangent), world_bitangent) >= 0.0,
        );
        output.world_tangent = vec4<f32>(orthogonal_world_tangent, tangent_handedness);
    }
    output.vertex_color = vertex.color;
    output.uv = vertex.uv;
    output.barycentrics = vec3<f32>(
        vertex.barycentric_u,
        vertex.barycentric_v,
        vertex.barycentric_w,
    );
    output.edge_mask = u32(round(vertex.edge_mask));
    return output;
}

const PI: f32 = 3.14159265359;

fn apply_normal_map(input: VertexOutput, surface_normal: vec3<f32>, draw: DrawParams) -> vec3<f32> {
    let projected_world_tangent = input.world_tangent.xyz
        - surface_normal * dot(surface_normal, input.world_tangent.xyz);
    if (length(projected_world_tangent) <= 0.00001) {
        return surface_normal;
    }
    let tangent = normalize(projected_world_tangent);
    let bitangent = normalize(cross(surface_normal, tangent)) * input.world_tangent.w;
    let tangent_space_normal = textureSample(normal_map_texture, material_sampler, input.uv).xyz
        * 2.0 - vec3<f32>(1.0);
    return normalize(
        tangent * tangent_space_normal.x
            + bitangent * tangent_space_normal.y
            + surface_normal * tangent_space_normal.z,
    );
}

fn element_bounds_coverage(
    screen_position: vec2<f32>,
    element_bounds_origin: vec2<f32>,
    element_bounds_size: vec2<f32>,
    edge_feather_px: f32,
) -> f32 {
    if (edge_feather_px <= 0.0) {
        return 1.0;
    }
    let edge_distance_pixels = min(
        min(
            screen_position.x - element_bounds_origin.x,
            element_bounds_origin.x + element_bounds_size.x - screen_position.x,
        ),
        min(
            screen_position.y - element_bounds_origin.y,
            element_bounds_origin.y + element_bounds_size.y - screen_position.y,
        ),
    );
    return clamp(edge_distance_pixels / edge_feather_px, 0.0, 1.0);
}

fn triangle_edge_coverage(barycentrics: vec3<f32>, edge_mask: u32) -> f32 {
    let edge_transition_width = max(
        fwidth(barycentrics) * 1.25,
        vec3<f32>(0.00001),
    );
    let edge_coverage = smoothstep(
        vec3<f32>(0.0),
        edge_transition_width,
        barycentrics,
    );
    var visible_edge_coverage = 1.0;
    if ((edge_mask & 1u) != 0u) {
        visible_edge_coverage = min(visible_edge_coverage, edge_coverage.x);
    }
    if ((edge_mask & 2u) != 0u) {
        visible_edge_coverage = min(visible_edge_coverage, edge_coverage.y);
    }
    if ((edge_mask & 4u) != 0u) {
        visible_edge_coverage = min(visible_edge_coverage, edge_coverage.z);
    }
    return visible_edge_coverage;
}

// GPUI's Nova window uses BGRA8_UNORM (not an sRGB render target).
// Albedo assets are correctly sampled as sRGB textures, which means GPU
// sampling yields *linear* RGB. Convert only the direct, unlit GUI output back
// to display-encoded sRGB; HDR/attribute capture must remain linear.
// This is a transfer function, not an exposure, tone map or lighting pass.
fn encode_unlit_display_rgb(value: vec3<f32>) -> vec3<f32> {
    let rgb = clamp(value, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = rgb * 12.92;
    let high = 1.055 * pow(rgb, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(low, high, rgb > vec3<f32>(0.0031308));
}

fn scene_color(input: VertexOutput, draw_params: DrawParams) -> vec4<f32> {
    var base_color = draw_params.base_color * input.vertex_color;
    if ((draw_params.texture_flags & TEXTURE_FLAG_ALBEDO) != 0u
        && (draw_params.texture_flags & TEXTURE_FLAG_UV) != 0u) {
        base_color *= textureSample(albedo_texture, material_sampler, input.uv);
    } else if ((draw_params.texture_flags & TEXTURE_FLAG_ALBEDO) != 0u) {
        // Baked vertex-color meshes still bind the texture table, but their zero UVs would sample
        // one arbitrary texel; keep them on their authored colors instead.
        base_color *= textureSample(albedo_texture, material_sampler, vec2<f32>(0.5, 0.5));
    }
    return base_color;
}

fn shade_scene(input: VertexOutput, draw_params: DrawParams, base_color: vec4<f32>, hdr: bool) -> vec4<f32> {
    let alpha = clamp(base_color.a, 0.0, 1.0);
    let alpha_mode = draw_params.alpha_mode;
    var edge_coverage = 1.0;
    if (alpha_mode == ALPHA_MODE_BLEND) {
        edge_coverage = element_bounds_coverage(
            input.position.xy,
            frame.element_bounds_origin,
            frame.element_bounds_size,
            frame.blend_edge_feather_px,
        ) * triangle_edge_coverage(
            input.barycentrics,
            input.edge_mask,
        );
    }

    if (draw_params.shading_model == SHADING_MODEL_UNLIT) {
        var unlit_color = apply_fog(base_color.rgb
            + draw_params.emissive.rgb * draw_params.emissive.a, input.world_position);
        if(hdr){
            unlit_color=base_color.rgb+draw_params.emissive.rgb*draw_params.emissive.a;
        }else{
            unlit_color=encode_unlit_display_rgb(unlit_color);
        }
        if (alpha_mode == ALPHA_MODE_BLEND) {
            let output_alpha = alpha * edge_coverage;
            return vec4<f32>(unlit_color * output_alpha, output_alpha);
        }
        return vec4<f32>(unlit_color, 1.0);
    }

    var surface_normal = normalize(input.world_normal);
    if (draw_params.normal_mapping_enabled != 0u) {
        surface_normal = apply_normal_map(input, surface_normal, draw_params);
    }
    let view_direction = normalize(frame.camera_position.xyz - input.world_position);
    var metallic = clamp(draw_params.metallic, 0.0, 1.0);
    var roughness = clamp(draw_params.roughness, 0.045, 1.0);
    var packed_emission=0.0;
    if ((draw_params.texture_flags & TEXTURE_FLAG_METALLIC_ROUGHNESS) != 0u) {
        let metallic_roughness_sample =
            textureSample(metallic_roughness_texture, material_sampler, input.uv);
        if((draw_params.texture_flags&16u)!=0u){metallic=metallic_roughness_sample.r;roughness=max(metallic_roughness_sample.b,0.045);packed_emission=metallic_roughness_sample.g;}
        else{metallic = clamp(metallic * metallic_roughness_sample.b, 0.0, 1.0);
        roughness = clamp(roughness * metallic_roughness_sample.g, 0.045, 1.0);}
    }
    var radiance = draw_params.emissive.rgb * draw_params.emissive.a+base_color.rgb*packed_emission;
    var ambient_radiance = vec3<f32>(0.03);
    for (var light_index = 0u; light_index < frame.light_count; light_index += 1u) {
        let light = lights[frame.light_count - 1u - light_index];
        if(hdr && (light.kind==LIGHT_KIND_POINT || light.kind==4u || light.kind==5u || light.kind==LIGHT_KIND_SPOT)){continue;}
        if (light.kind == LIGHT_KIND_AMBIENT) {
            ambient_radiance += light.color * light.intensity;
        } else if (light.kind == LIGHT_KIND_DIRECTIONAL) {
            let light_direction = normalize(-light.direction);
            radiance += cook_torrance_lighting(
                base_color.rgb,
                metallic,
                roughness,
                surface_normal,
                view_direction,
                light_direction,
                light.color * light.intensity,
            );
        } else if (light.kind == LIGHT_KIND_POINT || light.kind == 4u || light.kind == 5u) {
            let surface_to_light = light.position - input.world_position;
            let light_distance = length(surface_to_light);
            let light_range = max(light.range, 0.0001);
            // Out-of-range/back-facing lights can never contribute, so avoid
            // costly GGX, Fresnel and half-vector work for these fragments.
            if(light_distance >= light_range || dot(surface_normal,surface_to_light) <= 0.0){
                continue;
            }
            let fade = max(1.0 - light_distance / light_range, 0.0);
            let attenuation = fade * fade
                / max(light_distance * light_distance, 0.01);
            radiance += local_brdf(
                base_color.rgb,
                metallic,
                roughness,
                surface_normal,
                view_direction,
                normalize(surface_to_light),
                light.color * light.intensity * attenuation, light.kind==4u, select(0.0,light.outer_cone_cosine,light.kind==4u || light.kind==5u),light_distance,
            );
        } else if (light.kind == LIGHT_KIND_SPOT) {
            let surface_to_light = light.position - input.world_position;
            let light_distance = length(surface_to_light);
            let light_range = max(light.range, 0.0001);
            // Out-of-range/back-facing lights can never contribute, so avoid
            // costly GGX, Fresnel and half-vector work for these fragments.
            if(light_distance >= light_range || dot(surface_normal,surface_to_light) <= 0.0){
                continue;
            }
            let fade = max(1.0 - light_distance / light_range, 0.0);
            let attenuation = fade * fade
                / max(light_distance * light_distance, 0.01);
            let light_to_surface = -normalize(surface_to_light);
            let cone_attenuation = smoothstep(
                light.outer_cone_cosine,
                light.inner_cone_cosine,
                dot(normalize(light.direction), light_to_surface),
            );
            radiance += cook_torrance_lighting(
                base_color.rgb,
                metallic,
                roughness,
                surface_normal,
                view_direction,
                normalize(surface_to_light),
                light.color * light.intensity * attenuation * cone_attenuation,
            );
        }
    }
    var occlusion_factor = 1.0;
    if ((draw_params.texture_flags & TEXTURE_FLAG_OCCLUSION) != 0u) {
        let occlusion = textureSample(occlusion_texture, material_sampler, input.uv).r;
        occlusion_factor = mix(1.0, occlusion, draw_params.occlusion_strength);
    }
    radiance += base_color.rgb * ambient_radiance * (1.0 - metallic) * occlusion_factor;
    if(hdr){radiance+=cook_torrance_lighting(base_color.rgb,metallic,roughness,surface_normal,view_direction,frame.sun_direction.xyz,frame.sun_color.rgb*frame.sun_direction.w*3.0);}
    var output_color = apply_fog(pow(
        max(radiance / (radiance + vec3<f32>(1.0)), vec3<f32>(0.0)),
        vec3<f32>(1.0 / 2.2),
    ), input.world_position);

    if(hdr){output_color=radiance;}
    if (alpha_mode == ALPHA_MODE_BLEND) {
        let output_alpha = alpha * edge_coverage;
        return vec4<f32>(output_color * output_alpha, output_alpha);
    }
    return vec4<f32>(output_color, 1.0);
}

fn apply_fog(color: vec3<f32>, world_position: vec3<f32>) -> vec3<f32> {
    if(frame.shadow_settings.w>0.5){return color;}
    let amount = clamp((distance(world_position, frame.camera_position) - frame.fog_range.x)
        / max(frame.fog_range.y - frame.fog_range.x, 0.0001), 0.0, 1.0) * frame.fog_color.a;
    return mix(color, frame.fog_color.rgb, amount);
}
fn scene_fragment(input:VertexOutput,hdr:bool)->vec4<f32>{
    let draw=draws[input.draw_index];
    if(hdr && draw.alpha_mode==ALPHA_MODE_BLEND && (draw.texture_flags&192u)!=0u){discard;}
    let color=scene_color(input,draw);
    if(draw.alpha_mode==ALPHA_MODE_MASK && clamp(color.a,0.0,1.0)<draw.alpha_cutoff){discard;}
    return shade_scene(input,draw,color,hdr);
}
@fragment fn fs_main_unmasked(input:VertexOutput)->@location(0) vec4<f32>{
    let draw=draws[input.draw_index];
    return shade_scene(input,draw,scene_color(input,draw),false);
}
@fragment fn fs_hdr_unmasked(input:VertexOutput)->@location(0) vec4<f32>{
    let draw=draws[input.draw_index];
    return shade_scene(input,draw,scene_color(input,draw),true);
}
@fragment fn fs_main(input:VertexOutput)->@location(0) vec4<f32>{return scene_fragment(input,false);}
@fragment fn fs_hdr(input:VertexOutput)->@location(0) vec4<f32>{return scene_fragment(input,true);}
fn scene_attribute_color(input:VertexOutput,draw:DrawParams)->vec4<f32>{
    var color=draw.base_color*input.vertex_color;
    if((draw.texture_flags&1u)!=0u){var texel=textureSample(albedo_texture,material_sampler,input.uv);if((draw.texture_flags&64u)!=0u && frame.shadow_settings.w>2.5){texel=vec4<f32>(1.0,1.0,1.0,texel.a);}color*=texel;}
    return color;
}
fn scene_base(input:VertexOutput)->vec4<f32>{
    let draw=draws[input.draw_index];
    let color=scene_attribute_color(input,draw);
    if((draw.alpha_mode==ALPHA_MODE_MASK && clamp(color.a,0.0,1.0)<draw.alpha_cutoff) || (draw.alpha_mode==ALPHA_MODE_BLEND && color.a<0.001)){discard;}
    return color;
}
fn oct_normal(n:vec3<f32>)->vec2<f32>{let p=n/(abs(n.x)+abs(n.y)+abs(n.z));return select(p.xy,(vec2<f32>(1.0)-abs(p.yx))*select(vec2<f32>(-1.0),vec2<f32>(1.0),p.xy>=vec2<f32>(0.0)),p.z<0.0);}
@fragment fn fs_scene_surface(input:VertexOutput)->@location(0) vec4<f32>{
    let color=scene_base(input);let draw=draws[input.draw_index];var n=normalize(input.world_normal);
    if(draw.normal_mapping_enabled!=0u){n=apply_normal_map(input,n,draw);}
    var roughness=draw.roughness;var metallic=draw.metallic;
    if((draw.texture_flags&8u)!=0u){let p=textureSample(metallic_roughness_texture,material_sampler,input.uv);if((draw.texture_flags&16u)!=0u){roughness=p.b;metallic=p.r;}else{roughness*=p.g;metallic*=p.b;}}
    // Coverage does not imply transmission: ordinary alpha-blended surfaces stay diffuse.
    let blended=draw.alpha_mode==ALPHA_MODE_BLEND;
    var kind=select(metallic,6.0+metallic,blended);
    if(blended && (draw.texture_flags&128u)!=0u){kind=4.0+metallic;}
    if(blended && (draw.texture_flags&64u)!=0u){kind=2.0+metallic;}
    return vec4<f32>(oct_normal(n),clamp(roughness,0.06,1.0),select(kind,-1.0,draw.shading_model==SHADING_MODEL_UNLIT && draw.alpha_mode!=ALPHA_MODE_BLEND));
}
@fragment fn fs_scene_albedo(input:VertexOutput)->@location(0) vec4<f32>{let color=scene_base(input);return vec4<f32>(color.rgb,clamp(color.a,0.0,1.0));}
struct SceneAttributeTargets {
    @location(0) surface:vec4<f32>,
    @location(1) albedo:vec4<f32>,
};
fn scene_attributes(input:VertexOutput,draw:DrawParams,color:vec4<f32>)->SceneAttributeTargets {
    var n=normalize(input.world_normal);
    if(draw.normal_mapping_enabled!=0u){n=apply_normal_map(input,n,draw);}
    var roughness=draw.roughness;var metallic=draw.metallic;
    if((draw.texture_flags&8u)!=0u){
        let p=textureSample(metallic_roughness_texture,material_sampler,input.uv);
        if((draw.texture_flags&16u)!=0u){roughness=p.b;metallic=p.r;}
        else{roughness*=p.g;metallic*=p.b;}
    }
    let blended=draw.alpha_mode==ALPHA_MODE_BLEND;
    var kind=select(metallic,6.0+metallic,blended);
    if(blended && (draw.texture_flags&128u)!=0u){kind=4.0+metallic;}
    if(blended && (draw.texture_flags&64u)!=0u){kind=2.0+metallic;}
    let surface=vec4<f32>(oct_normal(n),clamp(roughness,0.06,1.0),
        select(kind,-1.0,draw.shading_model==SHADING_MODEL_UNLIT && !blended));
    return SceneAttributeTargets(surface,vec4<f32>(color.rgb,clamp(color.a,0.0,1.0)));
}
@fragment fn fs_scene_attributes_mrt(input:VertexOutput)->SceneAttributeTargets {
    return scene_attributes(input,draws[input.draw_index],scene_base(input));
}
@fragment fn fs_scene_attributes_opaque(input:VertexOutput)->SceneAttributeTargets {
    let draw=draws[input.draw_index];
    return scene_attributes(input,draw,scene_attribute_color(input,draw));
}
// Opaque depth and ordered color share the same rasterization. The blend
// pipeline masks both attribute targets and keeps opaque depth read-only.
struct SceneDeferred {
    @location(0) hdr:vec4<f32>,
    @location(1) surface:vec4<f32>,
    @location(2) albedo:vec4<f32>,
};
fn scene_deferred(input:VertexOutput,draw:DrawParams,color:vec4<f32>)->SceneDeferred {
    let hdr=shade_scene(input,draw,color,true);
    if(draw.alpha_mode==ALPHA_MODE_BLEND){
        return SceneDeferred(hdr,vec4<f32>(0.0),vec4<f32>(0.0));
    }
    let attributes=scene_attributes(input,draw,scene_attribute_color(input,draw));
    return SceneDeferred(hdr,attributes.surface,attributes.albedo);
}
@fragment fn fs_scene_deferred(input:VertexOutput)->SceneDeferred {
    let draw=draws[input.draw_index];
    let color=scene_color(input,draw);
    if(clamp(color.a,0.0,1.0)<draw.alpha_cutoff){discard;}
    return scene_deferred(input,draw,color);
}
@fragment fn fs_scene_deferred_opaque(input:VertexOutput)->SceneDeferred {
    let draw=draws[input.draw_index];
    return scene_deferred(input,draw,scene_color(input,draw));
}
@fragment fn fs_scene_shadow(input:VertexOutput)->@location(0) vec4<f32>{
    let draw=draws[input.draw_index];
    if(draw.alpha_mode==ALPHA_MODE_BLEND){discard;}
    // Depth-only opaque casters do not require texture or PBR sampling.
    // Masked geometry still samples albedo to preserve cutout coverage.
    if(draw.alpha_mode==ALPHA_MODE_MASK){
        let color=scene_base(input);
    }else if(draw.base_color.a*input.vertex_color.a<0.001){
        discard;
    }
    return vec4<f32>(1.0);
}
