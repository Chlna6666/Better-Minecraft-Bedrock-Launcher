struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec3<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOut {
    let positions = array(vec2(0., .65), vec2(-.60, -.55), vec2(.60, -.55));
    let colors = array(vec3(.20, .77, 1.), vec3(.48, .33, 1.), vec3(.23, .95, .61));
    return VertexOut(vec4(positions[index], 0., 1.), colors[index]);
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    return vec4(in.color, 1.);
}
