// The first half of the indirect table belongs to the culler. A run
// concatenates up to 128 surviving triangle lists in their original order.
@group(0) @binding(0) var<storage, read> groups: array<vec4<u32>>;
@group(0) @binding(1) var<storage, read_write> args: array<u32>;
@group(0) @binding(2) var<storage, read_write> spans: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read> draw_slots: array<u32>;

// Multi-draw backends can consume a whole state group at once, provided
// that the arguments are contiguous. Keep the original first_instance:
// it addresses the existing logical-to-resident map in the vertex shader.
@compute @workgroup_size(64)
fn cs_order_draws(@builtin(global_invocation_id) id: vec3<u32>) {
    let header = groups[0];
    if (id.x >= header.x) { return; }
    let source = groups[1u + id.x / 4u][id.x % 4u];
    let dst = header.y * 4u + id.x * (4u + header.z);
    args[dst] = args[source * 4u];
    args[dst + 1u] = args[source * 4u + 1u];
    args[dst + 2u] = 0u;
    if (header.z != 0u) { args[dst + 3u] = 0u; }
    args[dst + 3u + header.z] = args[source * 4u + 3u];
}

@compute @workgroup_size(64)
fn cs_generated_runs(@builtin(global_invocation_id) id: vec3<u32>) {
    let base = arrayLength(&args) / 8u;
    if (id.x >= groups[base].x) { return; }
    let start = base + 1u + id.x;
    let head = groups[start].x;
    if ((head & 0x80000000u) != 0u) { return; }

    // Independent, disjoint ranges. The CPU publishes group membership
    // only. Compact the actual GPU cull results, preserving blend order.
    let chunks = 1u + ((head >> 24u) & 31u);
    var ends = vec4<u32>(0xffffffffu);
    var physical = vec4<u32>(0u);
    var total = 0u;
    var used = 0u;
    var output = 2u * id.x;
    for (var row = 0u; row < chunks; row++) {
        var slots = groups[start + row];
        slots.x &= 0x00ffffffu;
        for (var i = 0u; i < 4u; i++) {
            let slot = slots[i];
            if (slot == 0xffffffffu) { break; }
            let count = args[slot * 4u];
            if (count == 0u || args[slot * 4u + 1u] == 0u) { continue; }
            total += count;
            // FXC cannot dynamically assign a vector lane in this loop.
            let lane = vec4<u32>(0u, 1u, 2u, 3u) == vec4<u32>(used);
            ends = select(ends, vec4<u32>(total), lane);
            physical = select(physical, vec4<u32>(draw_slots[slot]), lane);
            used++;
            if (used == 4u) {
                spans[output] = ends;
                spans[output + 1u] = physical;
                output += 2u;
                used = 0u;
                ends = vec4<u32>(0xffffffffu);
            }
        }
    }
    if (used != 0u) {
        spans[output] = ends;
        spans[output + 1u] = physical;
    }
    if (total != 0u) {
        // One thread owns all blocks of the run. Store the last populated
        // block in the unused high byte of its first physical slot.
        let last = (output / 2u) - id.x - select(0u, 1u, used == 0u);
        spans[id.x * 2u + 1u].x |= last << 24u;
    }
    let output_slot = base + id.x;
    let dst = output_slot * 4u;
    args[dst] = total;
    args[dst + 1u] = select(0u, 1u, total != 0u);
    args[dst + 2u] = 0u;
    if ((head & 0x20000000u) != 0u) {
        args[dst + 3u] = 0u;
        args[dst + 4u] = output_slot;
    } else {
        args[dst + 3u] = output_slot;
    }
}
