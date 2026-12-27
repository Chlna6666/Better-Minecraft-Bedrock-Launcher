fn screen_fog(uv:vec2<f32>,ray:vec3<f32>,distance_limit:f32)->vec4<f32>{
    return fog_volume(ray,distance_limit);
}
