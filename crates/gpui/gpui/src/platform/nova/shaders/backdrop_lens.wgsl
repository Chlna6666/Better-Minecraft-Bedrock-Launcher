// Optional optical layer of the backdrop compositor; Gaussian sampling is owned by blur.wgsl.
struct BackdropLensSample {
    uv_offset: vec2<f32>,
    reflection: f32,
}

fn evaluate_backdrop_lens(input: BackdropBlurVarying, distance: f32) -> BackdropLensSample {
    let displacement = input.lens.x;
    if (displacement <= 0.0) {
        return BackdropLensSample(vec2<f32>(0.0), 0.0);
    }
    let bevel = min(displacement * 1.7, min(input.bounds.z, input.bounds.w) * 0.43);
    let edge = 1.0 - saturate(-distance / max(bevel, 1.0));
    if (edge <= 0.0) {
        return BackdropLensSample(vec2<f32>(0.0), 0.0);
    }

    // C2 quintic profile has a flat center and a continuous transition at the bevel.
    let c2 = edge * edge * edge * (edge * (edge * 6.0 - 15.0) + 10.0);
    let p = input.local_position;
    let dx = vec2<f32>(0.75, 0.0);
    let dy = dx.yx;
    let gradient = vec2<f32>(
        quad_sdf_from_packed(p + dx, input.bounds, input.corner_radii) -
            quad_sdf_from_packed(p - dx, input.bounds, input.corner_radii),
        quad_sdf_from_packed(p + dy, input.bounds, input.corner_radii) -
            quad_sdf_from_packed(p - dy, input.bounds, input.corner_radii)
    );
    let normal = gradient * inverseSqrt(max(dot(gradient, gradient), 0.00001));
    let pointer = input.bounds.xy + input.bounds.zw * input.lens.yz;
    let response_extent = input.bounds.w * vec2<f32>(2.2, 1.2);
    let delta = (p - pointer) / max(response_extent, vec2<f32>(1.0));
    let response = input.lens.w * exp(-dot(delta, delta) * 2.5);
    let bend = c2 * (0.24 + 0.76 * edge * edge);
    let uv_offset = -normal * displacement * bend * (1.0 + 0.32 * response) * input.inv_source_size;
    let reflection = pow(abs(normal.y), 6.0) * c2 * (0.07 + 0.37 * response);
    return BackdropLensSample(uv_offset, reflection);
}
