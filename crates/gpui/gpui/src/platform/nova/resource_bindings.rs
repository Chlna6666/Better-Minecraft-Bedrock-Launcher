use super::*;

pub(super) struct AtlasResourceDescriptor {
    pub(super) mono_sprite_bind_group_layout: BindGroupLayoutId,
    pub(super) poly_sprite_bind_group_layout: BindGroupLayoutId,
    pub(super) frame_buffers: Vec<FrameResourceBuffers>,
    pub(super) sampler: SamplerId,
}

pub(super) fn path_resource_bindings(
    buffers: &FrameResourceBuffers,
    path_texture_view: TextureViewId,
    sampler: SamplerId,
) -> Vec<BindGroupEntry> {
    vec![
        BindGroupEntry {
            binding: 0,
            resource: BindingResource::Buffer(BufferBinding {
                buffer: buffers.global_buffer,
                offset: 0,
                size: GLOBAL_UPLOAD_BYTES as u64,
                stride: None,
            }),
        },
        BindGroupEntry {
            binding: 4,
            resource: BindingResource::Texture(TextureBinding {
                texture_view: path_texture_view,
            }),
        },
        BindGroupEntry {
            binding: 5,
            resource: BindingResource::Sampler(SamplerBinding { sampler }),
        },
        BindGroupEntry {
            binding: 6,
            resource: BindingResource::Buffer(BufferBinding {
                buffer: buffers.path_sprite_buffer,
                offset: 0,
                size: (buffers.path_sprite_capacity * PACKED_PATH_SPRITE_BYTES) as u64,
                stride: Some(PACKED_PATH_SPRITE_BYTES as u32),
            }),
        },
    ]
}

pub(super) fn backdrop_blur_pass_resource_bindings(
    buffers: &FrameResourceBuffers,
    source_texture_view: TextureViewId,
    sampler: SamplerId,
) -> Vec<BindGroupEntry> {
    vec![
        BindGroupEntry {
            binding: 4,
            resource: BindingResource::Texture(TextureBinding {
                texture_view: source_texture_view,
            }),
        },
        BindGroupEntry {
            binding: 5,
            resource: BindingResource::Sampler(SamplerBinding { sampler }),
        },
        BindGroupEntry {
            binding: 15,
            resource: BindingResource::Buffer(BufferBinding {
                buffer: buffers.backdrop_blur_pass_buffer,
                offset: 0,
                size: (buffers.backdrop_blur_pass_capacity * BACKDROP_BLUR_PASS_BYTES) as u64,
                stride: Some(BACKDROP_BLUR_PASS_BYTES as u32),
            }),
        },
        BindGroupEntry {
            binding: 17,
            resource: BindingResource::Buffer(BufferBinding {
                buffer: buffers.animation_value_buffer,
                offset: 0,
                size: (buffers.animation_value_capacity * PACKED_ANIMATION_VALUE_BYTES) as u64,
                stride: Some(PACKED_ANIMATION_VALUE_BYTES as u32),
            }),
        },
    ]
}

pub(super) fn backdrop_blur_resource_bindings(
    buffers: &FrameResourceBuffers,
    source_texture_view: TextureViewId,
    sampler: SamplerId,
) -> Vec<BindGroupEntry> {
    vec![
        BindGroupEntry {
            binding: 0,
            resource: BindingResource::Buffer(BufferBinding {
                buffer: buffers.global_buffer,
                offset: 0,
                size: GLOBAL_UPLOAD_BYTES as u64,
                stride: None,
            }),
        },
        BindGroupEntry {
            binding: 4,
            resource: BindingResource::Texture(TextureBinding {
                texture_view: source_texture_view,
            }),
        },
        BindGroupEntry {
            binding: 5,
            resource: BindingResource::Sampler(SamplerBinding { sampler }),
        },
        BindGroupEntry {
            binding: 16,
            resource: BindingResource::Buffer(BufferBinding {
                buffer: buffers.backdrop_blur_buffer,
                offset: 0,
                size: (buffers.backdrop_blur_capacity * PACKED_BACKDROP_BLUR_BYTES) as u64,
                stride: Some(PACKED_BACKDROP_BLUR_BYTES as u32),
            }),
        },
        BindGroupEntry {
            binding: 17,
            resource: BindingResource::Buffer(BufferBinding {
                buffer: buffers.animation_value_buffer,
                offset: 0,
                size: (buffers.animation_value_capacity * PACKED_ANIMATION_VALUE_BYTES) as u64,
                stride: Some(PACKED_ANIMATION_VALUE_BYTES as u32),
            }),
        },
    ]
}
