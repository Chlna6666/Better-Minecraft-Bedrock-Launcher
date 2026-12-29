// The first half of the indirect table belongs to the culler. A run
// concatenates up to 128 surviving triangle lists in their original order.
@group(0) @binding(0) var<storage, read> groups: array<vec4<u32>>;
@group(0) @binding(1) var<storage, read_write> args: array<u32>;
@group(0) @binding(2) var<storage, read_write> spans: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read> draw_slots: array<u32>;

fn group_word(index: u32) -> u32 {
    return groups[1u + index / 4u][index % 4u];
}

// Emit two root constants and a native DRAW(_INDEXED) record directly.
// The indexed base is applied by the vertex shader, never twice by the IA.
fn emit_native(at: u32, vertex: u32, instance: u32, count: u32, instances: u32) {
    args[at] = vertex;
    args[at + 1u] = instance;
    args[at + 2u] = count;
    args[at + 3u] = instances;
    args[at + 4u] = 0u;
    args[at + 5u] = 0u;
    args[at + 6u] = 0u;
    args[at + 7u] = 0u;
}

@compute @workgroup_size(64)
fn cs_order_draws(@builtin(global_invocation_id) id: vec3<u32>) {
    let header = groups[0];
    if (id.x >= header.x) { return; }
    let dst = header.y * 4u + id.x * 8u;
    if (header.z == 1u) {
        let src = group_word(id.x) * 4u;
        emit_native(dst, 0u, args[src + 3u], args[src], args[src + 1u]);
        return;
    }
    let range = group_word(header.w + id.x);
    let first = range & 0x00ffffffu;
    let length = (range >> 24u) + 1u;
    var draw: vec2<u32>;
    if (length == 1u) {
        let src = group_word(first) * 4u;
        draw = vec2<u32>(select(0u, args[src], args[src + 1u] != 0u), args[src + 3u]);
    } else {
        // ceil(length/4) span pairs fit in floor(length/2) for non-singletons.
        draw = gather(first, length, first / 2u, true);
    }
    if (header.z == 2u) {
        // Keep in sync with INDEX_COUNT in generated_runs.rs. Emit every
        // reserved record, including zeroes for culled or shortened runs.
        let segment = group_word(header.w + header.x + id.x);
        let offset = header.y * 4u + (segment & 0xfffffu) * 8u;
        let capacity = 131072u * 6u;
        var remaining = draw.x;
        for (var part = 0u; part < (segment >> 20u); part++) {
            let at = offset + part * 8u;
            let count = min(remaining, capacity);
            emit_native(at, part * capacity, draw.y, count, select(0u, 1u, count != 0u));
            remaining -= count;
        }
        return;
    }
    emit_native(dst, 0u, draw.y, draw.x, select(0u, 1u, draw.x != 0u));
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
    let draw = gather(start, chunks * 4u, id.x, false);
    let total = draw.x;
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

fn gather(start: u32, length: u32, span: u32, ordered: bool) -> vec2<u32> {
    var single = 0u;
    var ends = vec4<u32>(0xffffffffu);
    var physical = vec4<u32>(0u);
    var total = 0u;
    var used = 0u;
    var output = 2u * span;
    for (var row = 0u; row * 4u < length; row++) {
        var slots = vec4<u32>(0xffffffffu);
        if (!ordered) {
            slots = groups[start + row];
            slots.x &= 0x00ffffffu;
        }
        for (var i = 0u; i < 4u; i++) {
            var slot = slots[i];
            if (ordered) {
                let offset = row * 4u + i;
                if (offset >= length) { break; }
                slot = group_word(start + offset);
            }
            if (slot == 0xffffffffu) { break; }
            let count = args[slot * 4u];
            if (count == 0u || args[slot * 4u + 1u] == 0u) { continue; }
            if (total == 0u) { single = slot; }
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
    // A single survivor uses the original culler address. Do not write
    // or search a span table on every vertex of this run.
    // DX11 linear indirect constants derive the instance from the row
    // offset. Only DX12 can substitute a different instance address.
    if (ordered && used == 1u && output == 2u * span) {
        return vec2<u32>(total, args[single * 4u + 3u]);
    }
    if (used != 0u) {
        spans[output] = ends;
        spans[output + 1u] = physical;
    }
    if (total != 0u) {
        // One thread owns all blocks of the run. Store the last populated
        // block in the unused high byte of its first physical slot.
        let last = (output / 2u) - span - select(0u, 1u, used == 0u);
        spans[span * 2u + 1u].x |= last << 24u;
    }
    return vec2<u32>(total, arrayLength(&draw_slots) + span);
}
