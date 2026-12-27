struct EffectFrame {
    view_projection:mat4x4<f32>,inverse_view_projection:mat4x4<f32>,light_matrix:mat4x4<f32>,
    eye:vec4<f32>,sun:vec4<f32>,sun_color:vec4<f32>,work:vec4<f32>,flags:vec4<f32>,options:vec4<f32>,
    origin:vec4<f32>,bounds:vec4<f32>,display_target:vec4<f32>,light_meta:vec4<u32>,water_absorption:vec4<f32>,cloud:vec4<f32>,sky:vec4<f32>,water_animation:vec4<f32>,
    light_matrix_middle:mat4x4<f32>,light_matrix_far:mat4x4<f32>,cascade_splits:vec4<f32>,
    depth_sample_position:vec4<f32>,
};
struct EffectLight {kind:u32,position:vec3<f32>,range:f32,direction:vec3<f32>,color:vec3<f32>,intensity:f32,outer_cone_cosine:f32,inner_cone_cosine:f32};

fn light_tile(uv:vec2<f32>,extent:vec2<f32>,grid:vec2<u32>)->vec2<u32> {
    let pixel=vec2<u32>(clamp(uv,vec2<f32>(0.0),vec2<f32>(1.0))*extent);
    return min(pixel/16u,grid-vec2<u32>(1u));
}

// Radial shells keep distant lights out of foreground lists. The last
// shell is unbounded, and the producer includes every shell a sphere touches.
fn light_slice(distance:f32,grid:vec4<u32>)->u32 {
    return min(u32(max(distance,0.0)/32.0),grid.w-1u);
}
// Word zero is the spill cursor. Each cluster keeps a count, a spill
// head and a short contiguous prefix. Pool exhaustion alone requests
// the exact all-lights fallback in both lighting consumers.
const LIGHT_PREFIX:u32=16u;
const LIGHT_HEADER:u32=LIGHT_PREFIX+2u;
const LIGHT_FALLBACK:u32=0x80000000u;
fn light_list(tile:vec2<u32>,slice:u32,grid:vec4<u32>)->u32 {
    return 1u+((tile.y*grid.y+tile.x)*grid.w+slice)*LIGHT_HEADER;
}
