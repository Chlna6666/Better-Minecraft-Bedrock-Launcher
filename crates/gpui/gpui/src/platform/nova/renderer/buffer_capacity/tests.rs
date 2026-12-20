use super::*;

fn frame_buffers() -> FrameResourceBuffers {
    FrameResourceBuffers {
        global_buffer: BufferId::from_parts(1, 1),
        text_raster_buffer: BufferId::from_parts(2, 1),
        quad_buffer: BufferId::from_parts(3, 1),
        quad_capacity: INITIAL_QUADS,
        shadow_buffer: BufferId::from_parts(4, 1),
        shadow_capacity: INITIAL_SHADOWS,
        path_rasterization_vertex_buffer: BufferId::from_parts(5, 1),
        path_rasterization_vertex_capacity: INITIAL_PATH_VERTICES,
        path_sprite_buffer: BufferId::from_parts(6, 1),
        path_sprite_capacity: INITIAL_PATH_SPRITES,
        mono_sprite_buffer: BufferId::from_parts(7, 1),
        mono_sprite_capacity: INITIAL_MONO_SPRITES,
        poly_sprite_buffer: BufferId::from_parts(8, 1),
        poly_sprite_capacity: INITIAL_POLY_SPRITES,
        underline_buffer: BufferId::from_parts(9, 1),
        underline_capacity: INITIAL_UNDERLINES,
        backdrop_blur_pass_buffer: BufferId::from_parts(10, 1),
        backdrop_blur_pass_capacity: INITIAL_BLUR_PASSES,
        backdrop_blur_buffer: BufferId::from_parts(11, 1),
        backdrop_blur_capacity: INITIAL_BLUR_RECORDS,
        animation_value_buffer: BufferId::from_parts(12, 1),
        animation_value_capacity: INITIAL_ANIMATION_VALUES,
    }
}

#[test]
fn every_dependent_binding_uses_the_replacement_buffer_and_actual_capacity() {
    let old = frame_buffers();
    let ids: [BufferId; 5] = std::array::from_fn(|index| BufferId::from_parts(20 + index as u32, 1));
    let sizes = [128, 128, 512, 128, 256];
    let mut grown = old;
    let streams = [
        BufferStream::Shadow, BufferStream::PathSprites,
        BufferStream::MonoSprites, BufferStream::PolySprites,
    ];
    for (index, stream) in streams.into_iter().enumerate() {
        stream.replace(&mut grown, ids[index], sizes[index]);
        assert_eq!(stream.allocation(grown).0, ids[index]);
        assert_eq!(stream.allocation(grown).1, sizes[index]);
    }
    grown.animation_value_buffer = ids[4];
    grown.animation_value_capacity = sizes[4];
    let view = TextureViewId::from_parts(1, 1);
    let sampler = SamplerId::from_parts(1, 1);
    let sets = [
        quad_resource_bindings(&grown),
        shadow_resource_bindings(&grown),
        underline_resource_bindings(&grown),
        path_resource_bindings(&grown, view, sampler),
        mono_atlas_resource_bindings(grown, view, sampler),
        poly_atlas_resource_bindings(grown, view, sampler),
        backdrop_blur_pass_resource_bindings(&grown, view, sampler),
        backdrop_blur_resource_bindings(&grown, view, sampler),
    ];
    let expected = [
        128 * PACKED_SHADOW_BYTES,
        128 * PACKED_PATH_SPRITE_BYTES,
        512 * PACKED_MONO_SPRITE_BYTES,
        128 * PACKED_POLY_SPRITE_BYTES,
        256 * PACKED_ANIMATION_VALUE_BYTES,
    ];
    let replaced = [
        old.shadow_buffer, old.path_sprite_buffer, old.mono_sprite_buffer,
        old.poly_sprite_buffer, old.animation_value_buffer,
    ];
    let mut references = [0; 5];
    for set in sets {
        for binding in set {
            if let BindingResource::Buffer(buffer) = binding.resource {
                assert!(
                    !replaced.contains(&buffer.buffer),
                    "old growable buffer must not remain bound"
                );
                if let Some(index) = ids.iter().position(|id| *id == buffer.buffer) {
                    assert_eq!(buffer.size, expected[index] as u64);
                    references[index] += 1;
                }
            }
        }
    }
    assert_eq!(references, [1, 1, 1, 1, 7]);
    assert_eq!(old.animation_value_capacity, INITIAL_ANIMATION_VALUES);
}

#[test]
fn growth_rejects_an_in_flight_slot_and_accepts_the_other_slot() {
    assert!(validate_growth_slot(0, [0].into_iter()).is_err());
    assert!(validate_growth_slot(1, [0].into_iter()).is_ok());
    assert!(validate_growth_slot(1, [0, 1].into_iter()).is_err());
    assert!(validate_growth_slot(0, [].into_iter()).is_ok());
}

#[test]
fn growth_is_bounded_by_device_bytes_and_keeps_whole_triangles() {
    let grow = |required| next_capacity(64, required, 64, 1, 1000 * 64);
    assert_eq!(grow(0).unwrap(), 64);
    assert_eq!(grow(64).unwrap(), 64);
    assert_eq!(grow(65).unwrap(), 128);
    assert_eq!(grow(513).unwrap(), 1000);
    assert_eq!(grow(1000).unwrap(), 1000);
    assert!(grow(1001).is_err());
    assert!(grow(usize::MAX).is_err());
    let stride = PACKED_PATH_RASTERIZATION_VERTEX_BYTES;
    let bytes = (65_540 * stride) as u64;
    assert_eq!(next_capacity(6, 65_538, stride, 3, bytes).unwrap(), 65_538);
    assert!(next_capacity(6, 65_541, stride, 3, bytes).is_err());
}

#[test]
fn every_stream_grows_past_the_old_frame_caps_from_small_allocations() {
    let buffers = frame_buffers();
    for (stream, old_limit) in [
        (BufferStream::Quad, 8192), (BufferStream::Shadow, 4096),
        (BufferStream::PathVertices, 65_535), (BufferStream::PathSprites, 4096),
        (BufferStream::MonoSprites, 8192), (BufferStream::PolySprites, 4096),
        (BufferStream::Underlines, 4096), (BufferStream::BlurPasses, 2048),
        (BufferStream::BlurRecords, 1024),
    ] {
        let (_, initial, stride) = stream.allocation(buffers);
        let group = if stream == BufferStream::PathVertices { 3 } else { 1 };
        assert!(initial > 0 && initial < old_limit);
        let capacity = next_capacity(initial, old_limit + group, stride, group, 16 << 20).unwrap();
        assert!(capacity > old_limit);
        assert_eq!(capacity % group, 0);
    }
    assert!(next_capacity(INITIAL_ANIMATION_VALUES, 40_000, 64, 1, 16 << 20).unwrap() >= 40_000);
}
