use super::model::*;
use super::prelude::*;

const MIN_REGION_CACHE_ENTRIES: usize = 131_072;
const MAX_REGION_CACHE_ENTRIES: usize = 262_144;
// This is separate from the sparse region manifest: a single decoded image
// already costs 64 KiB at one pixel per block. The session must release old
// references even after the UI evicts images or switches layers.
const SESSION_IMAGE_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn probe_blocking_pool(stage: &'static str) {
    if let Err(error) = crate::tasks::runtime::spawn_io(async move {
        let queued_at = Instant::now();
        match crate::tasks::runtime::blocking::run_io(|| {}).await {
            Ok(()) => tracing::debug!(
                stage,
                queue_delay_ms = queued_at.elapsed().as_millis(),
                "tokio blocking pool probe complete"
            ),
            Err(error) => tracing::warn!(stage, %error, "application blocking pool probe failed"),
        }
    }) {
        tracing::debug!(stage, %error, "application blocking pool probe unavailable");
    }
}

pub(super) fn io_error(message: impl Into<String>) -> bedrock_map_render::BedrockRenderError {
    let message = message.into();
    bedrock_map_render::BedrockRenderError::io(message.clone(), std::io::Error::other(message))
}

pub(super) fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        return (*message).to_string();
    }
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    "unknown panic payload".to_string()
}

pub(super) fn backend_label(
    backend: RenderBackend,
    gpu_backend: RenderGpuBackend,
) -> &'static str {
    match backend {
        RenderBackend::Cpu => "CPU",
        RenderBackend::Auto => "Auto GPU",
        RenderBackend::Wgpu => match gpu_backend {
            RenderGpuBackend::Auto => "Nova Auto",
            RenderGpuBackend::Dx11 => "DX11",
            RenderGpuBackend::Dx12 => "DX12",
            RenderGpuBackend::Vulkan => "Vulkan",
        },
    }
}

pub(super) const fn default_backend() -> RenderBackend {
    RenderBackend::Auto
}

pub(super) const fn default_gpu_backend() -> RenderGpuBackend {
    RenderGpuBackend::Auto
}

const SYSTEM_MEMORY_CACHE_TTL: Duration = Duration::from_secs(5);

static AVAILABLE_SYSTEM_MEMORY_BYTES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static SYSTEM_MEMORY_LAST_REFRESH_UNIX: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static SYSTEM_MEMORY_REFRESH_IN_FLIGHT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

struct SystemMemoryRefreshGuard;

impl Drop for SystemMemoryRefreshGuard {
    fn drop(&mut self) {
        SYSTEM_MEMORY_REFRESH_IN_FLIGHT.store(false, std::sync::atomic::Ordering::Release);
    }
}

pub(super) fn available_system_memory_bytes() -> u64 {
    AVAILABLE_SYSTEM_MEMORY_BYTES.load(std::sync::atomic::Ordering::Acquire)
}

pub(super) fn request_system_memory_refresh(cx: &mut Context<View>) {
    let now_unix = system_memory_unix_now_seconds();
    let last_refresh = SYSTEM_MEMORY_LAST_REFRESH_UNIX.load(std::sync::atomic::Ordering::Acquire);
    let cached = available_system_memory_bytes();
    if cached != 0 && now_unix.saturating_sub(last_refresh) < SYSTEM_MEMORY_CACHE_TTL.as_secs() {
        return;
    }

    if SYSTEM_MEMORY_REFRESH_IN_FLIGHT
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_err()
    {
        return;
    }

    cx.spawn(async move |_handle, cx| {
        let _guard = SystemMemoryRefreshGuard;
        let available_bytes = cx
            .background_spawn(async move { refresh_available_system_memory_bytes() })
            .await;
        AVAILABLE_SYSTEM_MEMORY_BYTES.store(available_bytes, std::sync::atomic::Ordering::Release);
        SYSTEM_MEMORY_LAST_REFRESH_UNIX.store(
            system_memory_unix_now_seconds(),
            std::sync::atomic::Ordering::Release,
        );
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn system_memory_unix_now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn refresh_available_system_memory_bytes() -> u64 {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    system.available_memory()
}

pub(super) fn cpu_chunk_batch_size(worker_count: usize) -> usize {
    worker_count.saturating_mul(4).clamp(4, 32)
}

pub(super) fn session_tile_capacity(layout: RenderLayout) -> usize {
    let side = layout.tile_size().unwrap_or(128).max(1) as usize;
    (SESSION_IMAGE_BYTES / side.saturating_mul(side).saturating_mul(4)).max(1)
}

pub(super) fn tile_manifest_capacity(cpu_budget: RenderCpuBudget) -> usize {
    cpu_budget
        .thread_count()
        .saturating_mul(16_384)
        .clamp(MIN_REGION_CACHE_ENTRIES, MAX_REGION_CACHE_ENTRIES)
}

pub(super) fn ui_tile_memory_budget_bytes(
    viewport: MapViewport,
    texture_layout: RenderLayout,
) -> usize {
    let tile_size = texture_layout
        .tile_size()
        .map_or(128usize, |size| size as usize)
        .max(1);
    let tile_bytes = tile_size.saturating_mul(tile_size).saturating_mul(4);
    // Retained tiles are explicitly protected by the eviction filter. Budget
    // only a modest warm margin on top of the current view, not a fraction of
    // all free RAM as an unconditional minimum, even when zoomed in.
    let visible_budget = visible_tile_count(viewport, tile_size, RETAIN_RADIUS)
        .saturating_mul(tile_bytes);
    let warm_margin = (available_system_memory_bytes() / 256)
        .min(MIN_UI_TILE_MEMORY_BUDGET_BYTES as u64) as usize;
    visible_budget
        .saturating_add(warm_margin)
        .clamp(MIN_UI_TILE_MEMORY_BUDGET_BYTES, MAX_UI_TILE_MEMORY_BUDGET_BYTES)
}

pub(super) fn tile_count_for_viewport(viewport: MapViewport, radius: i32) -> Option<usize> {
    let width_tiles = (viewport.width / DEFAULT_TILE_SIZE / viewport.scale.max(0.01))
        .ceil()
        .max(1.0) as usize;
    let height_tiles = (viewport.height / DEFAULT_TILE_SIZE / viewport.scale.max(0.01))
        .ceil()
        .max(1.0) as usize;
    let radius_tiles = usize::try_from(radius.max(0)).ok()?;
    Some(
        width_tiles
            .saturating_add(radius_tiles.saturating_mul(2))
            .saturating_mul(height_tiles.saturating_add(radius_tiles.saturating_mul(2))),
    )
}

pub(super) fn visible_batch_size(
    base_batch_size: usize,
    visible_tile_count: usize,
    is_dragging: bool,
    is_initial_load: bool,
) -> usize {
    let mut batch_size = base_batch_size.max(1);
    if visible_tile_count >= OVERVIEW_VISIBLE_TILE_THRESHOLD {
        batch_size = batch_size.max(OVERVIEW_VISIBLE_BATCH_LIMIT);
    }
    if is_dragging {
        batch_size = batch_size.min(DRAG_VISIBLE_BATCH_LIMIT.max(1));
    }
    if is_initial_load {
        let first_floor = if visible_tile_count >= OVERVIEW_VISIBLE_TILE_THRESHOLD {
            OVERVIEW_FIRST_VISIBLE_BATCH_LIMIT
        } else {
            FIRST_VISIBLE_BATCH_LIMIT
        };
        batch_size = batch_size.max(first_floor.max(1));
    }
    batch_size
}

pub(super) fn memory_budget_bytes(work_items: usize, cpu_budget: RenderCpuBudget) -> u64 {
    let per_tile_budget = (DEFAULT_TILE_SIZE as u64)
        .saturating_mul(DEFAULT_TILE_SIZE as u64)
        .saturating_mul(8);
    let active_tiles = work_items
        .max(cpu_budget.thread_count())
        .min(cpu_budget.tile_batch_size().max(1));
    let work_budget = per_tile_budget.saturating_mul(active_tiles as u64);
    let available_budget = available_system_memory_bytes() / 8;

    work_budget
        .max(available_budget.min(MAX_RENDER_MEMORY_BUDGET_BYTES))
        .clamp(
            MIN_RENDER_MEMORY_BUDGET_BYTES,
            MAX_RENDER_MEMORY_BUDGET_BYTES,
        )
}

pub(super) fn staging_pool_bytes(work_items: usize, cpu_budget: RenderCpuBudget) -> usize {
    let per_tile_budget = (DEFAULT_TILE_SIZE as usize)
        .saturating_mul(DEFAULT_TILE_SIZE as usize)
        .saturating_mul(4);
    let active_tiles = work_items
        .max(cpu_budget.thread_count())
        .min(cpu_budget.thread_count().saturating_mul(2).max(1));

    per_tile_budget
        .saturating_mul(active_tiles)
        .clamp(MIN_RENDER_STAGING_POOL_BYTES, MAX_RENDER_STAGING_POOL_BYTES)
}

pub(super) fn gpu_status_text(stats: &RenderPipelineStats) -> String {
    if stats.gpu_tiles == 0 {
        if let Some(reason) = stats.gpu_fallback_reason.as_ref() {
            return format!("GPU 已回退 CPU：{}", localize_gpu_reason(reason));
        }
        if matches!(
            stats.resolved_backend,
            ResolvedRenderBackend::WgpuDx12
                | ResolvedRenderBackend::WgpuVulkan
                | ResolvedRenderBackend::Dx11
        ) {
            return format!(
                "GPU 合成已启用，等待可提交批次 · 后端 {} · 回读 {}ms",
                resolved_backend_label_zh(stats.resolved_backend),
                stats.gpu_readback_ms
            );
        }
        return "GPU 未启用或未使用 · 交互默认 CPU；手动切换 GPU 可查看 DX11/Vulkan 诊断"
            .to_string();
    }
    let adapter = stats.gpu_adapter_name.as_deref().unwrap_or("未知适配器");
    let device = stats.gpu_device_name.as_deref().unwrap_or("未知设备");
    format!(
        "GPU 合成已启用 · 后端 {} · {} · {} · {} 瓦片 · 派发 {}ms · 回读 {}ms",
        resolved_backend_label_zh(stats.resolved_backend),
        compact_gpu_name(adapter),
        compact_gpu_name(device),
        stats.gpu_tiles,
        stats.gpu_dispatch_ms,
        stats.gpu_readback_ms
    )
}

pub(super) fn gpu_backend_label_zh(backend: RenderGpuBackend) -> &'static str {
    match backend {
        RenderGpuBackend::Auto => "自动",
        RenderGpuBackend::Dx11 => "DX11",
        RenderGpuBackend::Dx12 => "DX12",
        RenderGpuBackend::Vulkan => "Vulkan",
    }
}

pub(super) fn gpu_backend_status_zh(stats: &RenderPipelineStats) -> String {
    if stats.gpu_tiles == 0 && stats.gpu_fallback_reason.is_none() {
        return "GPU 未启用".to_string();
    }
    format!(
        "请求 {} · 实际 {}",
        gpu_backend_label_zh(stats.gpu_requested_backend),
        gpu_backend_label_zh(stats.gpu_actual_backend)
    )
}

pub(super) fn resolved_backend_label_zh(backend: ResolvedRenderBackend) -> &'static str {
    match backend {
        ResolvedRenderBackend::Cpu => "CPU",
        ResolvedRenderBackend::Dx11 => "DX11",
        ResolvedRenderBackend::WgpuDx12 => "DX12",
        ResolvedRenderBackend::WgpuVulkan => "Vulkan",
        ResolvedRenderBackend::Mixed => "混合",
    }
}

pub(super) fn localize_gpu_reason(reason: &str) -> String {
    let lower = reason.to_ascii_lowercase();
    let prefix = if lower.contains("not compiled") || lower.contains("not enabled") {
        "GPU 后端未编译"
    } else if lower.contains("unavailable") {
        "GPU 后端不可用"
    } else if lower.contains("device") {
        "GPU 设备不可用"
    } else if lower.contains("adapter") {
        "GPU 适配器不可用"
    } else if lower.contains("dx12") {
        "DX12 不可用"
    } else if lower.contains("vulkan") {
        "Vulkan 不可用"
    } else {
        "GPU 错误"
    };
    format!("{prefix}（{reason}）")
}

pub(super) fn compact_gpu_name(name: &str) -> String {
    const MAX_LEN: usize = 48;
    let trimmed = name.trim();
    if trimmed.chars().count() <= MAX_LEN {
        return trimmed.to_string();
    }
    let mut value = trimmed
        .chars()
        .take(MAX_LEN.saturating_sub(1))
        .collect::<String>();
    value.push('…');
    value
}

fn visible_tile_count(viewport: MapViewport, tile_size: usize, radius: i32) -> usize {
    let scale = viewport.scale.max(0.01);
    let tile_screen_size = tile_size as f32 * scale;
    let width = (viewport.width / tile_screen_size).ceil().max(1.0) as usize;
    let height = (viewport.height / tile_screen_size).ceil().max(1.0) as usize;
    let margin = usize::try_from(radius.max(0))
        .unwrap_or(0)
        .saturating_mul(2);
    width
        .saturating_add(margin)
        .saturating_mul(height.saturating_add(margin))
}
