@compute @workgroup_size(8, 8, 4)
fn cs_froxel_inject(@builtin(global_invocation_id) id: vec3<u32>) {
    inject_medium(id);
}
