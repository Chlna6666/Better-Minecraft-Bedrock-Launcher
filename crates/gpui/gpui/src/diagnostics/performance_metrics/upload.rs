use std::sync::atomic::Ordering;
use std::time::Duration;

use super::AllocatorBucketMetricsSnapshot;
use super::store::shared_metrics;

/// Per-category Nova frame upload diagnostics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameUploadBreakdown {
    /// Number of encoded scene primitives.
    pub encoded_primitives: usize,
    /// Quad count before partial uploads or buffer reuse.
    pub encoded_quads: usize,
    /// Number of encoded prepared batches.
    pub encoded_batches: usize,
    /// Encoded quad bytes.
    pub quad_bytes: usize,
    /// Encoded shadow bytes.
    pub shadow_bytes: usize,
    /// Encoded path geometry and sprite bytes.
    pub path_bytes: usize,
    /// Encoded monochrome sprite bytes.
    pub mono_sprite_bytes: usize,
    /// Encoded polychrome sprite bytes.
    pub poly_sprite_bytes: usize,
    /// Encoded underline bytes.
    pub underline_bytes: usize,
    /// Encoded backdrop blur descriptor bytes.
    pub backdrop_blur_bytes: usize,
    /// Encoded animation binding and value bytes.
    pub animation_bytes: usize,
}

/// Records per-category bytes encoded for the latest Nova frame submission.
pub fn record_frame_upload_breakdown(breakdown: FrameUploadBreakdown) {
    let metrics = shared_metrics();
    for (target, value) in [
        (
            &metrics.encoded_scene_primitives,
            breakdown.encoded_primitives,
        ),
        (&metrics.encoded_scene_batches, breakdown.encoded_batches),
        (&metrics.encoded_quads, breakdown.encoded_quads),
        (&metrics.quad_upload_bytes, breakdown.quad_bytes),
        (&metrics.shadow_upload_bytes, breakdown.shadow_bytes),
        (&metrics.path_upload_bytes, breakdown.path_bytes),
        (
            &metrics.mono_sprite_upload_bytes,
            breakdown.mono_sprite_bytes,
        ),
        (
            &metrics.poly_sprite_upload_bytes,
            breakdown.poly_sprite_bytes,
        ),
        (&metrics.underline_upload_bytes, breakdown.underline_bytes),
        (
            &metrics.backdrop_blur_upload_bytes,
            breakdown.backdrop_blur_bytes,
        ),
        (&metrics.animation_upload_bytes, breakdown.animation_bytes),
    ] {
        target.store(value as u64, Ordering::Relaxed);
    }
}

/// Records atlas upload work completed by the active renderer.
pub fn record_atlas_upload_metrics(bytes: usize, tiles: usize, duration: Duration) {
    let metrics = shared_metrics();
    metrics.total_atlas_upload_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    metrics
        .atlas_upload_bytes
        .fetch_add(bytes as u64, Ordering::Relaxed);
    metrics
        .atlas_upload_tiles
        .fetch_add(tiles as u64, Ordering::Relaxed);
    metrics.atlas_upload_micros.fetch_add(
        duration.as_micros().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
}

/// Records CPU time spent packing the latest scene into Nova upload buffers.
pub fn record_scene_pack_time(duration: Duration) {
    shared_metrics().scene_pack_micros.store(
        duration.as_micros().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
}

/// Records the CPU work used to encode and signature the latest Nova scene.
pub(crate) fn record_nova_scene_prepare_metrics(
    encode_time: Duration,
    signature_time: Duration,
    hashed_bytes: usize,
    retained_chunk_hits: usize,
    retained_chunk_misses: usize,
    retained_chunk_reused_bytes: usize,
    retained_key_hit: bool,
    static_stream_hits: usize,
    static_stream_misses: usize,
) {
    let metrics = shared_metrics();
    metrics.scene_encode_micros.store(
        encode_time.as_micros().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
    metrics.scene_signature_micros.store(
        signature_time.as_micros().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
    metrics
        .scene_hashed_bytes
        .store(hashed_bytes as u64, Ordering::Relaxed);
    metrics
        .retained_chunk_hits
        .store(retained_chunk_hits as u64, Ordering::Relaxed);
    metrics
        .retained_chunk_misses
        .store(retained_chunk_misses as u64, Ordering::Relaxed);
    metrics
        .retained_chunk_reused_bytes
        .store(retained_chunk_reused_bytes as u64, Ordering::Relaxed);
    metrics
        .retained_upload_key_hit
        .store(u64::from(retained_key_hit), Ordering::Relaxed);
    metrics
        .static_stream_hits
        .store(static_stream_hits as u64, Ordering::Relaxed);
    metrics
        .static_stream_misses
        .store(static_stream_misses as u64, Ordering::Relaxed);
}

/// Records time blocked waiting for a reusable Nova frame-resource slot.
pub(crate) fn record_frame_slot_wait(duration: Duration) {
    shared_metrics().frame_slot_wait_micros.store(
        duration.as_micros().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
}

/// Adds CPU time spent in Nova buffer batches for the latest frame.
pub(crate) fn record_nova_buffer_upload_time(duration: Duration) {
    shared_metrics().buffer_upload_micros.fetch_add(
        duration.as_micros().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
}

/// Upload accounting for a successful Nova buffer batch, excluding textures and atlases.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct BufferUploadMetrics {
    pub requested_writes: u64,
    pub requested_bytes: u64,
    pub writes: u64,
    pub bytes: u64,
    pub backend_calls: u64,
    pub backend_bytes: u64,
}

pub(crate) fn record_nova_buffer_upload_metrics(upload: BufferUploadMetrics) {
    let metrics = shared_metrics();
    for (counter, value) in [
        (&metrics.buffer_upload_batches, u64::from(upload.writes > 0)),
        (
            &metrics.buffer_upload_requested_writes,
            upload.requested_writes,
        ),
        (
            &metrics.buffer_upload_requested_bytes,
            upload.requested_bytes,
        ),
        (&metrics.buffer_upload_writes, upload.writes),
        (&metrics.buffer_upload_bytes, upload.bytes),
        (&metrics.buffer_upload_backend_calls, upload.backend_calls),
        (&metrics.buffer_upload_backend_bytes, upload.backend_bytes),
    ] {
        counter.fetch_add(value, Ordering::Relaxed);
    }
}

/// Records upload bytes for the latest frame.
pub fn record_upload_bytes(bytes: usize) {
    shared_metrics()
        .upload_bytes
        .fetch_add(bytes as u64, Ordering::Relaxed);
}

/// Records bytes uploaded by explicit POD/bytemuck upload paths.
pub fn record_pod_upload_bytes(bytes: usize) {
    shared_metrics()
        .pod_upload_bytes
        .fetch_add(bytes as u64, Ordering::Relaxed);
}

/// Clears latest-frame upload and renderer cache counters before a new submission.
pub fn reset_frame_upload_metrics() {
    let metrics = shared_metrics();
    metrics.scene_pack_micros.store(0, Ordering::Relaxed);
    metrics.scene_encode_micros.store(0, Ordering::Relaxed);
    metrics.scene_signature_micros.store(0, Ordering::Relaxed);
    metrics.scene_hashed_bytes.store(0, Ordering::Relaxed);
    metrics.retained_chunk_hits.store(0, Ordering::Relaxed);
    metrics.retained_chunk_misses.store(0, Ordering::Relaxed);
    metrics
        .retained_chunk_reused_bytes
        .store(0, Ordering::Relaxed);
    metrics.retained_upload_key_hit.store(0, Ordering::Relaxed);
    metrics.static_stream_hits.store(0, Ordering::Relaxed);
    metrics.static_stream_misses.store(0, Ordering::Relaxed);
    metrics.frame_slot_wait_micros.store(0, Ordering::Relaxed);
    metrics.buffer_upload_micros.store(0, Ordering::Relaxed);
    for counter in [
        &metrics.buffer_upload_batches,
        &metrics.buffer_upload_requested_writes,
        &metrics.buffer_upload_requested_bytes,
        &metrics.buffer_upload_writes,
        &metrics.buffer_upload_bytes,
        &metrics.buffer_upload_backend_calls,
        &metrics.buffer_upload_backend_bytes,
    ] {
        counter.store(0, Ordering::Relaxed);
    }
    metrics.atlas_upload_bytes.store(0, Ordering::Relaxed);
    metrics.atlas_upload_tiles.store(0, Ordering::Relaxed);
    metrics.atlas_upload_micros.store(0, Ordering::Relaxed);
    metrics.upload_bytes.store(0, Ordering::Relaxed);
    metrics.pod_upload_bytes.store(0, Ordering::Relaxed);
    metrics.bind_group_creations.store(0, Ordering::Relaxed);
    metrics.bind_group_cache_hits.store(0, Ordering::Relaxed);
    metrics.bind_group_cache_misses.store(0, Ordering::Relaxed);
    metrics.gpu_cache_hits.store(0, Ordering::Relaxed);
    metrics.gpu_cache_misses.store(0, Ordering::Relaxed);
}

/// Records gpu bind group creation count for the latest renderer submission.
pub fn record_bind_group_creations(count: usize) {
    shared_metrics()
        .bind_group_creations
        .store(count as u64, Ordering::Relaxed);
}

/// Records gpu bind group cache hit/miss counts for the latest renderer submission.
pub fn record_bind_group_cache_metrics(hits: usize, misses: usize) {
    let metrics = shared_metrics();
    metrics
        .bind_group_cache_hits
        .store(hits as u64, Ordering::Relaxed);
    metrics
        .bind_group_cache_misses
        .store(misses as u64, Ordering::Relaxed);
}

/// Records upload arena capacity and use for the latest renderer submission.
pub fn record_upload_arena_metrics(
    uniform_capacity: usize,
    storage_capacity: usize,
    uniform_used: usize,
    storage_used: usize,
) {
    let metrics = shared_metrics();
    metrics
        .upload_arena_uniform_capacity
        .store(uniform_capacity as u64, Ordering::Relaxed);
    metrics
        .upload_arena_storage_capacity
        .store(storage_capacity as u64, Ordering::Relaxed);
    metrics
        .upload_arena_uniform_used
        .store(uniform_used as u64, Ordering::Relaxed);
    metrics
        .upload_arena_storage_used
        .store(storage_used as u64, Ordering::Relaxed);
}

/// Records high-level GPU resource cache hit/miss counts for the latest renderer submission.
pub fn record_gpu_cache_metrics(hits: usize, misses: usize) {
    let metrics = shared_metrics();
    metrics.gpu_cache_hits.store(hits as u64, Ordering::Relaxed);
    metrics
        .gpu_cache_misses
        .store(misses as u64, Ordering::Relaxed);
}

/// Records allocator and HAL memory accounting for the active renderer.
pub fn record_allocator_metrics(
    allocator_allocated_bytes: usize,
    allocator_reserved_bytes: usize,
    allocator_block_count: usize,
    allocator_allocation_count: usize,
    allocator_gpu_only: AllocatorBucketMetricsSnapshot,
    allocator_cpu_to_gpu: AllocatorBucketMetricsSnapshot,
    allocator_gpu_to_cpu: AllocatorBucketMetricsSnapshot,
    hal_buffer_memory_bytes: usize,
    hal_texture_memory_bytes: usize,
    hal_acceleration_structure_memory_bytes: usize,
    hal_memory_allocation_count: usize,
    core_staging_buffer_live_bytes: usize,
    core_staging_buffer_peak_live_bytes: usize,
    core_staging_buffer_created_bytes: usize,
    core_staging_buffer_pending_bytes: usize,
    core_staging_buffer_peak_pending_bytes: usize,
    core_staging_buffer_live_count: usize,
    core_staging_buffer_peak_live_count: usize,
    core_staging_buffer_pending_count: usize,
    core_staging_buffer_peak_pending_count: usize,
) {
    let metrics = shared_metrics();
    metrics
        .allocator_allocated_bytes
        .store(allocator_allocated_bytes as u64, Ordering::Relaxed);
    metrics
        .allocator_reserved_bytes
        .store(allocator_reserved_bytes as u64, Ordering::Relaxed);
    metrics
        .allocator_block_count
        .store(allocator_block_count as u64, Ordering::Relaxed);
    metrics
        .allocator_allocation_count
        .store(allocator_allocation_count as u64, Ordering::Relaxed);
    metrics
        .allocator_gpu_only_allocated_bytes
        .store(allocator_gpu_only.allocated_bytes as u64, Ordering::Relaxed);
    metrics
        .allocator_gpu_only_reserved_bytes
        .store(allocator_gpu_only.reserved_bytes as u64, Ordering::Relaxed);
    metrics
        .allocator_gpu_only_block_count
        .store(allocator_gpu_only.block_count as u64, Ordering::Relaxed);
    metrics.allocator_gpu_only_committed_allocated_bytes.store(
        allocator_gpu_only.committed_allocated_bytes as u64,
        Ordering::Relaxed,
    );
    metrics.allocator_gpu_only_committed_allocation_count.store(
        allocator_gpu_only.committed_allocation_count as u64,
        Ordering::Relaxed,
    );
    metrics.allocator_cpu_to_gpu_allocated_bytes.store(
        allocator_cpu_to_gpu.allocated_bytes as u64,
        Ordering::Relaxed,
    );
    metrics.allocator_cpu_to_gpu_reserved_bytes.store(
        allocator_cpu_to_gpu.reserved_bytes as u64,
        Ordering::Relaxed,
    );
    metrics
        .allocator_cpu_to_gpu_block_count
        .store(allocator_cpu_to_gpu.block_count as u64, Ordering::Relaxed);
    metrics
        .allocator_cpu_to_gpu_committed_allocated_bytes
        .store(
            allocator_cpu_to_gpu.committed_allocated_bytes as u64,
            Ordering::Relaxed,
        );
    metrics
        .allocator_cpu_to_gpu_committed_allocation_count
        .store(
            allocator_cpu_to_gpu.committed_allocation_count as u64,
            Ordering::Relaxed,
        );
    metrics.allocator_gpu_to_cpu_allocated_bytes.store(
        allocator_gpu_to_cpu.allocated_bytes as u64,
        Ordering::Relaxed,
    );
    metrics.allocator_gpu_to_cpu_reserved_bytes.store(
        allocator_gpu_to_cpu.reserved_bytes as u64,
        Ordering::Relaxed,
    );
    metrics
        .allocator_gpu_to_cpu_block_count
        .store(allocator_gpu_to_cpu.block_count as u64, Ordering::Relaxed);
    metrics
        .allocator_gpu_to_cpu_committed_allocated_bytes
        .store(
            allocator_gpu_to_cpu.committed_allocated_bytes as u64,
            Ordering::Relaxed,
        );
    metrics
        .allocator_gpu_to_cpu_committed_allocation_count
        .store(
            allocator_gpu_to_cpu.committed_allocation_count as u64,
            Ordering::Relaxed,
        );
    metrics
        .hal_buffer_memory_bytes
        .store(hal_buffer_memory_bytes as u64, Ordering::Relaxed);
    metrics
        .hal_texture_memory_bytes
        .store(hal_texture_memory_bytes as u64, Ordering::Relaxed);
    metrics.hal_acceleration_structure_memory_bytes.store(
        hal_acceleration_structure_memory_bytes as u64,
        Ordering::Relaxed,
    );
    metrics
        .hal_memory_allocation_count
        .store(hal_memory_allocation_count as u64, Ordering::Relaxed);
    metrics
        .core_staging_buffer_live_bytes
        .store(core_staging_buffer_live_bytes as u64, Ordering::Relaxed);
    metrics.core_staging_buffer_peak_live_bytes.store(
        core_staging_buffer_peak_live_bytes as u64,
        Ordering::Relaxed,
    );
    metrics
        .core_staging_buffer_created_bytes
        .store(core_staging_buffer_created_bytes as u64, Ordering::Relaxed);
    metrics
        .core_staging_buffer_pending_bytes
        .store(core_staging_buffer_pending_bytes as u64, Ordering::Relaxed);
    metrics.core_staging_buffer_peak_pending_bytes.store(
        core_staging_buffer_peak_pending_bytes as u64,
        Ordering::Relaxed,
    );
    metrics
        .core_staging_buffer_live_count
        .store(core_staging_buffer_live_count as u64, Ordering::Relaxed);
    metrics.core_staging_buffer_peak_live_count.store(
        core_staging_buffer_peak_live_count as u64,
        Ordering::Relaxed,
    );
    metrics
        .core_staging_buffer_pending_count
        .store(core_staging_buffer_pending_count as u64, Ordering::Relaxed);
    metrics.core_staging_buffer_peak_pending_count.store(
        core_staging_buffer_peak_pending_count as u64,
        Ordering::Relaxed,
    );
}
