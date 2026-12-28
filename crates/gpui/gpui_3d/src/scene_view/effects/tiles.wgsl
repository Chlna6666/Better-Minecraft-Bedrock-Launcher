@group(0) @binding(0) var<uniform> frame:EffectFrame;
@group(0) @binding(1) var<storage,read> lights:array<EffectLight>;
@group(0) @binding(2) var<storage,read_write> tiles:array<atomic<u32>>;
@compute @workgroup_size(64) fn cs_clear_light_tiles(@builtin(global_invocation_id) id:vec3<u32>){
    let clusters=frame.light_meta.y*frame.light_meta.z*frame.light_meta.w;
    if(id.x==0u){atomicStore(&tiles[0],1u+clusters*LIGHT_HEADER);}
    if(id.x<clusters){
        atomicStore(&tiles[1u+id.x*LIGHT_HEADER],0u);
        atomicStore(&tiles[2u+id.x*LIGHT_HEADER],0u);
    }
}
@compute @workgroup_size(64) fn cs_light_tiles(@builtin(global_invocation_id) id:vec3<u32>){
    if(id.x>=frame.light_meta.x){return;}let light=lights[frame.light_meta.x - 1u - id.x];if(light.kind!=2u && light.kind!=3u && light.kind!=4u && light.kind!=5u){return;}
    let center=frame.view_projection*vec4<f32>(light.position,1.0);
    // Extremal projected sphere coordinates solve
    // (center.x - t*center.w)^2 = r^2 * |row_x - t*row_w|^2.
    let rows=transpose(frame.view_projection);
    let x=rows[0].xyz*light.range;
    let y=rows[1].xyz*light.range;
    let w=rows[3].xyz*light.range;
    if(center.w+length(w)<=0.0){return;}
    if(center.x>center.w+length(x-w) || -center.x>center.w+length(x+w) ||
       center.y>center.w+length(y-w) || -center.y>center.w+length(y+w)){return;}
    var lo=vec2<f32>(-1.0);
    var hi=vec2<f32>(1.0);
    let a=center.w*center.w-dot(w,w);
    if(a>0.0001){
        let b=center.xy*center.w-vec2<f32>(dot(x,w),dot(y,w));
        let c=center.xy*center.xy-vec2<f32>(dot(x,x),dot(y,y));
        let d=sqrt(max(b*b-a*c,vec2<f32>(0.0)));
        lo=(b-d)/a-0.0001;
        hi=(b+d)/a+0.0001;
    }
    // Both consumers address fixed 16-pixel tiles. Only the last tile on
    // each axis can be partial, so do not scale UVs by the tile count.
    let lower=light_tile(vec2<f32>(lo.x,-hi.y)*0.5+0.5,frame.display_target.xy,frame.light_meta.yz);
    let upper=light_tile(vec2<f32>(hi.x,-lo.y)*0.5+0.5,frame.display_target.xy,frame.light_meta.yz);
    let distance=length(light.position-frame.eye.xyz);
    let first=light_slice(distance-light.range,frame.light_meta);
    let last=light_slice(distance+light.range,frame.light_meta);
    for(var row=lower.y;row<=upper.y;row++){for(var col=lower.x;col<=upper.x;col++){
        for(var slice=first;slice<=last;slice++){
            let base=light_list(vec2<u32>(col,row),slice,frame.light_meta);
            let index=atomicAdd(&tiles[base],1u);
            if(index<LIGHT_PREFIX){
                atomicStore(&tiles[base+2u+index],id.x);
            }else if((index&LIGHT_FALLBACK)==0u){
                // Readers run only after this dispatch, so the link and
                // payload can be published after exchanging the head.
                let node=atomicAdd(&tiles[0],2u);
                if(node<arrayLength(&tiles)-1u){
                    let previous=atomicExchange(&tiles[base+1u],node);
                    atomicStore(&tiles[node],id.x);
                    atomicStore(&tiles[node+1u],previous);
                }else{
                    atomicOr(&tiles[base],LIGHT_FALLBACK);
                }
            }
        }
    }}
}
