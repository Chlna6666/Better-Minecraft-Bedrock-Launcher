use super::layout::{line, section as panel_card};
use super::readout::{
    LogLevelTone, bytes_to_human, detect_log_tone, history_ratio, measured_frame_ms,
    window_geometry,
};
use super::visual::VisualTools;
use crate::i18n::Locale;
use crate::plugins::runtime::{PluginMemoryReport, PluginMemorySnapshot};
use crate::ui::components::button;
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::components::tabs::{TabItem, Tabs, segmented_colors};
use crate::ui::components::toast;
use crate::ui::state::i18n::I18n;
use crate::ui::state::theme::ThemeState;
use crate::ui::state::update::UpdateState;
use crate::ui::theme::ThemeColors;
use crate::ui::window::debug::devtools;
use crate::ui::window::debug::state::{
    DebugRuntimeSnapshot, DebugState, refresh_realtime_window_metrics, snapshot_runtime_metrics,
};
use crate::utils::file_ops;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

const GLOBAL_IMAGE_ASSET_SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const DEBUG_INITIAL_REFRESH_DELAY: Duration = Duration::from_millis(500);
const DEBUG_REALTIME_REFRESH_INTERVAL: Duration = Duration::from_millis(100);
const DEBUG_SLOW_REFRESH_INTERVAL: Duration = Duration::from_millis(1500);
const DEBUG_CONSOLE_RENDER_LINE_LIMIT: usize = 96;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DebugTab {
    Overview,
    Elements,
    Performance,
    Console,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConsoleFilter {
    All,
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConsoleSource {
    LatestLog,
    StallWatch,
}

pub struct DebugView {
    pub(super) visual: VisualTools,
    pub(super) history_snapshot: Option<super::state::DebugInspectorSnapshot>,
    _realtime_refresh_task: Option<Task<()>>,
    _slow_refresh_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    log_tail: SharedString,
    log_tail_last_updated: Option<std::time::SystemTime>,
    log_tail_error: Option<SharedString>,
    stall_log_tail: SharedString,
    stall_log_last_updated: Option<std::time::SystemTime>,
    stall_log_error: Option<SharedString>,
    runtime: DebugRuntimeSnapshot,
    tab: DebugTab,
    console_filter: ConsoleFilter,
    console_source: ConsoleSource,
}

impl DebugView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let log_path = file_ops::logs_dir().join("latest.log");
        let stall_log_path = file_ops::logs_dir().join("ui_foreground_stall.log");
        record_debug_window_metrics(window);
        window.set_inactive_dirty_frame_retry_interval(Some(DEBUG_REALTIME_REFRESH_INTERVAL));
        window.set_inactive_dirty_redraw_enabled(true);
        let mut visual = VisualTools::default();
        visual.target = devtools::find_window_by_id(cx.global::<DebugState>().main_window_id, cx);
        cx.on_release(|this, cx| this.visual.release(cx)).detach();
        let subscriptions = vec![
            cx.observe_global::<ThemeState>(|_, cx| cx.notify()),
            cx.observe_global::<I18n>(|_this, cx| cx.notify()),
            cx.observe_global::<DebugState>(|this, cx| {
                if matches!(this.tab, DebugTab::Overview | DebugTab::Elements) {
                    cx.notify();
                }
            }),
            cx.observe_window_bounds(window, |_, window, _cx| {
                record_debug_window_metrics(window);
            }),
        ];
        cx.on_next_frame(window, |_, window, _cx| {
            crate::ui::window::debug::state::record_debug_gpu_specs(window.gpu_specs());
        });

        let realtime_refresh_task = cx.spawn(async move |handle, cx| {
            loop {
                Timer::after(DEBUG_REALTIME_REFRESH_INTERVAL).await;
                let _ = handle.update(cx, |this, cx| {
                    let debug = cx.global::<DebugState>().clone();
                    let previous_main =
                        main_window_realtime_metric(&this.runtime, debug.main_window_id);

                    refresh_realtime_window_metrics(&mut this.runtime);
                    bind_window_roles(&mut this.runtime, &debug);

                    let current_main =
                        main_window_realtime_metric(&this.runtime, debug.main_window_id);
                    let main_changed = previous_main != current_main;

                    // A debug-window redraw updates its own request/draw counters. Never use those
                    // counters to trigger another redraw, otherwise the diagnostics window becomes
                    // a self-sustaining foreground render loop while the observed main window is idle.
                    if main_changed {
                        let frame_time_ms = this.runtime.main_frame_time_ms;
                        let fresh_draw = current_main.as_ref().is_some_and(|current| {
                            current.frame_duration_sample_count != 0
                                && previous_main.as_ref().is_none_or(|previous| {
                                    previous.window_id != current.window_id
                                        || current.draw_count != previous.draw_count
                                })
                        });
                        if fresh_draw {
                            this.runtime.frame_time_history_ms.push_back(frame_time_ms);
                            while this.runtime.frame_time_history_ms.len() > 180 {
                                let _ = this.runtime.frame_time_history_ms.pop_front();
                            }
                        }

                        if matches!(this.tab, DebugTab::Overview | DebugTab::Performance) {
                            cx.notify();
                        }
                    }
                });
            }
        });

        let slow_refresh_task = cx.spawn(async move |handle, cx| {
            let mut refresh_delay = DEBUG_INITIAL_REFRESH_DELAY;
            loop {
                Timer::after(refresh_delay).await;
                refresh_delay = DEBUG_SLOW_REFRESH_INTERVAL;

                let log_path = log_path.clone();
                let stall_log_path = stall_log_path.clone();
                let read_task = cx.background_spawn(async move {
                    (
                        read_text_file_tail(&log_path, 64 * 1024),
                        read_text_file_tail(&stall_log_path, 48 * 1024),
                        snapshot_runtime_metrics(),
                    )
                });

                let (latest_log, stall_log, runtime) = read_task.await;
                let _ = handle.update(cx, |this, cx| {
                    let now = Instant::now();
                    let mut runtime = runtime;
                    let debug = cx.global::<DebugState>().clone();
                    bind_window_roles(&mut runtime, &debug);

                    runtime.frame_time_history_ms = this.runtime.frame_time_history_ms.clone();

                    if this
                        .runtime
                        .gpui_global_image_assets_sampled_at
                        .is_none_or(|sampled_at| {
                            now.saturating_duration_since(sampled_at)
                                >= GLOBAL_IMAGE_ASSET_SAMPLE_INTERVAL
                        })
                    {
                        let global_image_assets = cx.global_image_asset_cache_snapshot();
                        let gpui_memory = cx.gpui_memory_snapshot();
                        runtime.image_asset_cache_entries = gpui_memory.image_asset_cache_entries;
                        runtime.image_asset_compressed_bytes =
                            gpui_memory.image_asset_compressed_bytes;
                        runtime.image_asset_total_resident_bytes =
                            gpui_memory.image_asset_resident_bytes;
                        runtime.render_image_cpu_bytes = gpui_memory.render_image_cpu_bytes;
                        runtime.render_image_gpu_texture_bytes =
                            gpui_memory.render_image_gpu_texture_bytes;
                        runtime.icon_cache_entries = gpui_memory.icon_cache_entries;
                        runtime.icon_cache_resident_bytes = gpui_memory.icon_cache_resident_bytes;
                        runtime.atlas_monochrome_bytes = gpui_memory.atlas_monochrome_bytes;
                        runtime.atlas_polychrome_bytes = gpui_memory.atlas_polychrome_bytes;
                        runtime.atlas_live_keys = gpui_memory.atlas_live_keys;
                        runtime.atlas_unused_bytes = gpui_memory.atlas_unused_bytes;
                        runtime.gpu_surface_texture_bytes = gpui_memory.gpu_surface_texture_bytes;
                        runtime.gpu_estimated_total_retained_bytes =
                            gpui_memory.gpu_estimated_total_retained_bytes;
                        runtime.gpui_global_image_resource_resident_bytes =
                            global_image_assets.resource_resident_bytes;
                        runtime.gpui_global_image_resource_count =
                            global_image_assets.resource_count;
                        runtime.gpui_global_image_inline_resident_bytes =
                            global_image_assets.inline_resident_bytes;
                        runtime.gpui_global_image_inline_count = global_image_assets.inline_count;
                        runtime.gpui_global_image_compressed_bytes =
                            global_image_assets.compressed_bytes;
                        runtime.gpui_global_image_compressed_count =
                            global_image_assets.compressed_count;
                        runtime.gpui_global_image_sized_resident_bytes =
                            global_image_assets.sized_resident_bytes;
                        runtime.gpui_global_image_sized_count = global_image_assets.sized_count;
                        runtime.gpui_global_image_assets_sampled_at = Some(now);
                    } else {
                        runtime.gpui_global_image_resource_resident_bytes =
                            this.runtime.gpui_global_image_resource_resident_bytes;
                        runtime.gpui_global_image_resource_count =
                            this.runtime.gpui_global_image_resource_count;
                        runtime.gpui_global_image_inline_resident_bytes =
                            this.runtime.gpui_global_image_inline_resident_bytes;
                        runtime.gpui_global_image_inline_count =
                            this.runtime.gpui_global_image_inline_count;
                        runtime.gpui_global_image_compressed_bytes =
                            this.runtime.gpui_global_image_compressed_bytes;
                        runtime.gpui_global_image_compressed_count =
                            this.runtime.gpui_global_image_compressed_count;
                        runtime.gpui_global_image_sized_resident_bytes =
                            this.runtime.gpui_global_image_sized_resident_bytes;
                        runtime.gpui_global_image_sized_count =
                            this.runtime.gpui_global_image_sized_count;
                        runtime.gpui_global_image_assets_sampled_at =
                            this.runtime.gpui_global_image_assets_sampled_at;
                    }
                    runtime.plugin_memory = cx
                        .global::<crate::plugins::runtime::PluginRegistry>()
                        .memory_report();

                    let runtime_changed = this.runtime != runtime;
                    if runtime_changed {
                        this.runtime = runtime;
                    }

                    let latest_log_changed = apply_log_tail_refresh(
                        &mut this.log_tail,
                        &mut this.log_tail_last_updated,
                        &mut this.log_tail_error,
                        latest_log,
                        "read latest.log failed",
                    );
                    let stall_log_changed = apply_log_tail_refresh(
                        &mut this.stall_log_tail,
                        &mut this.stall_log_last_updated,
                        &mut this.stall_log_error,
                        stall_log,
                        "read ui_foreground_stall.log failed",
                    );

                    if (this.tab == DebugTab::Console && (latest_log_changed || stall_log_changed))
                        || (this.tab == DebugTab::Performance && stall_log_changed)
                        || (runtime_changed && this.tab != DebugTab::Console)
                    {
                        cx.notify();
                    }
                });
            }
        });

        Self {
            visual,
            history_snapshot: None,
            _realtime_refresh_task: Some(realtime_refresh_task),
            _slow_refresh_task: Some(slow_refresh_task),
            _subscriptions: subscriptions,
            log_tail: SharedString::from(""),
            log_tail_last_updated: None,
            log_tail_error: None,
            stall_log_tail: SharedString::from(""),
            stall_log_last_updated: None,
            stall_log_error: None,
            runtime: DebugRuntimeSnapshot::default(),
            tab: DebugTab::Overview,
            console_filter: ConsoleFilter::All,
            console_source: ConsoleSource::LatestLog,
        }
    }
}

fn record_debug_window_metrics(window: &Window) {
    crate::ui::window::debug::state::record_debug_window_geometry(window);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RealtimeWindowMetric {
    window_id: u64,
    present_fps_milli: usize,
    dirty_to_present_average_micros: usize,
    dirty_to_present_max_micros: usize,
    dirty_to_present_count: usize,
    frame_duration_p50_micros: usize,
    frame_duration_p95_micros: usize,
    frame_duration_p99_micros: usize,
    frame_duration_sample_count: usize,
    present_interval_p50_micros: usize,
    present_interval_p95_micros: usize,
    present_interval_p99_micros: usize,
    present_interval_sample_count: usize,
    logical_width_milli: usize,
    logical_height_milli: usize,
    physical_width_px: usize,
    physical_height_px: usize,
    scale_factor_milli: usize,
    active: bool,
    minimized: bool,
    request_redraw_count: usize,
    draw_count: usize,
    present_count: usize,
    skip_count: usize,
    skipped_frame_count: usize,
    surface_reconfigure_count: usize,
    present_error_count: usize,
    layout_recompute_count: usize,
    upload_bytes: usize,
}

fn main_window_realtime_metric(
    runtime: &DebugRuntimeSnapshot,
    main_window_id: Option<u64>,
) -> Option<RealtimeWindowMetric> {
    let window_id = main_window_id?;
    let window = runtime
        .gpui_window_metrics
        .iter()
        .find(|window| window.window_id == window_id)?;

    Some(RealtimeWindowMetric {
        window_id: window.window_id,
        present_fps_milli: window.present_fps_milli,
        dirty_to_present_average_micros: window.dirty_to_present_average_micros,
        dirty_to_present_max_micros: window.dirty_to_present_max_micros,
        dirty_to_present_count: window.dirty_to_present_count,
        frame_duration_p50_micros: window.frame_duration_p50_micros,
        frame_duration_p95_micros: window.frame_duration_p95_micros,
        frame_duration_p99_micros: window.frame_duration_p99_micros,
        frame_duration_sample_count: window.frame_duration_sample_count,
        present_interval_p50_micros: window.present_interval_p50_micros,
        present_interval_p95_micros: window.present_interval_p95_micros,
        present_interval_p99_micros: window.present_interval_p99_micros,
        present_interval_sample_count: window.present_interval_sample_count,
        logical_width_milli: window.logical_width_milli,
        logical_height_milli: window.logical_height_milli,
        physical_width_px: window.physical_width_px,
        physical_height_px: window.physical_height_px,
        scale_factor_milli: window.scale_factor_milli,
        active: window.active,
        minimized: window.minimized,
        request_redraw_count: window.request_redraw_count,
        draw_count: window.draw_count,
        present_count: window.present_count,
        skip_count: window.skip_count,
        skipped_frame_count: window.skipped_frame_count,
        surface_reconfigure_count: window.surface_reconfigure_count,
        present_error_count: window.present_error_count,
        layout_recompute_count: window.layout_recompute_count,
        upload_bytes: window.upload_bytes,
    })
}

fn bind_window_roles(runtime: &mut DebugRuntimeSnapshot, debug: &DebugState) {
    runtime.main_window_id = debug.main_window_id;
    runtime.debug_window_id = debug.debug_window_id;
    runtime.main_fps = 0.0;
    runtime.main_frame_time_ms = 0.0;
    runtime.debug_fps = 0.0;
    runtime.gpui_present_fps = 0.0;

    let apply_window =
        |runtime: &mut DebugRuntimeSnapshot, window_id: Option<u64>, is_main: bool| {
            let Some(window_id) = window_id else {
                return;
            };
            let Some(window) = runtime
                .gpui_window_metrics
                .iter()
                .find(|window| window.window_id == window_id)
                .cloned()
            else {
                return;
            };

            let fps = window.present_fps_milli as f32 / 1000.0;
            let logical_width = window.logical_width_milli as f32 / 1000.0;
            let logical_height = window.logical_height_milli as f32 / 1000.0;
            let physical_width = window.physical_width_px as f32;
            let physical_height = window.physical_height_px as f32;
            let scale_factor = if window.scale_factor_milli > 0 {
                window.scale_factor_milli as f32 / 1000.0
            } else {
                1.0
            };

            if is_main {
                runtime.main_fps = fps;
                runtime.main_frame_time_ms = measured_frame_ms(
                    window.frame_duration_sample_count,
                    window.frame_duration_p50_micros,
                )
                .unwrap_or_default();
                runtime.gpui_present_fps = fps;
                if logical_width > 0.0 && logical_height > 0.0 {
                    runtime.main_window_width_px = logical_width;
                    runtime.main_window_height_px = logical_height;
                    runtime.main_window_physical_width_px = physical_width;
                    runtime.main_window_physical_height_px = physical_height;
                    runtime.main_window_scale_factor = scale_factor;
                }
            } else {
                runtime.debug_fps = fps;
                if logical_width > 0.0 && logical_height > 0.0 {
                    runtime.debug_window_width_px = logical_width;
                    runtime.debug_window_height_px = logical_height;
                    runtime.debug_window_physical_width_px = physical_width;
                    runtime.debug_window_physical_height_px = physical_height;
                    runtime.debug_window_scale_factor = scale_factor;
                }
            }
        };

    apply_window(runtime, debug.main_window_id, true);
    apply_window(runtime, debug.debug_window_id, false);
}

fn window_size_summary(
    logical_width: f32,
    logical_height: f32,
    physical_width: f32,
    physical_height: f32,
    scale_factor: f32,
) -> SharedString {
    SharedString::from(window_geometry(
        logical_width,
        logical_height,
        physical_width,
        physical_height,
        scale_factor,
    ))
}

fn window_runtime_state_summary(
    runtime: &DebugRuntimeSnapshot,
    window_id: Option<u64>,
    zh: bool,
) -> SharedString {
    let Some(window_id) = window_id else {
        return SharedString::from("—");
    };
    let Some(window) = runtime
        .gpui_window_metrics
        .iter()
        .find(|window| window.window_id == window_id)
    else {
        return SharedString::from("—");
    };

    let status = match (window.minimized, window.active, zh) {
        (true, _, true) => "已最小化",
        (true, _, false) => "Minimized",
        (_, true, true) => "前台",
        (_, true, false) => "Active",
        (_, false, true) => "后台",
        (_, false, false) => "Inactive",
    };
    format!("{status} · ID {}", window.window_id).into()
}

fn apply_log_tail_refresh(
    text: &mut SharedString,
    last_updated: &mut Option<std::time::SystemTime>,
    error: &mut Option<SharedString>,
    result: std::io::Result<String>,
    error_context: &'static str,
) -> bool {
    let mut changed = false;
    match result {
        Ok(tail) => {
            if text.as_ref() != tail {
                *text = SharedString::from(tail);
                *last_updated = Some(std::time::SystemTime::now());
                changed = true;
            }
            if error.is_some() {
                *error = None;
                changed = true;
            }
        }
        Err(read_error) => {
            let message = format!("{error_context}: {read_error}");
            if error
                .as_ref()
                .is_none_or(|current| current.as_ref() != message)
            {
                *error = Some(SharedString::from(message));
                changed = true;
            }
        }
    }
    changed
}

fn read_text_file_tail(path: &std::path::Path, max_bytes: u64) -> std::io::Result<String> {
    if !path.exists() {
        return Ok(String::new());
    }

    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start))?;

    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).to_string())
}

fn copy_text_to_clipboard(
    text: impl Into<String>,
    success_message: impl Into<SharedString>,
    cx: &mut App,
) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.into()));
    toast::success(cx, success_message.into());
}

fn open_path_in_background(
    path: impl Into<std::path::PathBuf>,
    success_message: impl Into<SharedString>,
    cx: &mut Context<DebugView>,
) {
    let path = path.into();
    let success_message = success_message.into();
    cx.spawn(async move |_this, cx| {
        match crate::utils::open_path::open(path.to_string_lossy().to_string()).await {
            Ok(()) => {
                let _ = toast::async_app::push(cx, toast::ToastKind::Success, success_message);
            }
            Err(error) => {
                let _ =
                    toast::async_app::push(cx, toast::ToastKind::Error, SharedString::from(error));
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn run_aggressive_memory_cleanup(cx: &mut Context<DebugView>) {
    cx.spawn(async move |_this, cx| {
        let cleanup =
            cx.background_spawn(async move { crate::utils::memory::force_aggressive_cleanup() });
        let stats = cleanup.await;
        let message = SharedString::from(format!(
            "强清理完成：Working Set {} / Private {}",
            bytes_to_human(stats.working_set_kb.saturating_mul(1024)),
            bytes_to_human(stats.private_kb.saturating_mul(1024))
        ));
        let _ = toast::async_app::push(cx, toast::ToastKind::Success, message);
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn window_metrics_summary(runtime: &DebugRuntimeSnapshot) -> String {
    if runtime.gpui_window_metrics.is_empty() {
        return "No active window metrics".to_string();
    }

    runtime
        .gpui_window_metrics
        .iter()
        .map(|window| {
            let role = if Some(window.window_id) == runtime.main_window_id {
                "main"
            } else if Some(window.window_id) == runtime.debug_window_id {
                "debug"
            } else {
                "other"
            };
            format!(
                "#{} ({}) fps={:.1} frame_p50/p95/p99={:.2}/{:.2}/{:.2}ms(n={}) present_p50/p95/p99={:.2}/{:.2}/{:.2}ms(n={}) d2p_avg={:.2}ms d2p_max={:.2}ms d2p_n={} active={} minimized={} size={:.0}x{:.0}@{:.2}x redraw={} draw={} present={} skip={} skipped={} reconfig={} errors={} layout={} upload={}",
                window.window_id,
                role,
                window.present_fps_milli as f32 / 1000.0,
                window.frame_duration_p50_micros as f32 / 1000.0,
                window.frame_duration_p95_micros as f32 / 1000.0,
                window.frame_duration_p99_micros as f32 / 1000.0,
                window.frame_duration_sample_count,
                window.present_interval_p50_micros as f32 / 1000.0,
                window.present_interval_p95_micros as f32 / 1000.0,
                window.present_interval_p99_micros as f32 / 1000.0,
                window.present_interval_sample_count,
                window.dirty_to_present_average_micros as f32 / 1000.0,
                window.dirty_to_present_max_micros as f32 / 1000.0,
                window.dirty_to_present_count,
                window.active,
                window.minimized,
                window.logical_width_milli as f32 / 1000.0,
                window.logical_height_milli as f32 / 1000.0,
                if window.scale_factor_milli > 0 {
                    window.scale_factor_milli as f32 / 1000.0
                } else {
                    1.0
                },
                window.request_redraw_count,
                window.draw_count,
                window.present_count,
                window.skip_count,
                window.skipped_frame_count,
                window.surface_reconfigure_count,
                window.present_error_count,
                window.layout_recompute_count,
                bytes_to_human(window.upload_bytes as u64),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn bool_label(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn plugin_memory_summary(report: &PluginMemoryReport) -> String {
    if report.plugins.is_empty() {
        return "No plugins loaded".to_string();
    }
    report
        .plugins
        .iter()
        .take(8)
        .map(plugin_memory_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn plugin_memory_line(plugin: &PluginMemorySnapshot) -> String {
    format!(
        "{} ({}) total={} wasm={} ({} pages) render={} entries/{} http={} entries/{} body + {} errors resources={} entries/{} + {} errors logs={} entries/{} enabled={} loaded={}",
        plugin.name,
        plugin.plugin_id,
        bytes_to_human(plugin.total_estimated_bytes as u64),
        bytes_to_human(plugin.wasm_linear_bytes as u64),
        plugin.wasm_page_count,
        plugin.render_cache_entries,
        bytes_to_human(plugin.render_cache_bytes as u64),
        plugin.http_cache_entries,
        bytes_to_human(plugin.http_cache_body_bytes as u64),
        bytes_to_human(plugin.http_cache_error_bytes as u64),
        plugin.resource_cache_entries,
        bytes_to_human(plugin.resource_cache_bytes as u64),
        bytes_to_human(plugin.resource_cache_error_bytes as u64),
        plugin.log_entries,
        bytes_to_human(plugin.log_bytes as u64),
        bool_label(plugin.enabled),
        bool_label(plugin.loaded)
    )
}

fn memory_attribution_summary(runtime: &DebugRuntimeSnapshot) -> String {
    let mut components = vec![
        (
            "GPUI allocator reserved",
            runtime.gpui_allocator_reserved_bytes,
        ),
        ("GPUI GPU retained", runtime.gpui_gpu_retained_bytes),
        (
            "GPUI image asset retained",
            runtime.image_asset_total_resident_bytes,
        ),
        (
            "GPUI global image assets",
            runtime
                .gpui_global_image_resource_resident_bytes
                .saturating_add(runtime.gpui_global_image_inline_resident_bytes)
                .saturating_add(runtime.gpui_global_image_compressed_bytes)
                .saturating_add(runtime.gpui_global_image_sized_resident_bytes),
        ),
        ("GPUI atlas retained", runtime.gpui_atlas_retained_bytes),
        (
            "GPUI unified estimate",
            runtime.gpu_estimated_total_retained_bytes,
        ),
        (
            "BMCBL map viewer estimate",
            runtime.bmcbl_memory.total_estimated_bytes(),
        ),
        (
            "Plugins estimate",
            runtime.plugin_memory.total_estimated_bytes,
        ),
    ];
    components.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));
    components
        .into_iter()
        .map(|(label, bytes)| format!("{label}: {}", bytes_to_human(bytes as u64)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn metrics_list(
    entries: impl IntoIterator<Item = (SharedString, SharedString)>,
    c: &ThemeColors,
) -> Div {
    v_stack().w_full().children(
        entries
            .into_iter()
            .enumerate()
            .map(|(i, (label, value))| super::layout::metric_row(i != 0, label, value, c)),
    )
}

fn metrics_panel(
    c: &ThemeColors,
    title: impl Into<SharedString>,
    entries: Vec<(SharedString, SharedString)>,
) -> Div {
    panel_card(c, title, metrics_list(entries, c))
}

fn optional_text(value: &SharedString, fallback: &'static str) -> SharedString {
    if value.is_empty() {
        SharedString::from(fallback)
    } else {
        value.clone()
    }
}

fn sparkline(
    history: &std::collections::VecDeque<f32>,
    accent: Hsla,
    c: &ThemeColors,
    empty: &'static str,
) -> Div {
    if history.is_empty() {
        return div()
            .w_full()
            .min_h(px(38.))
            .text_size(px(12.))
            .text_color(c.text_secondary)
            .child(empty);
    }
    let max = history
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .fold(1.0_f32, f32::max);
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .items_end()
        .h(px(56.))
        .gap(px(1.))
        .overflow_hidden()
        .children(history.iter().map(|value| {
            div()
                .flex_1()
                .min_w(px(0.))
                .max_w(px(5.))
                .h(px(48. * history_ratio(*value, max)))
                .rounded(px(2.))
                .bg(accent)
        }))
}

fn render_window_metrics_panel(c: &ThemeColors, runtime: &DebugRuntimeSnapshot) -> Div {
    panel_card(
        c,
        "Per-window Metrics",
        div().flex().flex_col().gap(px(8.)).child(
            div()
                .text_size(px(11.))
                .line_height(px(17.))
                .whitespace_normal()
                .text_color(c.text_secondary)
                .child(SharedString::from(window_metrics_summary(runtime))),
        ),
    )
}

#[derive(Clone, Copy)]
struct DebugCopy {
    devtools: &'static str,

    overview: &'static str,
    elements: &'static str,
    performance: &'static str,
    logs: &'static str,

    actions: &'static str,
    paths: &'static str,

    log_source: &'static str,
    latest_log: &'static str,
    stall_log: &'static str,
    console_filters: &'static str,
    filter_all: &'static str,
    filter_errors: &'static str,
    filter_warnings: &'static str,
    filter_info: &'static str,
    filter_debug: &'static str,
    filter_trace: &'static str,
    runtime: &'static str,
    inspector: &'static str,
    enabled: &'static str,
    picking: &'static str,
    source: &'static str,
    window: &'static str,
    debug_window: &'static str,
    fps: &'static str,
    app_version: &'static str,
    executable: &'static str,
    exe_size: &'static str,
    updates: &'static str,

    open_logs: &'static str,
    refresh_windows: &'static str,
    clear_history: &'static str,
    copy_path: &'static str,
    open_current_log: &'static str,
    copy_console: &'static str,

    selection: &'static str,
    selection_locked: &'static str,
    selection_empty: &'static str,
    frame_time: &'static str,
    render_time: &'static str,
    frame_ms: &'static str,
    render_ms: &'static str,
    render_avg_ms: &'static str,
    console: &'static str,
    console_updated: &'static str,
    console_not_updated: &'static str,
    console_empty: &'static str,
    stall_monitor: &'static str,
    no_stall_events: &'static str,

    copied: &'static str,
    opened: &'static str,
    refreshed: &'static str,
    history_cleared: &'static str,

    unknown: &'static str,
    none: &'static str,
}

impl DebugCopy {
    fn from_locale(locale: Locale) -> Self {
        match locale {
            Locale::ZhCn | Locale::ZhTw => Self {
                devtools: "开发工具",

                overview: "概览",
                elements: "元素",
                performance: "性能",
                logs: "控制台",

                actions: "操作",
                paths: "路径",

                log_source: "日志源",
                latest_log: "latest.log",
                stall_log: "ui_foreground_stall.log",
                console_filters: "级别过滤",
                filter_all: "全部",
                filter_errors: "错误",
                filter_warnings: "警告",
                filter_info: "信息",
                filter_debug: "调试",
                filter_trace: "追踪",
                runtime: "运行时",
                inspector: "检查器",
                enabled: "启用",
                picking: "拾取中",
                source: "来源",
                window: "主窗口",
                debug_window: "调试窗口",
                fps: "帧率",
                app_version: "应用版本",
                executable: "程序路径",
                exe_size: "程序大小",
                updates: "更新状态",

                open_logs: "打开日志目录",
                refresh_windows: "刷新窗口",
                clear_history: "清空历史",
                copy_path: "复制路径",
                open_current_log: "打开当前日志",
                copy_console: "复制日志内容",

                selection: "选中状态",
                selection_locked: "已锁定",
                selection_empty: "空",
                frame_time: "帧时间",
                render_time: "渲染时间",
                frame_ms: "实测帧耗时 P50 (ms)",
                render_ms: "渲染耗时",
                render_avg_ms: "平滑渲染耗时 (EMA, ms)",
                console: "日志控制台",
                console_updated: "内容更新于 {time}",
                console_not_updated: "尚未更新",
                console_empty: "当前没有可显示的日志输出。",
                stall_monitor: "卡顿监控",
                no_stall_events: "当前没有记录到 UI 前台卡顿事件。",

                copied: "已复制",
                opened: "已打开",
                refreshed: "已刷新窗口",
                history_cleared: "已清空历史记录",

                unknown: "未知",
                none: "无",
            },
            _ => Self {
                devtools: "DevTools",

                overview: "Overview",
                elements: "Elements",
                performance: "Performance",
                logs: "Console",

                actions: "Actions",
                paths: "Paths",

                log_source: "Log Source",
                latest_log: "latest.log",
                stall_log: "ui_foreground_stall.log",
                console_filters: "Level Filters",
                filter_all: "All",
                filter_errors: "Errors",
                filter_warnings: "Warnings",
                filter_info: "Info",
                filter_debug: "Debug",
                filter_trace: "Trace",
                runtime: "Runtime",
                inspector: "Inspector",
                enabled: "Enabled",
                picking: "Picking",
                source: "Source",
                window: "Main Window",
                debug_window: "Debug Window",
                fps: "FPS",
                app_version: "App Version",
                executable: "Executable",
                exe_size: "Executable Size",
                updates: "Updates",

                open_logs: "Open Logs",
                refresh_windows: "Refresh Windows",
                clear_history: "Clear History",
                copy_path: "Copy Path",
                open_current_log: "Open Current Log",
                copy_console: "Copy Console",

                selection: "Selection",
                selection_locked: "Locked",
                selection_empty: "Empty",
                frame_time: "Frame Time",
                render_time: "Render Time",
                frame_ms: "Measured frame P50 (ms)",
                render_ms: "Render ms",
                render_avg_ms: "Smoothed render (EMA, ms)",
                console: "Console",
                console_updated: "Content updated at {time}",
                console_not_updated: "Not updated",
                console_empty: "No log output available.",
                stall_monitor: "Stall Monitor",
                no_stall_events: "No UI foreground stall has been recorded.",

                copied: "Copied",
                opened: "Opened",
                refreshed: "Windows refreshed",
                history_cleared: "History cleared",

                unknown: "Unknown",
                none: "None",
            },
        }
    }
}

fn log_tone_color(tone: LogLevelTone, colors: &ThemeColors) -> Hsla {
    match tone {
        LogLevelTone::Error => colors.danger,
        LogLevelTone::Warn => colors.stat_orange_text,
        LogLevelTone::Info => colors.stat_blue_text,
        LogLevelTone::Debug => colors.stat_green_text,
        LogLevelTone::Trace => colors.text_muted,
        LogLevelTone::Plain => colors.text_secondary,
    }
}

fn log_badge_label(tone: LogLevelTone) -> &'static str {
    match tone {
        LogLevelTone::Error => "ERROR",
        LogLevelTone::Warn => "WARN",
        LogLevelTone::Info => "INFO",
        LogLevelTone::Debug => "DEBUG",
        LogLevelTone::Trace => "TRACE",
        LogLevelTone::Plain => "LOG",
    }
}

fn log_matches_filter(tone: LogLevelTone, filter: ConsoleFilter) -> bool {
    match filter {
        ConsoleFilter::All => true,
        ConsoleFilter::Error => matches!(tone, LogLevelTone::Error),
        ConsoleFilter::Warn => matches!(tone, LogLevelTone::Warn),
        ConsoleFilter::Info => matches!(tone, LogLevelTone::Info),
        ConsoleFilter::Debug => matches!(tone, LogLevelTone::Debug),
        ConsoleFilter::Trace => matches!(tone, LogLevelTone::Trace),
    }
}

fn render_log_console(
    log_tail: &SharedString,
    text: Hsla,
    border: Hsla,
    muted: Hsla,
    colors: &ThemeColors,
    copy: DebugCopy,
    filter: ConsoleFilter,
    height: Pixels,
) -> AnyElement {
    let mut lines: Vec<&str> = log_tail
        .lines()
        .filter(|line| log_matches_filter(detect_log_tone(line), filter))
        .rev()
        .take(DEBUG_CONSOLE_RENDER_LINE_LIMIT)
        .collect();
    lines.reverse();
    div()
        .h(height)
        .min_h(px(220.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(colors.surface)
        .border_1()
        .border_color(border)
        .p(px(10.))
        .overflow_hidden()
        .overflow_y_scrollbar()
        .min_w(px(0.))
        .child(div().flex().flex_col().children(if lines.is_empty() {
            vec![
                div()
                    .text_size(px(11.))
                    .text_color(muted)
                    .child(copy.console_empty)
                    .into_any_element(),
            ]
        } else {
            lines
                .into_iter()
                .enumerate()
                .map(|(i, line)| {
                    let tone = detect_log_tone(line);
                    let badge = log_tone_color(tone, colors);
                    div()
                        .w_full()
                        .when(i != 0, |row| row.border_t_1().border_color(colors.border))
                        .px(px(8.))
                        .py(px(6.))
                        .flex()
                        .gap(px(8.))
                        .items_start()
                        .overflow_hidden()
                        .child(
                            div()
                                .min_w(px(52.))
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(crate::ui::theme::tokens::radius::FULL))
                                .bg(Hsla { a: 0.18, ..badge })
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(badge)
                                .child(log_badge_label(tone)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(11.))
                                .line_height(px(16.))
                                .text_color(text)
                                .whitespace_nowrap()
                                .overflow_x_scrollbar()
                                .child(line.to_string()),
                        )
                        .into_any_element()
                })
                .collect()
        }))
        .into_any_element()
}

impl Render for DebugView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        let theme_k = cx.global::<ThemeState>().factor(now);
        let locale = cx.global::<I18n>().locale();
        let copy = DebugCopy::from_locale(locale);
        let debug = cx.global::<DebugState>().clone();
        let update = cx.global::<UpdateState>();
        let debug_window_width = window.bounds().size.width / px(1.);
        let debug_window_height = window.bounds().size.height / px(1.);
        let runtime = &self.runtime;
        let narrow_layout = debug_window_width < 900.0;
        let compact_layout = debug_window_width < 900.0;
        let short_layout = debug_window_height < 760.0;
        let console_height = if short_layout {
            px(280.)
        } else if narrow_layout {
            px(360.)
        } else {
            px(460.)
        };

        let theme_state = cx.global::<ThemeState>();
        let colors = crate::ui::theme::ThemeColors::new(theme_k, theme_state.accent);

        let border = colors.border;
        let text = colors.text_primary;
        let muted = colors.text_muted;
        let accent = colors.accent;

        let zh = matches!(locale, Locale::ZhCn | Locale::ZhTw);
        let flag = |value| match (zh, value) {
            (true, true) => "是",
            (true, false) => "否",
            (false, true) => "Yes",
            (false, false) => "No",
        };
        let update_modal = match (
            update.downloading,
            update.modal_visible,
            update.show_modal,
            zh,
        ) {
            (true, _, _, true) => "正在下载",
            (true, _, _, false) => "Downloading",
            (_, true, _, true) => "更新窗口已显示",
            (_, true, _, false) => "Update window visible",
            (_, _, true, true) => "等待显示更新窗口",
            (_, _, true, false) => "Update window requested",
            (_, _, _, true) => "空闲",
            (_, _, _, false) => "Idle",
        };
        let present_rate = |id: Option<u64>| -> SharedString {
            runtime
                .gpui_window_metrics
                .iter()
                .find(|w| Some(w.window_id) == id && w.present_count >= 2)
                .map_or_else(
                    || "—".into(),
                    |w| format!("{:.1}", w.present_fps_milli as f32 / 1000.).into(),
                )
        };
        let displayed_debug_window_width = if runtime.debug_window_width_px > 0.0 {
            runtime.debug_window_width_px
        } else {
            debug_window_width
        };
        let displayed_debug_window_height = if runtime.debug_window_height_px > 0.0 {
            runtime.debug_window_height_px
        } else {
            debug_window_height
        };

        let action_button =
            |id: &'static str, label: &'static str| button::secondary_button(&colors, id, label);

        let path_block = |label: &'static str, value: SharedString| {
            crate::ui::components::page_shell::inner_well(&colors)
                .p(px(10.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().text_size(px(11.)).text_color(muted).child(label))
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .whitespace_nowrap()
                        .overflow_x_scrollbar()
                        .child(value),
                )
        };

        let items = [
            ("overview", copy.overview, DebugTab::Overview),
            ("elements", copy.elements, DebugTab::Elements),
            ("performance", copy.performance, DebugTab::Performance),
            ("console", copy.logs, DebugTab::Console),
        ]
        .into_iter()
        .map(|(id, label, tab)| {
            let handle = cx.weak_entity();
            TabItem::new(id, label, self.tab == tab, move |_, cx| {
                let _ = handle.update(cx, |this, cx| {
                    if this.tab != tab {
                        this.tab = tab;
                        cx.notify();
                    }
                });
            })
        })
        .collect();
        let navigation = Tabs::new("debug-sections", &segmented_colors(&colors), items)
            .reference_segment()
            .embedded()
            .height(px(36.));

        let logs_dir = file_ops::logs_dir();
        let latest_log_path = logs_dir.join("latest.log");
        let stall_log_path = logs_dir.join("ui_foreground_stall.log");
        let overview = (self.tab == DebugTab::Overview).then(|| {
            use crate::ui::components::page_shell::preference_group_stack;
            let runtime_group = panel_card(
                &colors,
                copy.runtime,
                div()
                    .flex()
                    .flex_col()
                    .child(line(
                        copy.enabled,
                        SharedString::from(flag(debug.enabled)),
                        &colors,
                    ))
                    .child(super::layout::metric_row(
                        true,
                        copy.window,
                        window_size_summary(
                            runtime.main_window_width_px,
                            runtime.main_window_height_px,
                            runtime.main_window_physical_width_px,
                            runtime.main_window_physical_height_px,
                            runtime.main_window_scale_factor,
                        ),
                        &colors,
                    ))
                    .child(super::layout::metric_row(
                        true,
                        copy.debug_window,
                        window_size_summary(
                            displayed_debug_window_width,
                            displayed_debug_window_height,
                            if runtime.debug_window_physical_width_px > 0.0 {
                                runtime.debug_window_physical_width_px
                            } else {
                                displayed_debug_window_width * window.scale_factor()
                            },
                            if runtime.debug_window_physical_height_px > 0.0 {
                                runtime.debug_window_physical_height_px
                            } else {
                                displayed_debug_window_height * window.scale_factor()
                            },
                            if runtime.debug_window_scale_factor > 0.0 {
                                runtime.debug_window_scale_factor
                            } else {
                                window.scale_factor()
                            },
                        ),
                        &colors,
                    ))
                    .child(super::layout::metric_row(
                        true,
                        copy.fps,
                        present_rate(runtime.main_window_id),
                        &colors,
                    ))
                    .child(super::layout::metric_row(
                        true,
                        copy.app_version,
                        SharedString::from(crate::utils::app_info::version()),
                        &colors,
                    ))
                    .child(super::layout::metric_row(
                        true,
                        copy.exe_size,
                        SharedString::from(bytes_to_human(debug.exe_size_bytes)),
                        &colors,
                    ))
                    .child(super::layout::metric_row(
                        true,
                        copy.updates,
                        SharedString::from(update_modal),
                        &colors,
                    )),
            );
            let inspector_group = panel_card(
                &colors,
                copy.inspector,
                div()
                    .flex()
                    .flex_col()
                    .child(line(
                        copy.enabled,
                        SharedString::from(flag(debug.inspector.enabled)),
                        &colors,
                    ))
                    .child(super::layout::metric_row(
                        true,
                        copy.picking,
                        SharedString::from(flag(debug.inspector.picking)),
                        &colors,
                    ))
                    .child(super::layout::metric_row(
                        true,
                        copy.selection,
                        if debug.inspector.selected_label.is_empty() {
                            SharedString::from(copy.selection_empty)
                        } else {
                            SharedString::from(copy.selection_locked)
                        },
                        &colors,
                    ))
                    .child(super::layout::metric_row(
                        true,
                        copy.source,
                        if debug.inspector.source_location.is_empty() {
                            SharedString::from(copy.none)
                        } else {
                            debug.inspector.source_location.clone()
                        },
                        &colors,
                    )),
            );
            let paths_group = panel_card(
                &colors,
                copy.paths,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(path_block(copy.executable, debug.exe_path.clone()))
                    .child(path_block(
                        copy.latest_log,
                        SharedString::from(latest_log_path.to_string_lossy().to_string()),
                    ))
                    .child(path_block(
                        copy.stall_log,
                        SharedString::from(stall_log_path.to_string_lossy().to_string()),
                    )),
            );
            let actions_group = panel_card(
                &colors,
                copy.actions,
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        action_button("debug-copy-exe-path", copy.copy_path).on_click(cx.listener(
                            move |_, _, _, cx| {
                                let exe_path = cx
                                    .read_global(|debug: &DebugState, _cx| debug.exe_path.clone());
                                copy_text_to_clipboard(
                                    exe_path.to_string(),
                                    SharedString::from(format!(
                                        "{}: {}",
                                        copy.copied, copy.executable
                                    )),
                                    cx,
                                );
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        action_button("debug-open-log-dir", copy.open_logs).on_click(cx.listener(
                            move |_, _, _, cx| {
                                open_path_in_background(
                                    file_ops::logs_dir(),
                                    SharedString::from(format!(
                                        "{}: {}",
                                        copy.opened, copy.open_logs
                                    )),
                                    cx,
                                );
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        action_button("debug-refresh-windows", copy.refresh_windows).on_click(
                            cx.listener(move |_, _, _, cx| {
                                tracing::debug!("debug_window_click: action=refresh_windows");
                                cx.refresh_windows();
                                cx.notify();
                                toast::success(cx, SharedString::from(copy.refreshed));
                            }),
                        ),
                    )
                    .child(
                        action_button("debug-clear-history", copy.clear_history).on_click(
                            cx.listener(move |_, _, _, cx| {
                                tracing::debug!("debug_window_click: action=clear_history");
                                let _ = cx.update_global(|debug: &mut DebugState, _cx| {
                                    debug.clear_inspector_history();
                                });
                                cx.refresh_windows();
                                cx.notify();
                                toast::success(cx, SharedString::from(copy.history_cleared));
                            }),
                        ),
                    ),
            );
            if compact_layout {
                preference_group_stack()
                    .child(runtime_group)
                    .child(inspector_group)
                    .child(paths_group)
                    .child(actions_group)
            } else {
                h_stack()
                    .w_full()
                    .min_w(px(0.))
                    .gap(px(20.))
                    .items_start()
                    .child(
                        preference_group_stack()
                            .flex_1()
                            .child(runtime_group)
                            .child(actions_group),
                    )
                    .child(
                        preference_group_stack()
                            .flex_1()
                            .child(inspector_group)
                            .child(paths_group),
                    )
            }
        });

        let elements = (self.tab == DebugTab::Elements).then(|| {
            super::elements::workspace(
                &colors,
                zh,
                px(debug_window_width),
                &debug,
                self.history_snapshot.as_ref(),
                &self.visual,
                cx,
            )
        });

        let performance = (self.tab == DebugTab::Performance).then(|| {
        let stall_preview = {
            let lines = self
                .stall_log_tail
                .lines()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(str::to_string)
                .collect::<Vec<_>>();
            if lines.is_empty() {
                SharedString::from(copy.no_stall_events)
            } else {
                SharedString::from(lines.join("\n"))
            }
        };

        let process_id = runtime
            .process_id
            .map(|pid| pid.to_string())
            .unwrap_or_else(|| copy.unknown.to_string());
        let process_tasks = runtime
            .process_task_count
            .map(|count| count.to_string())
            .unwrap_or_else(|| copy.unknown.to_string());
        let gpu_device = optional_text(&runtime.gpu_device_name, copy.unknown);
        let gpu_driver_name = optional_text(&runtime.gpu_driver_name, copy.none);
        let gpu_driver_info = optional_text(&runtime.gpu_driver_info, copy.none);
        let map_memory = &runtime.bmcbl_memory.map_viewer;
        let memory_attribution = SharedString::from(memory_attribution_summary(&runtime));
        let plugin_memory_details =
            SharedString::from(plugin_memory_summary(&runtime.plugin_memory));

            div()
            .flex()
            .flex_col()
            .min_h(px(0.))
            .min_w(px(0.))
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .min_w(px(0.))
                    .when(compact_layout, |this| this.flex_col())
                    .gap(px(10.))
                    .children([
                        panel_card(&colors, copy.frame_time, div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(metrics_list(vec![
                                        (
                                            SharedString::from(copy.window),
                                            window_size_summary(
                                                runtime.main_window_width_px,
                                                runtime.main_window_height_px,
                                                runtime.main_window_physical_width_px,
                                                runtime.main_window_physical_height_px,
                                                runtime.main_window_scale_factor,
                                            ),
                                        ),
                                        (
                                            SharedString::from(copy.fps),
                                            present_rate(runtime.main_window_id),
                                        ),
                                        (
                                            SharedString::from(if zh { "主窗口状态" } else { "Main window state" }),
                                            window_runtime_state_summary(runtime, runtime.main_window_id, zh),
                                        ),
                                        (
                                            SharedString::from(copy.frame_ms),
                                            runtime.gpui_window_metrics.iter().find(|w| Some(w.window_id) == runtime.main_window_id).and_then(|w| measured_frame_ms(w.frame_duration_sample_count, w.frame_duration_p50_micros)).map_or_else(|| "—".into(), |ms| SharedString::from(format!("{ms:.2}"))),
                                        ),
                                    ], &colors))
                                .child(sparkline(&runtime.frame_time_history_ms, accent, &colors, if zh { "尚未采集帧样本" } else { "No frame samples yet" })))
                        .flex_1()
                        .into_any_element(),
                        panel_card(&colors, copy.render_time, div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(metrics_list(vec![
                                        (
                                            SharedString::from(copy.render_ms),
                                            if runtime.render_time_history_ms.is_empty() { SharedString::from("—") } else { SharedString::from(format!("{:.2}", runtime.main_render_time_ms)) },
                                        ),
                                        (
                                            SharedString::from(copy.render_avg_ms),
                                            if runtime.render_time_history_ms.is_empty() { SharedString::from("—") } else { SharedString::from(format!("{:.2}", runtime.main_render_time_avg_ms)) },
                                        ),
                                        (
                                            SharedString::from(if zh { "GPUI 绘制 (ms)" } else { "GPUI draw (ms)" }),
                                            if runtime.gpui_draw_count == 0 { SharedString::from("—") } else { SharedString::from(format!("{:.2}", runtime.gpui_draw_time_ms)) },
                                        ),
                                        (
                                            SharedString::from(if zh { "主窗口呈现帧率" } else { "Main present FPS" }),
                                            present_rate(runtime.main_window_id),
                                        ),
                                        (
                                            SharedString::from(if zh { "调试窗呈现帧率" } else { "Debug present FPS" }),
                                            present_rate(runtime.debug_window_id),
                                        ),
                                    ], &colors))
                                .child(sparkline(
                                    &runtime.render_time_history_ms,
                                    colors.accent, &colors, if zh { "尚未采集渲染样本" } else { "No render samples yet" },
                                )))
                        .flex_1()
                        .into_any_element(),
                    ]),
            )
            .child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .grid()
                    .gap(px(10.))
                    .children([
                        metrics_panel(&colors, "系统 / 进程", vec![
                                (SharedString::from("进程 ID"), SharedString::from(process_id)),
                                (SharedString::from("任务数"), SharedString::from(process_tasks)),
                                (
                                    SharedString::from("CPU 占用"),
                                    SharedString::from(format!(
                                        "总计 {:.1}% / 归一化 {:.1}%",
                                        runtime.process_cpu_percent,
                                        runtime.process_cpu_normalized_percent
                                    )),
                                ),
                                (
                                    SharedString::from("当前驻留"),
                                    SharedString::from(format!(
                                        "RSS {} / 工作集 {}",
                                        bytes_to_human(runtime.process_memory_bytes),
                                        bytes_to_human(runtime.process_working_set_kb * 1024)
                                    )),
                                ),
                                (
                                    SharedString::from("提交内存"),
                                    SharedString::from(format!(
                                        "Private {} / Virtual {}（Virtual 只观察，不作为泄漏判据）",
                                        bytes_to_human(runtime.process_private_kb * 1024),
                                        bytes_to_human(runtime.process_virtual_memory_bytes)
                                    )),
                                ),
                                (
                                    SharedString::from("内存峰值"),
                                    SharedString::from(format!(
                                        "峰值工作集 {}",
                                        bytes_to_human(runtime.process_peak_working_set_kb * 1024)
                                    )),
                                ),
                                (
                                    SharedString::from("系统内存"),
                                    SharedString::from(format!(
                                        "已用 {} / 总计 {} / 可用 {} ({:.1}%)",
                                        bytes_to_human(runtime.system_memory_used_bytes),
                                        bytes_to_human(runtime.system_memory_total_bytes),
                                        bytes_to_human(runtime.system_memory_available_bytes),
                                        runtime.system_memory_used_percent
                                    )),
                                ),
                            ])
                        .into_any_element(),
                        panel_card(&colors, "内存验证动作", div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .line_height(px(15.))
                                        .text_color(muted)
                                        .whitespace_normal()
                                        .child(
                                            "482MB Virtual 常见来自 mimalloc 保留区、tokio/thread stack reservation、GPU driver 虚拟地址和 GPUI 基础 atlas/surface；只有 Private 或 GPU retained 持续增长才按泄漏处理。",
                                        ),
                                )
                                .child(
                                    action_button("debug-aggressive-memory-cleanup", "强清理内存")
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            run_aggressive_memory_cleanup(cx);
                                        })),
                                ))
                        .into_any_element(),
                        metrics_panel(&colors, "GPU / 渲染器", vec![
                                (
                                    SharedString::from("渲染后端"),
                                    runtime.gpui_renderer_backend.clone(),
                                ),
                                (SharedString::from("GPU 设备"), gpu_device),
                                (SharedString::from("驱动"), gpu_driver_name),
                                (SharedString::from("驱动信息"), gpu_driver_info),
                                (
                                    SharedString::from("软件模拟"),
                                    SharedString::from(if runtime.gpu_device_name.is_empty() {
                                        copy.unknown
                                    } else if runtime.gpu_software_emulated {
                                        "是"
                                    } else {
                                        "否"
                                    }),
                                ),
                                (
                                    SharedString::from("Surface"),
                                    SharedString::from(format!(
                                        "{} / {} / {}",
                                        optional_text(
                                            &runtime.gpui_gpu_surface_format,
                                            copy.unknown
                                        ),
                                        optional_text(
                                            &runtime.gpui_gpu_surface_alpha_mode,
                                            copy.unknown
                                        ),
                                        optional_text(
                                            &runtime.gpui_gpu_surface_present_mode,
                                            copy.unknown
                                        )
                                    )),
                                ),
                            ])
                        .into_any_element(),
                        metrics_panel(&colors, "帧阶段", vec![
                                (
                                    SharedString::from("当前帧"),
                                    SharedString::from(format!(
                                        "build {:.2} / layout {:.2} / prepaint {:.2} / paint {:.2} / scene {:.2} / backend {:.2} ms",
                                        runtime.gpui_frame_build_time_ms,
                                        runtime.gpui_frame_layout_time_ms,
                                        runtime.gpui_frame_prepaint_time_ms,
                                        runtime.gpui_frame_paint_time_ms,
                                        runtime.gpui_frame_scene_finish_time_ms,
                                        runtime.gpui_frame_backend_draw_time_ms
                                    )),
                                ),
                                (
                                    SharedString::from("首帧"),
                                    SharedString::from(format!(
                                        "build {:.2} / layout {:.2} / prepaint {:.2} / paint {:.2} / scene {:.2} / backend {:.2} ms",
                                        runtime.gpui_first_frame_build_time_ms,
                                        runtime.gpui_first_frame_layout_time_ms,
                                        runtime.gpui_first_frame_prepaint_time_ms,
                                        runtime.gpui_first_frame_paint_time_ms,
                                        runtime.gpui_first_frame_scene_finish_time_ms,
                                        runtime.gpui_first_frame_backend_draw_time_ms
                                    )),
                                ),
                                (
                                    SharedString::from("帧计数"),
                                    SharedString::from(format!(
                                        "request {} / draw {} / present {} / skip {} / direct {} / retained {} / blur {}",
                                        runtime.gpui_frame_request_count,
                                        runtime.gpui_draw_count,
                                        runtime.gpui_present_count,
                                        runtime.gpui_skip_count,
                                        runtime.gpui_direct_present_count,
                                        runtime.gpui_retained_present_count,
                                        runtime.gpui_backdrop_blur_frame_count
                                    )),
                                ),
                                (
                                    SharedString::from("Surface resize"),
                                    SharedString::from(format!(
                                        "wait {:.2} / swapchain {:.2} / resources {:.2} / total {:.2} ms · max {:.2} ms · {} 次",
                                        runtime.gpui_surface_resize_wait_time_ms,
                                        runtime.gpui_surface_resize_swapchain_time_ms,
                                        runtime.gpui_surface_resize_resources_time_ms,
                                        runtime.gpui_surface_resize_total_time_ms,
                                        runtime.gpui_surface_resize_max_time_ms,
                                        runtime.gpui_surface_resize_count
                                    )),
                                ),
                            ])
                        .into_any_element(),
                        metrics_panel(&colors, "布局 / 文本缓存", vec![
                                (
                                    SharedString::from("布局节点"),
                                    SharedString::from(format!(
                                        "{} 节点 / {} 测量 / {} roots",
                                        runtime.gpui_layout_nodes,
                                        runtime.gpui_measured_layout_nodes,
                                        runtime.gpui_layout_roots
                                    )),
                                ),
                                (
                                    SharedString::from("边界缓存"),
                                    SharedString::from(format!(
                                        "{} hits / {} misses",
                                        runtime.gpui_layout_bounds_cache_hits,
                                        runtime.gpui_layout_bounds_cache_misses
                                    )),
                                ),
                                (
                                    SharedString::from("保留布局"),
                                    SharedString::from(format!(
                                        "{} hits / {} misses / {} reused",
                                        runtime.gpui_layout_cache_hits,
                                        runtime.gpui_layout_cache_misses,
                                        runtime.gpui_layout_cache_reused_roots
                                    )),
                                ),
                                (
                                    SharedString::from("文本布局"),
                                    SharedString::from(format!(
                                        "{} hits / {} reuses / {} misses",
                                        runtime.gpui_text_layout_hits,
                                        runtime.gpui_text_layout_reuses,
                                        runtime.gpui_text_layout_misses
                                    )),
                                ),
                            ])
                        .into_any_element(),
                        metrics_panel(&colors, "场景 / 保留渲染", vec![
                                (
                                    SharedString::from("场景"),
                                    SharedString::from(format!(
                                        "{} primitives / {} batches / {} segments",
                                        runtime.gpui_scene_primitives,
                                        runtime.gpui_scene_batches,
                                        runtime.gpui_scene_segments
                                    )),
                                ),
                                (
                                    SharedString::from("保留 segment"),
                                    SharedString::from(format!(
                                        "{} rebuild / {} reuse / {} replayed",
                                        runtime.gpui_scene_segment_rebuild_count,
                                        runtime.gpui_scene_segment_reuse_count,
                                        runtime.gpui_scene_replayed_primitives
                                    )),
                                ),
                                (
                                    SharedString::from("脏区域"),
                                    SharedString::from(format!(
                                        "{} rect / area {} / transform {}",
                                        runtime.gpui_dirty_rect_count,
                                        runtime.gpui_dirty_rect_area,
                                        runtime.gpui_dirty_transform_count
                                    )),
                                ),
                                (
                                    SharedString::from("容量"),
                                    SharedString::from(format!(
                                        "scene {} / frame {}",
                                        bytes_to_human(runtime.gpui_scene_retained_capacity as u64),
                                        bytes_to_human(runtime.gpui_frame_retained_capacity as u64)
                                    )),
                                ),
                                (
                                    SharedString::from("跳过统计"),
                                    SharedString::from(format!(
                                        "retained {} / pointer {} / inactive {}",
                                        runtime.gpui_retained_frame_skips,
                                        runtime.gpui_skipped_pointer_frame_count,
                                        runtime.gpui_inactive_present_skip_count
                                    )),
                                ),
                            ])
                        .into_any_element(),
                        metrics_panel(&colors, "内存归因排行", vec![(
                                SharedString::from("按估算总量"),
                                memory_attribution.clone(),
                            )])
                        .into_any_element(),
                        metrics_panel(&colors, "BMCBL 内存归因", vec![
                                (
                                    SharedString::from("Map Viewer 总计"),
                                    SharedString::from(bytes_to_human(
                                        runtime.bmcbl_memory.total_estimated_bytes() as u64,
                                    )),
                                ),
                                (
                                    SharedString::from("地图 tile"),
                                    SharedString::from(format!(
                                        "{} tiles / {}",
                                        map_memory.tile_count,
                                        bytes_to_human(map_memory.tile_bytes as u64)
                                    )),
                                ),
                                (
                                    SharedString::from("Canvas snapshot"),
                                    SharedString::from(format!(
                                        "{} tile refs / {}",
                                        map_memory.canvas_snapshot_tile_count,
                                        bytes_to_human(map_memory.canvas_snapshot_bytes as u64)
                                    )),
                                ),
                                (
                                    SharedString::from("Paste preview"),
                                    SharedString::from(format!(
                                        "{} images / {}",
                                        map_memory.paste_preview_count,
                                        bytes_to_human(map_memory.paste_preview_bytes as u64)
                                    )),
                                ),
                                (
                                    SharedString::from("Copied/import preview"),
                                    SharedString::from(format!(
                                        "{} images / {}",
                                        map_memory.copied_import_preview_count,
                                        bytes_to_human(
                                            map_memory.copied_import_preview_bytes as u64
                                        )
                                    )),
                                ),
                                (
                                    SharedString::from("3D mesh CPU"),
                                    SharedString::from(format!(
                                        "{} chunks / {} vertices / {}",
                                        map_memory.preview_3d_chunk_mesh_count,
                                        map_memory.preview_3d_vertex_count,
                                        bytes_to_human(map_memory.preview_3d_mesh_bytes as u64)
                                    )),
                                ),
                                (
                                    SharedString::from("3D surface GPU"),
                                    SharedString::from(format!(
                                        "{} / render_in_flight={}",
                                        bytes_to_human(map_memory.preview_3d_surface_bytes as u64),
                                        bool_label(map_memory.preview_3d_render_in_flight)
                                    )),
                                ),
                            ])
                        .into_any_element(),
                        metrics_panel(&colors, "插件内存归因", vec![
                                (
                                    SharedString::from("插件总计"),
                                    SharedString::from(bytes_to_human(
                                        runtime.plugin_memory.total_estimated_bytes as u64,
                                    )),
                                ),
                                (
                                    SharedString::from("Module cache"),
                                    SharedString::from(format!(
                                        "{} modules / {} shared",
                                        runtime.plugin_memory.module_cache_entries,
                                        bytes_to_human(
                                            runtime.plugin_memory.module_cache_estimated_bytes
                                                as u64
                                        )
                                    )),
                                ),
                                (
                                    SharedString::from("Top plugins"),
                                    plugin_memory_details.clone(),
                                ),
                            ])
                        .into_any_element(),
                        metrics_panel(&colors, "Nova GPU 上传 / 资源", vec![
                                (
                                    SharedString::from("上传"),
                                    SharedString::from(format!(
                                        "{} total / {} pod / {} prepared",
                                        bytes_to_human(runtime.gpui_upload_bytes as u64),
                                        bytes_to_human(runtime.gpui_pod_upload_bytes as u64),
                                        runtime.gpui_prepared_command_count
                                    )),
                                ),
                                (
                                    SharedString::from("Scene encode"),
                                    SharedString::from(format!(
                                        "{} primitives / {} batches / quad {} / shadow {} / path {}",
                                        runtime.gpui_encoded_scene_primitives,
                                        runtime.gpui_encoded_scene_batches,
                                        bytes_to_human(runtime.gpui_quad_upload_bytes as u64),
                                        bytes_to_human(runtime.gpui_shadow_upload_bytes as u64),
                                        bytes_to_human(runtime.gpui_path_upload_bytes as u64)
                                    )),
                                ),
                                (
                                    SharedString::from("Scene upload"),
                                    SharedString::from(format!(
                                        "mono {} / poly {} / underline {} / blur {} / animation {}",
                                        bytes_to_human(
                                            runtime.gpui_mono_sprite_upload_bytes as u64
                                        ),
                                        bytes_to_human(
                                            runtime.gpui_poly_sprite_upload_bytes as u64
                                        ),
                                        bytes_to_human(runtime.gpui_underline_upload_bytes as u64),
                                        bytes_to_human(
                                            runtime.gpui_backdrop_blur_upload_bytes as u64
                                        ),
                                        bytes_to_human(runtime.gpui_animation_upload_bytes as u64)
                                    )),
                                ),
                                (
                                    SharedString::from("Atlas"),
                                    SharedString::from(format!(
                                        "{} textures / upload {} / {} tiles / {:.2} ms / retained {}",
                                        runtime.gpui_atlas_textures,
                                        bytes_to_human(runtime.gpui_atlas_upload_bytes as u64),
                                        runtime.gpui_atlas_upload_tiles,
                                        runtime.gpui_atlas_upload_time_ms,
                                        bytes_to_human(runtime.gpui_atlas_retained_bytes as u64)
                                    )),
                                ),
                                (
                                    SharedString::from("图像缓存"),
                                    SharedString::from(format!(
                                        "unified {} entries {} decoded / cpu {} / gpu {} / bounded {} items {} / target metrics {} items {} largest {} / evict {} / drop {} / remove {}",
                                        runtime.image_asset_cache_entries,
                                        bytes_to_human(
                                            runtime
                                                .image_asset_total_resident_bytes
                                                as u64
                                        ),
                                        bytes_to_human(runtime.render_image_cpu_bytes as u64),
                                        bytes_to_human(
                                            runtime.render_image_gpu_texture_bytes as u64
                                        ),
                                        runtime.gpui_image_cache_items,
                                        bytes_to_human(runtime.gpui_image_cache_bytes as u64),
                                        runtime.gpui_image_asset_retained_count,
                                        bytes_to_human(
                                            runtime.image_asset_resident_bytes as u64
                                        ),
                                        bytes_to_human(
                                            runtime
                                                .gpui_image_asset_largest_resident_bytes
                                                as u64
                                        ),
                                        runtime.gpui_image_cache_evictions,
                                        runtime.gpui_image_drop_count,
                                        runtime.gpui_atlas_remove_count
                                    )),
                                ),
                                (
                                    SharedString::from("全局图像资产"),
                                    SharedString::from(format!(
                                        "resource {} items {} / inline {} items {} / compressed {} items {} / target {} items {}",
                                        runtime.gpui_global_image_resource_count,
                                        bytes_to_human(
                                            runtime.gpui_global_image_resource_resident_bytes as u64
                                        ),
                                        runtime.gpui_global_image_inline_count,
                                        bytes_to_human(
                                            runtime.gpui_global_image_inline_resident_bytes as u64
                                        ),
                                        runtime.gpui_global_image_compressed_count,
                                        bytes_to_human(
                                            runtime.gpui_global_image_compressed_bytes as u64
                                        ),
                                        runtime.gpui_global_image_sized_count,
                                        bytes_to_human(
                                            runtime.gpui_global_image_sized_resident_bytes as u64
                                        ),
                                    )),
                                ),
                                (
                                    SharedString::from("图像解码"),
                                    SharedString::from(format!(
                                        "{} 次 / {} -> {} / {} 帧 / max {:.2} ms / slow {}",
                                        runtime.gpui_image_processing_count,
                                        bytes_to_human(
                                            runtime.gpui_image_processing_total_compressed_bytes as u64
                                        ),
                                        bytes_to_human(
                                            runtime.gpui_image_processing_total_decoded_bytes as u64
                                        ),
                                        runtime.gpui_image_processing_total_frames,
                                        runtime.gpui_image_processing_max_time_ms,
                                        runtime.gpui_image_processing_slow_count
                                    )),
                                ),
                                (
                                    SharedString::from("Pass"),
                                    SharedString::from(format!(
                                        "mask {} / main {} / composite {}",
                                        runtime.gpui_mask_pass_count,
                                        runtime.gpui_main_pass_count,
                                        runtime.gpui_composite_pass_count
                                    )),
                                ),
                                (
                                    SharedString::from("Retained copy"),
                                    SharedString::from(format!(
                                        "{} pixels / estimated {} read+write",
                                        runtime.gpui_retained_copy_pixels,
                                        bytes_to_human(
                                            runtime.gpui_retained_copy_estimated_bytes as u64
                                        )
                                    )),
                                ),
                                (
                                    SharedString::from("Blur pixels"),
                                    SharedString::from(format!(
                                        "source {} / targets {} / levels {:?}",
                                        runtime.gpui_backdrop_blur_source_pixels,
                                        runtime.gpui_backdrop_blur_target_pixels,
                                        runtime.gpui_backdrop_blur_level_pixels
                                    )),
                                ),
                                (
                                    SharedString::from("Bind group"),
                                    SharedString::from(format!(
                                        "{} create / {} hits / {} misses",
                                        runtime.gpui_bind_group_creations,
                                        runtime.gpui_bind_group_cache_hits,
                                        runtime.gpui_bind_group_cache_misses
                                    )),
                                ),
                                (
                                    SharedString::from("上传 arena"),
                                    SharedString::from(format!(
                                        "uniform {} / {} used, storage {} / {} used",
                                        bytes_to_human(
                                            runtime.gpui_upload_arena_uniform_used as u64
                                        ),
                                        bytes_to_human(
                                            runtime.gpui_upload_arena_uniform_capacity as u64
                                        ),
                                        bytes_to_human(
                                            runtime.gpui_upload_arena_storage_used as u64
                                        ),
                                        bytes_to_human(
                                            runtime.gpui_upload_arena_storage_capacity as u64
                                        )
                                    )),
                                ),
                                (
                                    SharedString::from("GPU 缓存"),
                                    SharedString::from(format!(
                                        "{} hits / {} misses / GPU retained {} / surface {} / atlas mono {} poly {} live {} unused {} / unified {}",
                                        runtime.gpui_gpu_cache_hits,
                                        runtime.gpui_gpu_cache_misses,
                                        bytes_to_human(runtime.gpui_gpu_retained_bytes as u64),
                                        bytes_to_human(
                                            runtime.gpu_surface_texture_bytes as u64
                                        ),
                                        bytes_to_human(runtime.atlas_monochrome_bytes as u64),
                                        bytes_to_human(runtime.atlas_polychrome_bytes as u64),
                                        runtime.atlas_live_keys,
                                        bytes_to_human(runtime.atlas_unused_bytes as u64),
                                        bytes_to_human(
                                            runtime.gpu_estimated_total_retained_bytes as u64
                                        )
                                    )),
                                ),
                                (
                                    SharedString::from("Allocator"),
                                    SharedString::from(format!(
                                        "allocated {} / reserved {} / {} blocks / {} allocations",
                                        bytes_to_human(
                                            runtime.gpui_allocator_allocated_bytes as u64
                                        ),
                                        bytes_to_human(
                                            runtime.gpui_allocator_reserved_bytes as u64
                                        ),
                                        runtime.gpui_allocator_block_count,
                                        runtime.gpui_allocator_allocation_count
                                    )),
                                ),
                                (
                                    SharedString::from("Allocator buckets"),
                                    SharedString::from(format!(
                                        "gpu-only {} / {} / {} blocks, cpu->gpu {} / {} / {} blocks, gpu->cpu {} / {} / {} blocks",
                                        bytes_to_human(
                                            runtime
                                                .gpui_allocator_gpu_only_allocated_bytes
                                                as u64
                                        ),
                                        bytes_to_human(
                                            runtime
                                                .gpui_allocator_gpu_only_reserved_bytes
                                                as u64
                                        ),
                                        runtime.gpui_allocator_gpu_only_block_count,
                                        bytes_to_human(
                                            runtime
                                                .gpui_allocator_cpu_to_gpu_allocated_bytes
                                                as u64
                                        ),
                                        bytes_to_human(
                                            runtime
                                                .gpui_allocator_cpu_to_gpu_reserved_bytes
                                                as u64
                                        ),
                                        runtime.gpui_allocator_cpu_to_gpu_block_count,
                                        bytes_to_human(
                                            runtime
                                                .gpui_allocator_gpu_to_cpu_allocated_bytes
                                                as u64
                                        ),
                                        bytes_to_human(
                                            runtime
                                                .gpui_allocator_gpu_to_cpu_reserved_bytes
                                                as u64
                                        ),
                                        runtime.gpui_allocator_gpu_to_cpu_block_count
                                    )),
                                ),
                                (
                                    SharedString::from("HAL memory"),
                                    SharedString::from(format!(
                                        "buffer {} / texture {} / accel {} / {} allocations",
                                        bytes_to_human(
                                            runtime.gpui_hal_buffer_memory_bytes as u64
                                        ),
                                        bytes_to_human(
                                            runtime.gpui_hal_texture_memory_bytes as u64
                                        ),
                                        bytes_to_human(
                                            runtime
                                                .gpui_hal_acceleration_structure_memory_bytes
                                                as u64
                                        ),
                                        runtime.gpui_hal_memory_allocation_count
                                    )),
                                ),
                                (
                                    SharedString::from("Staging buffer"),
                                    SharedString::from(format!(
                                        "live {} ({} buffers, peak {}) / pending {} ({} buffers, peak {}) / created {}",
                                        bytes_to_human(
                                            runtime.gpui_core_staging_buffer_live_bytes as u64
                                        ),
                                        runtime.gpui_core_staging_buffer_live_count,
                                        bytes_to_human(
                                            runtime
                                                .gpui_core_staging_buffer_peak_live_bytes
                                                as u64
                                        ),
                                        bytes_to_human(
                                            runtime.gpui_core_staging_buffer_pending_bytes
                                                as u64
                                        ),
                                        runtime.gpui_core_staging_buffer_pending_count,
                                        bytes_to_human(
                                            runtime
                                                .gpui_core_staging_buffer_peak_pending_bytes
                                                as u64
                                        ),
                                        bytes_to_human(
                                            runtime.gpui_core_staging_buffer_created_bytes as u64
                                        )
                                    )),
                                ),
                                (
                                    SharedString::from("Retained targets"),
                                    SharedString::from(format!(
                                        "frame={} path={} backdrop={} depth={} blur_groups={}",
                                        bool_label(runtime.gpui_has_retained_frame_target),
                                        bool_label(runtime.gpui_has_path_textures),
                                        bool_label(runtime.gpui_has_backdrop_texture),
                                        bool_label(runtime.gpui_has_depth_texture),
                                        runtime.gpui_backdrop_blur_target_groups
                                    )),
                                ),
                                (
                                    SharedString::from("调度器"),
                                    SharedString::from(format!(
                                        "{} wakeup / {} foreground-yield / {:.2} ms idle / refresh {} / effects {} / fallback {}",
                                        runtime.gpui_scheduler_wakeups,
                                        runtime.gpui_foreground_task_budget_exhaustions,
                                        runtime.gpui_idle_sleep_time_ms,
                                        runtime.gpui_coalesced_refresh_count,
                                        runtime.gpui_coalesced_refresh_effect_count,
                                        runtime.gpui_full_redraw_fallback_count
                                    )),
                                ),
                                (
                                    SharedString::from("Surface 健康"),
                                    SharedString::from(format!(
                                        "{} reconfig / {} error / {} partial",
                                        runtime.gpui_gpu_surface_reconfigure_count,
                                        runtime.gpui_gpu_surface_error_count,
                                        runtime.gpui_partial_redraw_count
                                    )),
                                ),
                                (
                                    SharedString::from("Backdrop blur"),
                                    SharedString::from(format!(
                                        "{} primitives / {} target groups",
                                        runtime.gpui_backdrop_blur_primitives,
                                        runtime.gpui_backdrop_blur_target_groups
                                    )),
                                ),
                            ])
                        .into_any_element(),
                        render_window_metrics_panel(&colors, runtime).into_any_element(),
                    ]),
            )
            .child(panel_card(&colors, copy.stall_monitor, div()
                    .rounded(px(crate::ui::theme::tokens::radius::SM))
                    .bg(colors.surface)
                    .border_1()
                    .border_color(border)
                    .p(px(10.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .whitespace_normal()
                            .child(stall_preview),
                    )))
        });

        let active_console_path = match self.console_source {
            ConsoleSource::LatestLog => latest_log_path.clone(),
            ConsoleSource::StallWatch => stall_log_path.clone(),
        };
        let active_console_label = match self.console_source {
            ConsoleSource::LatestLog => copy.latest_log,
            ConsoleSource::StallWatch => copy.stall_log,
        };
        let active_console_tail = match self.console_source {
            ConsoleSource::LatestLog => &self.log_tail,
            ConsoleSource::StallWatch => &self.stall_log_tail,
        };
        let active_console_error = match self.console_source {
            ConsoleSource::LatestLog => self.log_tail_error.clone(),
            ConsoleSource::StallWatch => self.stall_log_error.clone(),
        };
        let active_console_updated_at = match self.console_source {
            ConsoleSource::LatestLog => self.log_tail_last_updated,
            ConsoleSource::StallWatch => self.stall_log_last_updated,
        };

        let console = (self.tab == DebugTab::Console).then(|| {
            let source_items = [
                (
                    "latest",
                    if zh { "应用日志" } else { "Application" },
                    ConsoleSource::LatestLog,
                ),
                (
                    "stall",
                    if zh { "前台阻塞" } else { "Stall watch" },
                    ConsoleSource::StallWatch,
                ),
            ]
            .into_iter()
            .map(|(id, label, source)| {
                let handle = cx.weak_entity();
                TabItem::new(id, label, self.console_source == source, move |_, cx| {
                    let _ = handle.update(cx, |this, cx| {
                        if this.console_source != source {
                            this.console_source = source;
                            this.console_filter = ConsoleFilter::All;
                            cx.notify();
                        }
                    });
                })
            })
            .collect();
            let level_items = [
                ("all", copy.filter_all, ConsoleFilter::All),
                ("error", copy.filter_errors, ConsoleFilter::Error),
                ("warn", copy.filter_warnings, ConsoleFilter::Warn),
                ("info", copy.filter_info, ConsoleFilter::Info),
                ("debug", copy.filter_debug, ConsoleFilter::Debug),
                ("trace", copy.filter_trace, ConsoleFilter::Trace),
            ]
            .into_iter()
            .map(|(id, label, filter)| {
                let handle = cx.weak_entity();
                TabItem::new(id, label, self.console_filter == filter, move |_, cx| {
                    let _ = handle.update(cx, |this, cx| {
                        if this.console_filter != filter {
                            this.console_filter = filter;
                            cx.notify();
                        }
                    });
                })
            })
            .collect();
            let source_tabs = Tabs::new(
                "debug-console-source",
                &segmented_colors(&colors),
                source_items,
            )
            .reference_segment()
            .embedded()
            .height(px(32.));
            let level_tabs = Tabs::new(
                "debug-console-level",
                &segmented_colors(&colors),
                level_items,
            )
            .reference_segment()
            .embedded()
            .height(px(32.));
            panel_card(
                &colors,
                copy.console,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(muted)
                                    .child(copy.log_source),
                            )
                            .child(source_tabs)
                            .child(
                                action_button("debug-open-current-log", copy.open_current_log)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let path = match this.console_source {
                                            ConsoleSource::LatestLog => {
                                                file_ops::logs_dir().join("latest.log")
                                            }
                                            ConsoleSource::StallWatch => {
                                                file_ops::logs_dir().join("ui_foreground_stall.log")
                                            }
                                        };
                                        open_path_in_background(
                                            path,
                                            SharedString::from(format!(
                                                "{}: {}",
                                                copy.opened, copy.open_current_log
                                            )),
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            )
                            .child(
                                action_button("debug-copy-console", copy.copy_console).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        let text = match this.console_source {
                                            ConsoleSource::LatestLog => this.log_tail.to_string(),
                                            ConsoleSource::StallWatch => {
                                                this.stall_log_tail.to_string()
                                            }
                                        };
                                        if text.trim().is_empty() {
                                            toast::error(
                                                cx,
                                                SharedString::from(copy.console_empty),
                                            );
                                            return;
                                        }
                                        copy_text_to_clipboard(
                                            text,
                                            SharedString::from(format!(
                                                "{}: {}",
                                                copy.copied, copy.copy_console
                                            )),
                                            cx,
                                        );
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .child(path_block(
                        active_console_label,
                        SharedString::from(active_console_path.to_string_lossy().to_string()),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(muted)
                                    .child(copy.console_filters),
                            )
                            .child(level_tabs),
                    )
                    .children(active_console_error.map(|error| {
                        div()
                            .text_size(px(11.))
                            .text_color(colors.danger)
                            .whitespace_normal()
                            .child(error)
                    }))
                    .child(
                        div().text_size(px(11.)).text_color(muted).child(
                            active_console_updated_at
                                .map(|updated_at| {
                                    copy.console_updated.replace(
                                        "{time}",
                                        &chrono::DateTime::<chrono::Local>::from(updated_at)
                                            .format("%H:%M:%S")
                                            .to_string(),
                                    )
                                })
                                .unwrap_or_else(|| copy.console_not_updated.to_string()),
                        ),
                    )
                    .child(render_log_console(
                        active_console_tail,
                        text,
                        border,
                        muted,
                        &colors,
                        copy,
                        self.console_filter,
                        console_height,
                    )),
            )
        });

        let content = match self.tab {
            DebugTab::Overview => overview.map_or_else(
                || Empty {}.into_any_element(),
                |content| content.into_any_element(),
            ),
            DebugTab::Elements => elements.map_or_else(
                || Empty {}.into_any_element(),
                |content| content.into_any_element(),
            ),
            DebugTab::Performance => performance.map_or_else(
                || Empty {}.into_any_element(),
                |content| content.into_any_element(),
            ),
            DebugTab::Console => console.map_or_else(
                || Empty {}.into_any_element(),
                |content| content.into_any_element(),
            ),
        };

        div().relative().size_full()
            .child(super::layout::page(
                &colors,
                px(debug_window_width),
                copy.devtools.into(),
                crate::utils::app_info::version().into(),
                navigation,
                content,
                self.tab != DebugTab::Elements,
            ))
            .child(toast::window_layer(window, cx))
    }
}

#[cfg(test)]
mod realtime_refresh_tests {
    use super::{DebugRuntimeSnapshot, main_window_realtime_metric};
    use crate::ui::window::debug::state::DebugWindowMetrics;

    fn metrics(window_id: u64, draw_count: usize) -> DebugWindowMetrics {
        DebugWindowMetrics {
            window_id,
            draw_count,
            ..DebugWindowMetrics::default()
        }
    }

    #[test]
    fn debug_window_draws_do_not_change_main_realtime_metric() {
        let mut before = DebugRuntimeSnapshot {
            main_window_id: Some(1),
            debug_window_id: Some(2),
            gpui_window_metrics: vec![metrics(1, 10), metrics(2, 100)],
            ..DebugRuntimeSnapshot::default()
        };
        let main_before = main_window_realtime_metric(&before, before.main_window_id);

        before.gpui_window_metrics[1].draw_count = 101;
        before.gpui_window_metrics[1].request_redraw_count = 101;

        let main_after = main_window_realtime_metric(&before, before.main_window_id);
        assert_eq!(main_before, main_after);
    }

    #[test]
    fn frame_summary_uses_the_measured_callback_not_the_reciprocal_frame_rate() {
        let mut m = metrics(1, 10);
        m.present_fps_milli = 60_000;
        m.frame_duration_sample_count = 8;
        m.frame_duration_p50_micros = 2_250;
        let mut runtime = DebugRuntimeSnapshot {
            gpui_window_metrics: vec![m],
            ..Default::default()
        };
        let state = super::DebugState {
            main_window_id: Some(1),
            ..Default::default()
        };
        super::bind_window_roles(&mut runtime, &state);
        assert_eq!(runtime.main_fps, 60.);
        assert_eq!(runtime.main_frame_time_ms, 2.25);
    }

    #[test]
    fn rereading_unchanged_log_text_preserves_its_original_timestamp() {
        let mut text = gpui::SharedString::default();
        let (mut ts, mut error) = (None, None);
        assert!(super::apply_log_tail_refresh(
            &mut text,
            &mut ts,
            &mut error,
            Ok("first".into()),
            "test"
        ));
        let first = ts;
        assert!(first.is_some());
        assert!(!super::apply_log_tail_refresh(
            &mut text,
            &mut ts,
            &mut error,
            Ok("first".into()),
            "test"
        ));
        assert_eq!(first, ts);
    }

    #[test]
    fn main_window_draw_changes_realtime_metric() {
        let mut runtime = DebugRuntimeSnapshot {
            main_window_id: Some(1),
            debug_window_id: Some(2),
            gpui_window_metrics: vec![metrics(1, 10), metrics(2, 100)],
            ..DebugRuntimeSnapshot::default()
        };
        let before = main_window_realtime_metric(&runtime, runtime.main_window_id);

        runtime.gpui_window_metrics[0].draw_count = 11;
        runtime.gpui_window_metrics[0].present_count = 11;

        let after = main_window_realtime_metric(&runtime, runtime.main_window_id);
        assert_ne!(before, after);
    }
}
