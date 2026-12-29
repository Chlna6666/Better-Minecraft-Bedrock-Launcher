// Linear radiance shared by the visible sky and off-screen reflection rays.
fn atmosphere(direction: vec3<f32>) -> vec3<f32> {
    if (frame.sky.x < 0.0) { return frame.sky.yzw; }
    let height = clamp(direction.y, 0.0, 1.0);
    let h = (1.0 - height) * (1.0 - height);
    let low_sun = 1.0 - smoothstep(0.0, 0.45, frame.sun.y);
    let horizon = mix(vec3<f32>(0.34, 0.51, 0.74), vec3<f32>(0.68, 0.30, 0.15), low_sun);
    let sky_color = mix(vec3<f32>(0.022, 0.105, 0.36), horizon, h*h*h);
    let mu = clamp(dot(direction, frame.sun.xyz), -1.0, 1.0);
    let phase = max(1.0 + 0.76*0.76 - 2.0*0.76*mu, 0.02);
    let halo = 0.018 / (phase * sqrt(phase));
    let disk = smoothstep(0.99994, 0.99998, mu) * 8.0;
    return sky_color * frame.sun.w + frame.sun_color.rgb * frame.sun_color.w * (halo + disk)
        + vec3<f32>(0.001, 0.002, 0.005);
}

fn cloud_lighting(albedo: vec3<f32>) -> vec3<f32> {
    let sunlight = clamp(frame.sun.y*0.65 + 0.35, 0.15, 1.0);
    let direct = frame.sun_color.rgb * frame.sun_color.w * (0.28 + 0.72*sunlight);
    return albedo * (vec3<f32>(0.11, 0.15, 0.22) * frame.sun.w + direct);
}

fn vibrant(input: ScreenOutput) -> vec4<f32> {
    let surface = surface_radiance(input);
    let distance_limit = surface.distance_limit;
    let clouds = cloud_volume(frame.eye.xyz, surface.ray, distance_limit);
    let fog = screen_fog(input.uv, surface.ray, distance_limit);
    let sky_layer = surface.color * clouds.a + clouds.rgb;
    var color = sky_layer * fog.a + fog.rgb;
    if (frame.options.w > 0.5) {
        let t = exp(-frame.water_absorption.xyz * min(distance_limit, 64.0));
        color = color * t + vec3<f32>(0.015, 0.08, 0.12) * (1.0 - t);
    }
    // Blend a luminance-preserving shoulder into the per-channel filmic curve.
    // The brightest channel bounds the hue-preserving term before sRGB encoding.
    let exposed = max(color * frame.options.x, vec3<f32>(0.0));
    let luminance = dot(exposed, vec3<f32>(0.2126, 0.7152, 0.0722));
    // Keep artificial light neutral at night and in dimensions without a sky.
    let daylight = select(frame.sun_color.w, 0.0, frame.sky.x < 0.0);
    let balance = mix(vec3<f32>(0.94, 0.99, 1.07), vec3<f32>(1.035, 1.0, 0.95),
        smoothstep(0.04, 0.55, luminance));
    let c = exposed * mix(vec3<f32>(1.0), balance, daylight)
        / (1.0 + 0.16 * max(luminance - 0.32, 0.0));
    let film = (c * (2.51*c + 0.03)) / (c * (2.43*c + 0.59) + 0.14);
    let y = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    let gain = (2.51*y + 0.03) / (y * (2.43*y + 0.59) + 0.14);
    let peak = max(max(c.r, c.g), max(c.b, 0.0001));
    let mapped = min(mix(film, c * min(gain, 1.0 / peak), 0.28), vec3<f32>(1.0));
    let srgb = select(mapped * 12.92, 1.055 * pow(mapped, vec3<f32>(1.0 / 2.4)) - 0.055,
        mapped > vec3<f32>(0.0031308));
    return vec4<f32>(srgb, 1.0);
}

@fragment fn fs_effects(input: ScreenOutput) -> @location(0) vec4<f32> { return vibrant(input); }
@fragment fn fs_effects_ms(input: ScreenOutput) -> @location(0) vec4<f32> { return vibrant(input); }
@fragment fn fs_effects_froxel(input: ScreenOutput) -> @location(0) vec4<f32> { return vibrant(input); }
@fragment fn fs_effects_froxel_ms(input: ScreenOutput) -> @location(0) vec4<f32> { return vibrant(input); }
