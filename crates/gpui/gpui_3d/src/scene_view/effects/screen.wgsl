const PI:f32=3.14159265359;
@group(0) @binding(0) var scene:texture_2d<f32>;
@group(0) @binding(2) var surfaces:texture_2d<f32>;
// Albedo sample type is selected alongside the depth shader variant.
@group(0) @binding(5) var linear_sampler:sampler;
@group(0) @binding(6) var<uniform> frame:EffectFrame;
@group(0) @binding(7) var shadow_depth:texture_2d<f32>;
// Every CSM map has a distinct resident depth attachment, and each keeps its
// own GPU culling/indirect arguments. The screen pass samples only the relevant
// cascade (or two in a narrow cross-fade band).
@group(0) @binding(14) var shadow_depth_middle:texture_2d<f32>;
@group(0) @binding(15) var shadow_depth_far:texture_2d<f32>;
// Min-Z from real opaque geometry, not the approximate batch-culling Hi-Z.
// Zero frame.work.z denotes unsupported or disabled native SSR pyramid.
// Four independent nearest-depth images. No same-image mip read/write
// hazards on Vulkan or DX12; four images keep OpenGL under its 16-slot
// minimum fragment sampled-texture limit.
@group(0) @binding(16) var ssr_depth_hiz_0:texture_2d<f32>;
@group(0) @binding(17) var ssr_depth_hiz_1:texture_2d<f32>;
@group(0) @binding(18) var ssr_depth_hiz_2:texture_2d<f32>;
@group(0) @binding(19) var ssr_depth_hiz_3:texture_2d<f32>;
fn ssr_nearest_depth(mip:i32,at:vec2<i32>)->f32 {
    if(mip==0){return textureLoad(ssr_depth_hiz_0,at,0).r;}
    if(mip==1){return textureLoad(ssr_depth_hiz_1,at,0).r;}
    if(mip==2){return textureLoad(ssr_depth_hiz_2,at,0).r;}
    return textureLoad(ssr_depth_hiz_3,at,0).r;
}
@group(0) @binding(8) var cloud_texture:texture_2d<f32>;
@group(0) @binding(9) var<storage,read> lights:array<EffectLight>;
@group(0) @binding(10) var<storage,read> tiles:array<u32>;
@group(0) @binding(11) var cloud_sampler:sampler;
@group(0) @binding(12) var water_texture:texture_2d<f32>;
@group(0) @binding(13) var water_flow_texture:texture_2d<f32>;
struct ScreenOutput {@builtin(position) position:vec4<f32>,@location(0) uv:vec2<f32>};
struct Resolved {@location(0) color:vec4<f32>,@builtin(frag_depth) depth:f32};
@vertex fn vs_effects(@builtin(vertex_index) id:u32)->ScreenOutput{
    let uv=vec2<f32>(f32((id<<1u)&2u),f32(id&2u));var out:ScreenOutput;
    let pixel=frame.bounds.xy+uv*frame.bounds.zw;
    out.position=vec4<f32>(pixel/frame.display_target.xy*vec2<f32>(2.0,-2.0)+vec2<f32>(-1.0,1.0),0.0,1.0);out.uv=uv;return out;
}
fn pixel(uv:vec2<f32>)->vec2<i32>{return vec2<i32>(clamp(uv,vec2<f32>(0.0),vec2<f32>(0.999999))*vec2<f32>(textureDimensions(scene)));}
fn world(uv:vec2<f32>,depth:f32)->vec3<f32>{let p=frame.inverse_view_projection*vec4<f32>(uv*vec2<f32>(2.0,-2.0)+vec2<f32>(-1.0,1.0),depth,1.0);return p.xyz/p.w;}
// Depth comes from an integer texel at sample zero. Unproject the actual
// sample location, not the interpolated screen-quad UV (the pixel center).
fn sampled_uv(at:vec2<i32>)->vec2<f32>{
    return (vec2<f32>(at)+frame.depth_sample_position.xy)/vec2<f32>(textureDimensions(surface_depth));
}
fn sampled_world(at:vec2<i32>,depth:f32)->vec3<f32>{return world(sampled_uv(at),depth);}
fn project(p:vec3<f32>)->vec3<f32>{let c=frame.view_projection*vec4<f32>(p,1.0);if(c.w<=0.0){return vec3<f32>(-1.0);}return vec3<f32>(c.xy/c.w*vec2<f32>(0.5,-0.5)+0.5,c.z/c.w);}
fn normal(p:vec2<f32>)->vec3<f32>{var n=vec3<f32>(p,1.0-abs(p.x)-abs(p.y));if(n.z<0.0){n=vec3<f32>((1.0-abs(n.yx))*select(vec2<f32>(-1.0),vec2<f32>(1.0),n.xy>=vec2<f32>(0.0)),n.z);}return normalize(n);}
fn strip_uv(uv:vec2<f32>,size:vec2<u32>,rows:f32,seconds:f32)->vec2<f32>{
    let phase=fract(frame.work.w/(seconds*rows));let index=min(floor(phase*rows),rows-1.0);
    let margin=vec2<f32>(0.5)/f32(size.x);let at=clamp(fract(uv),margin,vec2<f32>(1.0)-margin);
    return vec2<f32>(at.x,(index+at.y)/rows);
}
fn water_albedo(p:vec3<f32>,normal:vec3<f32>,wave:vec3<f32>)->vec4<f32>{
    let absolute=p+frame.origin.xyz;var uv=absolute.xz;let side=abs(normal.y)<0.5;
    if(side){uv=vec2<f32>(select(absolute.x,absolute.z,abs(normal.x)>0.5),-absolute.y);}
    uv+=wave.xz*0.025;
    if(side){return textureSampleLevel(water_flow_texture,cloud_sampler,strip_uv(uv,textureDimensions(water_flow_texture),frame.water_animation.y,frame.water_animation.w),0.0);}
    return textureSampleLevel(water_texture,cloud_sampler,strip_uv(uv,textureDimensions(water_texture),frame.water_animation.x,frame.water_animation.z),0.0);
}
// Image-space waves use world-space frequencies and rotated, decaying octaves.
// Filter slopes smaller than a pixel instead of amplifying distant repeating patterns.
fn water_normal(p:vec3<f32>,n:vec3<f32>,footprint:f32)->vec3<f32>{
    if(abs(n.y)<0.5){return n;}
    var direction=vec2<f32>(0.8,0.6);var frequency=3.4;var amplitude=0.018;var speed=0.7;var slope=vec2<f32>(0.0);var position=(p+frame.origin.xyz).xz;
    for(var octave=0u;octave<4u;octave++){
        // Higher-frequency octaves are entirely filtered once a projected
        // wave exceeds three pixel footprints. All following frequencies
        // only grow, so they contribute exactly zero but used to execute
        // expensive sin/exp/cos on every distant-water fragment.
        if(footprint*frequency>=3.0){break;}
        let phase=dot(position,direction)*frequency-frame.work.w*speed;
        let crest=exp(sin(phase)-1.0);let derivative=cos(phase)*crest;
        let weight=1.0-smoothstep(0.8,3.0,footprint*frequency);
        slope+=direction*derivative*amplitude*frequency*weight;
        position-=direction*crest*amplitude*0.35;
        direction=vec2<f32>(direction.x*0.139173-direction.y*0.990268,direction.x*0.990268+direction.y*0.139173);
        frequency*=1.73;amplitude*=0.36;speed*=1.19;
    }
    return normalize(n+vec3<f32>(-slope.x,0.0,-slope.y)*sign(n.y));
}
fn refraction_uv(uv:vec2<f32>,p:vec3<f32>,ray:vec3<f32>,n:vec3<f32>,depth:f32,water:bool)->vec2<f32>{
    let opaque=textureLoad(opaque_depth,pixel(uv),0).r;
    if(opaque>=1.0 || opaque<=depth){return uv;}
    let distance=min(length(sampled_world(pixel(uv),opaque)-p),8.0);
    let ratio=select(1.0/1.5,select(1.0/1.333,1.333,frame.options.w>0.5),water);let transmitted=refract(ray,n,ratio);
    if(dot(transmitted,transmitted)<0.000001){return uv;}
    // Perturb the underwater path, then project it. A fixed UV offset grows in world units
    // with view distance and causes the entire distant water surface to appear to wobble.
    let candidate=project(p+transmitted*distance);
    if(any(candidate.xy<=vec2<f32>(0.001)) || any(candidate.xy>=vec2<f32>(0.999)) || candidate.z<0.0 || candidate.z>=1.0){return uv;}
    return select(uv,candidate.xy,textureLoad(opaque_depth,pixel(candidate.xy),0).r>depth);
}
// The native cloud texture is a grid of occupied 16-block cells, not a
// smoothly interpolated volume. Point-load cells so the underside, side and
// upper outlines remain cuboidal at oblique viewing angles.
// Cloud texture dimensions and drift are invariant for the entire fragment.
// Pass them into the inner ray traversal rather than querying GPU texture
// metadata again for each of up to 96 sample cells (and 6 sun-ray samples).
fn cloud_cell_cached(cell:vec2<i32>,dimensions:vec2<i32>)->vec4<f32>{
    // WGSL % uses signed remainder. One remainder plus sign correction is
    // equivalent to ((cell % dimensions) + dimensions) % dimensions for
    // positive dimensions, saving a second pair of integer divisions.
    let remainder=cell%dimensions;
    let wrapped=select(remainder,remainder+dimensions,remainder<vec2<i32>(0));
    let material=textureLoad(cloud_texture,wrapped,0);
    return vec4<f32>(material.rgb,select(0.0,1.0,material.a>=0.5));
}
fn cloud_drift_cached(dimensions:vec2<f32>)->vec2<f32>{
    return frame.work.w*frame.cloud.y*vec2<f32>(dimensions.x,dimensions.y*0.3)*frame.cloud.z;
}
fn cloud_material_cached(p:vec3<f32>,dimensions:vec2<i32>,drift:vec2<f32>)->vec4<f32>{
    let absolute=p+frame.origin.xyz;
    if(absolute.y<=frame.options.z || absolute.y>=frame.options.z+frame.cloud.x){
        return vec4<f32>(0.0);
    }
    let cell=vec2<i32>(floor((absolute.xz+drift)/frame.cloud.z));
    let material=cloud_cell_cached(cell,dimensions);
    return vec4<f32>(material.rgb,material.a*frame.cloud.w);
}
fn cloud_visibility(p:vec3<f32>)->f32{
    if(frame.flags.w<0.5 || frame.sun.y<0.02 || frame.display_target.z<=0.0){return 1.0;}
    let start=max((frame.options.z-frame.origin.y-p.y)/frame.sun.y,0.0);let end=(frame.options.z+frame.cloud.x-frame.origin.y-p.y)/frame.sun.y;if(end<=start){return 1.0;}
    let dimensions=vec2<i32>(textureDimensions(cloud_texture));
    let drift=cloud_drift_cached(vec2<f32>(dimensions));
    var optical=0.0;
    let step=(end-start)/6.0;
    for(var i=0u;i<6u;i++){
        optical+=cloud_material_cached(
            p+frame.sun.xyz*(start+(f32(i)+0.5)*step),dimensions,drift
        ).a*step;
    }
    return exp(-optical*0.09);
}
fn shadow_sample_depth(cascade:u32,at:vec2<i32>)->f32 {
    if(cascade==0u){return textureLoad(shadow_depth,at,0).r;}
    if(cascade==1u){return textureLoad(shadow_depth_middle,at,0).r;}
    return textureLoad(shadow_depth_far,at,0).r;
}
fn shadow_projection_matrix(cascade:u32)->mat4x4<f32> {
    if(cascade==0u){return frame.light_matrix;}
    if(cascade==1u){return frame.light_matrix_middle;}
    return frame.light_matrix_far;
}
// Each cascade uses an independent, texel-snapped light projection. Receiver-
// plane bias is computed in that cascade's depth space; applying a near-map
// bias to the far map caused pronounced acne / detached contact shadows.
fn shadow_cascade_visibility(p:vec3<f32>,n:vec3<f32>,cascade:u32)->f32{
    let light=shadow_projection_matrix(cascade);
    let c=light*vec4<f32>(p,1.0);
    if(c.w<=0.0){return 1.0;}
    let q=c.xyz/c.w;
    let uv=q.xy*vec2<f32>(0.5,-0.5)+0.5;
    if(any(uv<=vec2<f32>(0.0)) || any(uv>=vec2<f32>(1.0)) || q.z<=0.0 || q.z>=1.0){return 1.0;}
    let size=vec2<i32>(textureDimensions(shadow_depth));
    let at=vec2<i32>(uv*vec2<f32>(size));
    var lit=0.0;
    let bias=frame.display_target.w*(1.0+3.0*(1.0-abs(dot(n,frame.sun.xyz))));
    let tangent=normalize(cross(n,select(vec3<f32>(0.0,1.0,0.0),vec3<f32>(1.0,0.0,0.0),abs(n.y)>0.99)));
    let bitangent=cross(n,tangent);
    let a=light*vec4<f32>(tangent,0.0);
    let b=light*vec4<f32>(bitangent,0.0);
    let da=(a.xyz-q*a.w)/c.w;
    let db=(b.xyz-q*b.w)/c.w;
    let determinant=da.x*db.y-da.y*db.x;
    var gradient=vec2<f32>(0.0);
    if(abs(determinant)>0.00000001){
        gradient=vec2<f32>((da.z*db.y-da.y*db.z)*2.0,(da.x*db.z-da.z*db.x)*-2.0)/determinant;
    }
    for(var y=-1;y<=1;y++){
        for(var x=-1;x<=1;x++){
            let sample_at=clamp(at+vec2<i32>(x,y),vec2<i32>(0),size-1);
            let depth=shadow_sample_depth(cascade,sample_at);
            let delta=(vec2<f32>(sample_at)+0.5)/vec2<f32>(size)-uv;
            lit+=select(0.0,1.0,q.z+dot(gradient,delta)-bias<=depth);
        }
    }
    let edge=min(min(uv.x,1.0-uv.x),min(uv.y,1.0-uv.y));
    let coverage=smoothstep(0.0,0.055,edge)*smoothstep(0.0,0.025,min(q.z,1.0-q.z));
    return mix(1.0,lit/9.0,coverage);
}
fn shadow_visibility(p:vec3<f32>,n:vec3<f32>)->f32 {
    if(frame.display_target.z<=0.0){return 1.0;}
    // Spherical receiver partitions are independent of camera rotation:
    // rotating in place never changes a cascade key or its caster lists.
    let distance=length(p-frame.eye.xyz);
    let splits=frame.cascade_splits;
    let fade=splits.w;
    if(distance>=splits.z+fade*2.0){return 1.0;}
    var value=1.0;
    if(distance<splits.x-fade){
        value=shadow_cascade_visibility(p,n,0u);
    }else if(distance<splits.x+fade){
        let near=shadow_cascade_visibility(p,n,0u);
        let middle=shadow_cascade_visibility(p,n,1u);
        value=mix(near,middle,smoothstep(splits.x-fade,splits.x+fade,distance));
    }else if(distance<splits.y-fade){
        value=shadow_cascade_visibility(p,n,1u);
    }else if(distance<splits.y+fade){
        let middle=shadow_cascade_visibility(p,n,1u);
        let far=shadow_cascade_visibility(p,n,2u);
        value=mix(middle,far,smoothstep(splits.y-fade,splits.y+fade,distance));
    }else if(distance<splits.z){
        value=shadow_cascade_visibility(p,n,2u);
    }else{
        // No shadow data beyond the last cascade; fade rather than leaving a
        // visible square boundary or abruptly popping distant shadows.
        let far=shadow_cascade_visibility(p,n,2u);
        value=mix(far,1.0,smoothstep(splits.z,splits.z+fade*2.0,distance));
    }
    return mix(1.0,value,frame.display_target.z);
}
fn atmosphere(direction:vec3<f32>)->vec3<f32>{
    if(frame.sky.x<0.0){return frame.sky.yzw;}
    let horizon_factor=clamp(1.0-max(direction.y,0.0),0.0,1.0);
    let horizon_sq=horizon_factor*horizon_factor;
    let horizon=horizon_sq*horizon_sq;
    let rayleigh=mix(vec3<f32>(0.055,0.17,0.42),vec3<f32>(0.46,0.57,0.7),horizon)*frame.sun.w;
    let mu=clamp(dot(direction,frame.sun.xyz),-1.0,1.0);
    let anisotropy=max(1.0+0.76*0.76-2.0*0.76*mu,0.02);
    let mie=0.018/(anisotropy*sqrt(anisotropy));
    let disk=smoothstep(0.99994,0.99998,mu)*8.0;
    return rayleigh+frame.sun_color.rgb*frame.sun_color.w*(mie+disk)+vec3<f32>(0.001,0.002,0.005);
}
// Exact slab/column traversal replaces fixed 16-step raymarching. Uniform
// steps cut diagonal slices through the cloud texture into horizontal stripes
// at grazing view angles; cell-boundary stepping produces native box sides
// while still keeping all geometry on the GPU.
fn cloud_volume(origin:vec3<f32>,direction:vec3<f32>,distance_limit:f32)->vec4<f32>{
    if(frame.flags.w<0.5 || abs(direction.y)<0.001){
        return vec4<f32>(0.0,0.0,0.0,1.0);
    }
    let bottom=(frame.options.z-frame.origin.y-origin.y)/direction.y;
    let top=(frame.options.z+frame.cloud.x-frame.origin.y-origin.y)/direction.y;
    let start=max(min(bottom,top),0.0);
    let end=min(max(bottom,top),distance_limit);
    if(end<=start){return vec4<f32>(0.0,0.0,0.0,1.0);}
    let dimensions=vec2<i32>(textureDimensions(cloud_texture));
    let absolute_origin=(origin+frame.origin.xyz).xz
        +cloud_drift_cached(vec2<f32>(dimensions));
    let cell_width=frame.cloud.z;
    var t=start;
    var transmittance=1.0;
    var radiance=vec3<f32>(0.0);
    // Most rays touch only 1-4 cells of the four-block-thick slab.
    // The bounded traversal prevents horizon rays from taking unbounded time.
    for(var i=0u;i<96u;i++){
        if(t>=end || transmittance<0.01){break;}
        let current=absolute_origin+direction.xz*t;
        let cell=floor(current/cell_width);
        var horizontal=1.0e20;
        var vertical=1.0e20;
        if(abs(direction.x)>0.000001){
            let edge=(cell.x+select(0.0,1.0,direction.x>0.0))*cell_width;
            horizontal=max((edge-current.x)/direction.x,0.0);
        }
        if(abs(direction.z)>0.000001){
            let edge=(cell.y+select(0.0,1.0,direction.z>0.0))*cell_width;
            vertical=max((edge-current.y)/direction.z,0.0);
        }
        let distance=min(end-t,min(horizontal,vertical));
        if(distance<=0.00001){
            t+=min(0.0002,end-t);
            continue;
        }
        let material=cloud_cell_cached(vec2<i32>(cell),dimensions);
        let occupancy=material.a*frame.cloud.w;
        if(occupancy>0.0){
            let extinction=exp(-occupancy*distance*0.22);
            let sunlight=clamp(frame.sun.y*0.65+0.35,0.15,1.0);
            let lighting=material.rgb*(
                vec3<f32>(0.13)*frame.sun.w+
                frame.sun_color.rgb*frame.sun_color.w*(0.28+0.72*sunlight)
            );
            radiance+=transmittance*(1.0-extinction)*lighting;
            transmittance*=extinction;
        }
        t+=distance;
        if(t<end){t+=min(0.0002,end-t);}
    }
    return vec4<f32>(radiance,transmittance);
}
fn sky(direction:vec3<f32>)->vec3<f32>{let cloud=cloud_volume(frame.eye.xyz,direction,4096.0);return atmosphere(direction)*cloud.a+cloud.rgb;}
fn trace_reflection(origin:vec3<f32>,direction:vec3<f32>)->vec4<f32>{
    if(frame.flags.x<0.5){return vec4<f32>(0.0);}var previous=origin;let steps=u32(frame.work.x);
    // Most SSR samples never intersect geometry. Screen depth is cheap but
    // reconstructing a world-space hit requires a full inverse VP transform.
    // Perform that transform only for a depth-crossing candidate.
    // t*sqrt(t) is the same t^1.5 distribution without a general-purpose pow.
    let inv_steps=1.0/max(f32(steps),1.0);
    for(var i=1u;i<=steps;i++){
        let t=f32(i)*inv_steps;
        let distance=0.15+96.0*t*sqrt(t);
        let p=origin+direction*distance;
        let q=project(p);
        if(any(q.xy<=vec2<f32>(0.0)) || any(q.xy>=vec2<f32>(1.0)) || q.z<=0.0 || q.z>=1.0){break;}
        // Hierarchical empty-space traversal: if the entire ray segment
        // stays in one mip footprint and is nearer than its nearest scene
        // depth, it cannot hit opaque geometry. Advance four march steps
        // without fine depth reads, hit reconstruction, or CPU work.
        // This conservative test works with perspective AND MSAA depth.
        if(frame.work.z>0.5 && i+3u<=steps){
            let t2=f32(i+3u)*inv_steps;
            let end_position=origin+direction*(0.15+96.0*t2*sqrt(t2));
            let next=project(end_position);
            if(all(next.xy>vec2<f32>(0.0)) && all(next.xy<vec2<f32>(1.0))
                && next.z>0.0 && next.z<1.0){
                let level=i32(min(u32(frame.work.z)-1u,3u));
                let base=vec2<i32>(textureDimensions(ssr_depth_hiz_0));
                let mip_size=max(base / i32(1u<<u32(level)),vec2<i32>(1));
                let dims=vec2<f32>(mip_size);
                let tile=vec2<i32>(q.xy*dims);
                if(all(tile==vec2<i32>(next.xy*dims))){
                    let nearest=ssr_nearest_depth(level,tile);
                    if(max(q.z,next.z)+0.00001<nearest){
                        previous=end_position;
                        i+=3u;
                        continue;
                    }
                }
            }
        }
        let depth=textureLoad(opaque_depth,pixel(q.xy),0).r;
        if(i>2u && depth<1.0 && q.z>=depth){
            let hit=sampled_world(pixel(q.xy),depth);
            if(length(hit-p)<max(0.2,length(p-previous)*1.5)){
                var a=previous;var b=p;
                for(var j=0u;j<5u;j++){
                    let mid=(a+b)*0.5;
                    let m=project(mid);
                    if(m.z>textureLoad(opaque_depth,pixel(m.xy),0).r){b=mid;}else{a=mid;}
                }
                let uv=project((a+b)*0.5).xy;
                let edge=min(min(uv.x,uv.y),min(1.0-uv.x,1.0-uv.y));
                return vec4<f32>(textureSampleLevel(scene,linear_sampler,uv,0.0).rgb,clamp(edge*12.0,0.0,1.0));
            }
        }
        previous=p;
    }return vec4<f32>(0.0);
}
fn local_visibility(p:vec3<f32>,light:vec3<f32>,radius:f32)->f32{
    let delta=light-p;let end=p+delta*max(1.0-radius/max(length(delta),0.001),0.0);
    for(var i=1u;i<9u;i++){
        let sample_position=mix(p,end,f32(i)/9.0);
        let q=project(sample_position);
        if(any(q.xy<=vec2<f32>(0.0)) || any(q.xy>=vec2<f32>(1.0))){continue;}
        let depth=textureLoad(opaque_depth,pixel(q.xy),0).r;
        if(depth<1.0 && q.z>depth && length(sampled_world(pixel(q.xy),depth)-sample_position)<0.6){return 0.0;}
    }
    return 1.0;
}
fn local_lighting(uv:vec2<f32>,p:vec3<f32>,n:vec3<f32>,v:vec3<f32>,base:vec3<f32>,metallic:f32,roughness:f32)->vec3<f32>{
    if(frame.light_meta.x==0u){return vec3<f32>(0.0);}
    let tile=light_tile(uv,frame.display_target.xy,frame.light_meta.yz);let at=(tile.y*frame.light_meta.y+tile.x)*65u;var radiance=vec3<f32>(0.0);
    let overflow=tiles[at]>64u;let count=select(tiles[at],frame.light_meta.x,overflow);
    for(var i=0u;i<count;i++){var light_id=i;if(!overflow){light_id=tiles[at+1u+i];}let light=lights[light_id];if(light.kind!=2u && light.kind!=3u && light.kind!=4u && light.kind!=5u){continue;}let delta=light.position-p;let distance=length(delta);if(distance>=light.range || distance<0.001 || dot(n,delta)<=0.0){continue;}
        let fade=max(1.0-distance/light.range,0.0);
        var attenuation=fade*fade/max(distance*distance,0.04);
        if(light.kind==3u){attenuation*=smoothstep(light.outer_cone_cosine,light.inner_cone_cosine,dot(light.direction,-delta/distance));}
        let radius=select(0.0,light.outer_cone_cosine,light.kind==4u || light.kind==5u);
        // The visibility function is binary. A blocked local light does
        // not need its GGX/Fresnel BRDF evaluated at all.
        let visibility=local_visibility(p+n*0.04,light.position,radius);
        if(visibility==0.0){continue;}
        radiance+=local_brdf(base,metallic,roughness,n,v,delta/distance,light.color*light.intensity*attenuation,light.kind==4u,radius,distance)*visibility;
    }return radiance;
}
fn fog_volume(direction:vec3<f32>,distance_limit:f32)->vec4<f32>{
    if(frame.flags.z<0.5 || frame.options.y<=0.0 || distance_limit<=0.0){
        return vec4<f32>(0.0,0.0,0.0,1.0);
    }
    let distance=min(distance_limit,512.0);
    let step=distance/frame.work.y;
    var transmittance=1.0;
    var radiance=vec3<f32>(0.0);
    let g=0.55;
    let mu=dot(direction,frame.sun.xyz);
    let phase_denom=max(1.0+g*g-2.0*g*mu,0.0001);
    let phase=(1.0-g*g)/(4.0*PI*phase_denom*sqrt(phase_denom));
    // These terms are uniform across all 8 integration samples. Hoist them
    // out of the GPU's hot fog loop instead of rebuilding them per sample.
    let environment=select(
        vec3<f32>(0.08,0.13,0.22)*frame.sun.w,
        frame.sky.yzw*0.5,
        frame.sky.x<0.0
    );
    let sunlight=frame.sun_color.rgb*frame.sun_color.w*phase;
    for(var i=0u;i<u32(frame.work.y);i++){
        let p=frame.eye.xyz+direction*((f32(i)+0.5)*step);
        let density=frame.options.y*exp(-max(p.y+frame.origin.y-64.0,0.0)/80.0);
        let extinction=exp(-density*step);
        var illumination=environment;
        if(frame.sun_color.w>0.0){
            illumination+=sunlight*shadow_visibility(p,frame.sun.xyz)*cloud_visibility(p);
        }
        radiance+=transmittance*(1.0-extinction)*illumination;
        transmittance*=extinction;
    }
    return vec4<f32>(radiance,transmittance);
}
fn display_color(color:vec3<f32>)->vec3<f32>{let c=max(color*frame.options.x,vec3<f32>(0.0));let mapped=clamp((c*(2.51*c+0.03))/(c*(2.43*c+0.59)+0.14),vec3<f32>(0.0),vec3<f32>(1.0));return select(mapped*12.92,1.055*pow(mapped,vec3<f32>(1.0/2.4))-0.055,mapped>vec3<f32>(0.0031308));}
fn effects_shade(input:ScreenOutput)->vec4<f32>{
    let uv=input.uv;let at=pixel(uv);let depth=textureLoad(surface_depth,at,0).r;let p=world(select(uv,sampled_uv(at),depth<1.0),min(depth,0.99999));let plane=cross(dpdx(p),dpdy(p));let plane_length=length(plane);let covered=select(0.0,1.0,depth<1.0);let continuous_coverage=abs(dpdx(covered))+abs(dpdy(covered))==0.0;let receiver_normal=plane/max(plane_length,0.000001);let footprint=max(length(dpdx(p).xz),length(dpdy(p).xz));let ray=normalize(p-frame.eye.xyz);var color=vec3<f32>(0.0);var distance_limit=4096.0;
    let layers=textureSampleLevel(scene,linear_sampler,uv,0.0);
    if(depth>=1.0){
        // Resolved alpha includes opaque MSAA coverage and any blended
        // layers. Sample zero can be clear at a partly covered edge.
        color=layers.rgb+atmosphere(ray)*(1.0-clamp(layers.a,0.0,1.0));
    }
    if(depth<1.0){distance_limit=length(p-frame.eye.xyz);let material=textureLoad(surfaces,at,0);var n=normal(material.xy);var albedo=load_material_albedo(at);let v=-ray;
        if(material.w<0.0){color=layers.rgb;}else{
        let water=material.w>=2.0 && material.w<4.0;let glass=material.w>=4.0 && material.w<6.0;let blended=material.w>=6.0;let metallic=select(select(clamp(material.w,0.0,1.0),clamp(material.w-6.0,0.0,1.0),blended),0.0,water||glass);let coverage=select(1.0,albedo.a,blended);var roughness=material.z;
        let geometric=n;
        if(water && frame.flags.y>0.5){n=water_normal(p,n,footprint);roughness=0.08;
            if(frame.water_animation.x>0.0){albedo=vec4<f32>(albedo.rgb*water_albedo(p,geometric,n).rgb,albedo.a);}}
        // Never evaluate shadow PCF, cloud sun-occlusion or Cook-Torrance
        // when the sun contributes no direct radiance to this receiver.
        // In particular, an unlit/back-facing face used to do 9+6 extra
        // texture lookups per active cascade before multiplying by zero.
        var direct=vec3<f32>(0.0);
        var visibility=1.0;
        if(frame.sun_color.w>0.0 && dot(n,frame.sun.xyz)>0.0){
            direct=cook_torrance_lighting(
                albedo.rgb,metallic,roughness,n,v,frame.sun.xyz,
                frame.sun_color.rgb*frame.sun_color.w*3.0
            );
            // A derivative quad can straddle a silhouette. Its background
            // world position is not part of the receiver plane; use the
            // captured surface normal rather than an unrelated PCF gradient.
            let receiver=select(geometric,receiver_normal,continuous_coverage && plane_length>0.000001);
            visibility=shadow_visibility(p,receiver)*cloud_visibility(p);
        }
        color=layers.rgb;
        if(water||glass){
            let refracted=refraction_uv(uv,p,ray,n,depth,water);let behind_depth=textureLoad(opaque_depth,pixel(refracted),0).r;var behind=textureSampleLevel(scene,linear_sampler,refracted,0.0).rgb;
            let miss=behind_depth>=1.0;
            if(miss){behind=atmosphere(normalize(world(refracted,0.99999)-frame.eye.xyz));}
            // A water ray that leaves the scene has no bottom: treat it as deep water
            // (full absorption) instead of leaking the bright sky through the surface.
            let thickness=select(min(length(sampled_world(pixel(refracted),behind_depth)-p),32.0),select(0.0,512.0,water),miss);
            let absorption=select(-log(max(albedo.rgb,vec3<f32>(0.02)))*0.3,frame.water_absorption.xyz,water);let transmittance=exp(-absorption*thickness);
            color=behind*transmittance+albedo.rgb*(1.0-transmittance)*0.15+direct*visibility;
        }else{
            color=max(color-direct*coverage,vec3<f32>(0.0))+direct*visibility*coverage;
            if(blended && textureLoad(opaque_depth,at,0).r>=1.0){color+=atmosphere(ray)*(1.0-coverage);}
        }
        color+=local_lighting(uv,p,n,v,albedo.rgb,metallic,roughness)*coverage;
        // Disabled SSR/reflections must bypass *all* environment reflection
        // work, including cloud DDA and atmosphere sampling. The previous
        // code calculated it and only then multiplied the result by zero.
        if(frame.flags.x>0.0 && (roughness<0.5||water||glass||metallic>0.0)){
            let reflected=reflect(ray,n);
            var hit=vec4<f32>(0.0);
            if(roughness<0.5){hit=trace_reflection(p+n*0.08,reflected);}
            let direction=normalize(mix(reflected,n,roughness*roughness));var environment=atmosphere(direction);if(roughness<0.5){environment=sky(direction);}let reflection=mix(environment,hit.rgb,hit.a);
            let f0=select(mix(vec3<f32>(0.04),albedo.rgb,metallic),vec3<f32>(0.02),water);let fresnel=environment_reflectance(max(dot(n,v),0.0),roughness,metallic,f0);color=mix(color,reflection,clamp(fresnel,vec3<f32>(0.0),vec3<f32>(1.0))*coverage*frame.flags.x);}
    }
    }
    if(depth<1.0 && frame.origin.w>0.5 && layers.a<1.0){
        color+=atmosphere(ray)*(1.0-layers.a);
    }
    let clouds=cloud_volume(frame.eye.xyz,ray,distance_limit);color=color*clouds.a+clouds.rgb;
    let fog=fog_volume(ray,distance_limit);color=color*fog.a+fog.rgb;
    if(frame.options.w>0.5){let t=exp(-frame.water_absorption.xyz*min(distance_limit,64.0));color=color*t+vec3<f32>(0.015,0.08,0.12)*(1.0-t);}
    return vec4<f32>(display_color(color),1.0);
}
fn composite_resolve(input:ScreenOutput)->Resolved {var out:Resolved;out.color=textureSampleLevel(scene,linear_sampler,input.uv,0.0);let at=vec2<i32>(clamp(input.uv,vec2<f32>(0.0),vec2<f32>(0.99999))*vec2<f32>(textureDimensions(opaque_depth)));out.depth=textureLoad(opaque_depth,at,0).r;return out;}
@fragment fn fs_effects(input:ScreenOutput)->@location(0) vec4<f32>{return effects_shade(input);}
@fragment fn fs_composite(input:ScreenOutput)->Resolved{return composite_resolve(input);}
