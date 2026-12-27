// The screen raymarch and volume injection share one height profile.
fn medium_density(p: vec3<f32>) -> f32 {
    let above_sea = max(p.y + frame.origin.y - 64.0, 0.0);
    return frame.options.y * exp(-above_sea / 80.0);
}

fn medium_ambient() -> vec3<f32> {
    if (frame.sky.x < 0.0) { return frame.sky.yzw * 0.5; }
    return vec3<f32>(0.08, 0.13, 0.22) * frame.sun.w;
}

fn medium_sun(ray: vec3<f32>) -> vec3<f32> {
    let g = 0.55;
    let d = max(1.0 + g*g - 2.0*g*dot(ray, frame.sun.xyz), 0.0001);
    let phase = (1.0 - g*g) / (4.0 * PI * d * sqrt(d));
    return frame.sun_color.rgb * frame.sun_color.w * phase;
}
