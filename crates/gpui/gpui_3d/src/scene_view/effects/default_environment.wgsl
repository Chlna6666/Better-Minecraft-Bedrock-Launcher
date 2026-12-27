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

fn display_color(color:vec3<f32>)->vec3<f32>{let c=max(color*frame.options.x,vec3<f32>(0.0));let mapped=clamp((c*(2.51*c+0.03))/(c*(2.43*c+0.59)+0.14),vec3<f32>(0.0),vec3<f32>(1.0));return select(mapped*12.92,1.055*pow(mapped,vec3<f32>(1.0/2.4))-0.055,mapped>vec3<f32>(0.0031308));}

fn cloud_lighting(albedo:vec3<f32>)->vec3<f32>{
    let sunlight=clamp(frame.sun.y*0.65+0.35,0.15,1.0);
    return albedo*(vec3<f32>(0.13)*frame.sun.w+frame.sun_color.rgb*frame.sun_color.w*(0.28+0.72*sunlight));
}

fn effects_shade(input:ScreenOutput)->vec4<f32>{
    let surface=surface_radiance(input);
    let distance_limit=surface.distance_limit;
    let clouds=cloud_volume(frame.eye.xyz,surface.ray,distance_limit);
    let fog=screen_fog(input.uv,surface.ray,distance_limit);
    var color=(surface.color*clouds.a+clouds.rgb)*fog.a+fog.rgb;
    if(frame.options.w>0.5){let t=exp(-frame.water_absorption.xyz*min(distance_limit,64.0));color=color*t+vec3<f32>(0.015,0.08,0.12)*(1.0-t);}
    return vec4<f32>(display_color(color),1.0);
}

@fragment fn fs_effects(input:ScreenOutput)->@location(0) vec4<f32>{return effects_shade(input);}
@fragment fn fs_effects_ms(input:ScreenOutput)->@location(0) vec4<f32>{return effects_shade(input);}
@fragment fn fs_effects_froxel(input:ScreenOutput)->@location(0) vec4<f32>{return effects_shade(input);}
@fragment fn fs_effects_froxel_ms(input:ScreenOutput)->@location(0) vec4<f32>{return effects_shade(input);}
