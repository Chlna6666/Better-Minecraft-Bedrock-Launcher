// Multisampled depth inputs for the screen effects shader.
// Sample zero is read through textureLoad, the only legal access for multisampled textures.
@group(0) @binding(1) var opaque_depth:texture_multisampled_2d<f32>;
@group(0) @binding(3) var surface_depth:texture_multisampled_2d<f32>;
@group(0) @binding(4) var albedos:texture_multisampled_2d<f32>;
// Sample zero is already known to be covered. Count the remaining
// clear samples so resolved attributes can be normalized at edges.
fn uncovered_samples(at:vec2<i32>)->f32{
    var uncovered=0.0;
    for(var i=1;i<4;i++){
        uncovered+=select(0.0,0.25,textureLoad(surface_depth,at,i).r>=1.0);
    }
    return uncovered;
}
// Resolve multi-sample albedo in screen space, retaining coverage without a
// second geometry pass or an extra native color-resolve attachment.
fn load_material_albedo(at:vec2<i32>)->vec4<f32>{
    // ScreenRenderer only selects 4x or the separate single-sample shader.
    // Avoid textureNumSamples, which GLSL ES 3.10 cannot express.
    let count=4u;
    var color=vec4<f32>(0.0);
    for(var sample=0u;sample<count;sample++){
        let value=textureLoad(albedos,at,i32(sample));
        // A transmissive sample on an MSAA silhouette is not an RGB albedo.
        if(value.r>=0.0){color+=value;}
    }
    return color/f32(max(count,1u));
}
