fn medium_density(p:vec3<f32>)->f32 {
    return frame.options.y*exp(-max(p.y+frame.origin.y-64.0,0.0)/80.0);
}
fn medium_ambient()->vec3<f32> {
    return select(vec3<f32>(0.08,0.13,0.22)*frame.sun.w,frame.sky.yzw*0.5,frame.sky.x<0.0);
}
fn medium_sun(ray:vec3<f32>)->vec3<f32> {
    let g=0.55;
    let d=max(1.0+g*g-2.0*g*dot(ray,frame.sun.xyz),0.0001);
    return frame.sun_color.rgb*frame.sun_color.w*((1.0-g*g)/(4.0*PI*d*sqrt(d)));
}
