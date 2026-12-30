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
    let rain = frame.depth_sample_position.z;
    let overcast = mix(vec3<f32>(0.13, 0.18, 0.25), vec3<f32>(0.32, 0.38, 0.44), h);
    return mix(sky_color, overcast, rain) * frame.sun.w
        + frame.sun_color.rgb * frame.sun_color.w * (halo + disk) * (1.0 - rain)
        + vec3<f32>(0.001, 0.002, 0.005);
}

fn cloud_lighting(albedo: vec3<f32>) -> vec3<f32> {
    let sunlight = clamp(frame.sun.y*0.65 + 0.35, 0.15, 1.0);
    let direct = frame.sun_color.rgb * frame.sun_color.w * (0.28 + 0.72*sunlight);
    return albedo * (vec3<f32>(0.11, 0.15, 0.22) * frame.sun.w + direct);
}

// Short, bounded screen-space ray for smooth transparent layers. Opaque
// surfaces keep the longer hierarchical ray. Misses use the sky probe.
fn layer_reflection(p: vec3<f32>, direction: vec3<f32>) -> vec4<f32> {
    var step = 0.24;
    for (var i = 0u; i < min(10u, u32(frame.work.x)); i++) {
        let point = p + direction * step;
        let q = project(point);
        if (any(q <= vec3<f32>(0.0)) || any(q >= vec3<f32>(1.0))) { break; }
        let at = pixel(q.xy);
        let depth = textureLoad(opaque_depth, at, 0).r;
        if (q.z > depth) {
            let gap = length(sampled_world(at, depth) - point);
            let edge = min(min(q.x, 1.0 - q.x), min(q.y, 1.0 - q.y));
            let confidence = smoothstep(0.0, 0.08, edge)
                * (1.0 - smoothstep(0.06, 0.12 + step * 0.4, gap));
            return vec4<f32>(textureSampleLevel(scene, linear_sampler, q.xy, 0.0).rgb, confidence);
        }
        step *= 1.68;
    }
    return vec4<f32>(0.0);
}

// HDR already contains the ordered transparent stack. Perturb this
// composite only where the refracted ray stays on the same water body.
fn layered_surface(uv: vec2<f32>, sample: SurfaceRadiance) -> vec3<f32> {
    let glass = sample.layer.g > 2.0;
    let encoded = sample.layer.gb - vec2<f32>(select(0.0, 4.0, glass), 0.0);
    let ray = sample.ray;
    let face = normal(encoded);
    let geometric = select(face, -face, dot(face, ray) > 0.0);
    let distance = sample.distance_limit;
    let p = frame.eye.xyz + ray * distance;
    let footprint = distance / (frame.bounds.w * max(0.08, abs(dot(ray, geometric))));
    var color = sample.color;
    var n = geometric;
    if (!glass && frame.flags.y > 0.5) {
        n = water_normal(p, geometric, footprint);
        let rain = frame.depth_sample_position.z;
        if (rain > 0.0 && abs(geometric.y) > 0.9 && footprint < 0.18) {
            let q = (p.xz + frame.origin.xz) * 13.0;
            let ripple = sin(q + q.yx * 0.41 + vec2<f32>(9.0, -11.0) * frame.work.w);
            n = normalize(n + vec3<f32>(ripple.x, 0.0, ripple.y)
                * (0.035 * rain * (1.0 - smoothstep(0.04, 0.18, footprint))));
        }
        let at = pixel(uv);
        let bottom = textureLoad(opaque_depth, at, 0).r;
        var path = 32.0;
        if (bottom < 1.0) {
            path = clamp(length(sampled_world(at, bottom) - frame.eye.xyz) - distance, 0.0, 32.0);
            if (distance < 180.0 && path > 0.02) {
                let hit = refraction_uv(uv, p, ray, n, project(p).z, true);
                let size = vec2<f32>(textureDimensions(scene));
                // A bilinear sample straddling a bank can import dry land
                // even when the nearest texel is covered by water. Include
                // the MSAA edge in the guard on both sides of the ray.
                let a = textureLoad(albedos, pixel(hit + vec2<f32>(1.0, 1.0) / size), 0).rg;
                let b = textureLoad(albedos, pixel(hit + vec2<f32>(1.0, -1.0) / size), 0).rg;
                let c = textureLoad(albedos, pixel(hit + vec2<f32>(-1.0, 1.0) / size), 0).rg;
                let d = textureLoad(albedos, pixel(hit - vec2<f32>(1.0, 1.0) / size), 0).rg;
                let center = textureLoad(albedos, pixel(hit), 0).rg;
                let tags = vec4<f32>(a.g, b.g, c.g, d.g);
                let ranges = vec4<f32>(a.r, b.r, c.r, d.r);
                let error = abs(ranges + distance);
                if (center.r < 0.0 && center.g < 2.0 && textureLoad(opaque_depth, pixel(hit), 0).r < 1.0
                    && all(ranges < vec4<f32>(0.0)) && all(tags < vec4<f32>(2.0))) {
                    let mismatch = max(max(error.x, error.y), max(error.z, error.w));
                    let weight = (1.0 - smoothstep(90.0, 180.0, distance)) * smoothstep(0.02, 0.8, path)
                        * (1.0 - smoothstep(4.0, 9.0, mismatch));
                    color = mix(color, textureSampleLevel(scene, linear_sampler, hit, 0.0).rgb, weight);
                }
            }
        }
        if (frame.options.w < 0.5) {
            if (bottom >= 1.0 && ray.y < 0.0) {
                // A downward ray with no opaque hit transmits into deep
                // water, not the sky. Preserve the premultiplied layers;
                // sky reflection is added separately through Fresnel.
                let layers = textureSampleLevel(scene, linear_sampler, uv, 0.0);
                color = layers.rgb + vec3<f32>(0.015, 0.08, 0.12) * (1.0 - clamp(layers.a, 0.0, 1.0));
            }
            color *= 0.52 + 0.48 * exp(-frame.water_absorption.xyz * path);
        }
        if (frame.water_animation.x > 0.0 && footprint < 0.22) {
            let detail = water_albedo(p, geometric, n).rgb;
            color *= 1.0 + (detail - 0.65) * (0.22 * (1.0 - smoothstep(0.04, 0.22, footprint)));
        }
    }
    if (frame.flags.x > 0.5 && frame.options.w < 0.5) {
        let reflected = reflect(ray, n);
        let cosine = clamp(-dot(ray, n), 0.0, 1.0);
        let base = select(0.0204, 0.04, glass);
        let fresnel = base + (1.0 - base) * pow(1.0 - cosine, 5.0);
        let near = 1.0 - smoothstep(64.0, 144.0, distance);
        var environment = atmosphere(reflected);
        var hit = vec4<f32>(0.0);
        if (near > 0.0 && fresnel > 0.035) {
            hit = layer_reflection(p + geometric * 0.08, reflected);
        }
        let reflected_color = mix(environment, hit.rgb, hit.a * near);
        color = mix(color, reflected_color, fresnel * select(0.86, 0.48, glass));
    }
    return color;
}

fn vibrant(input: ScreenOutput) -> vec4<f32> {
    var surface = surface_radiance(input);
    if (surface.layer.r < 0.0) {
        surface.color = layered_surface(input.uv, surface);
    }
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
