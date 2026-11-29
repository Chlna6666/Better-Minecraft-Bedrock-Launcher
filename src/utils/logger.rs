#![expect(
    unsafe_code,
    reason = "console logging configures native Windows output handles"
)]

use crate::utils::diagnostics;
use crate::utils::file_ops;
use crate::utils::log_manager::ManagedLogWriter;
use once_cell::sync::{Lazy, OnceCell};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber, info};
#[cfg(test)]
use tracing::{debug, error, warn};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::Layer;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use tracing_subscriber::layer::Context;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

// 程序启动时间
static START_TIME: Lazy<Instant> = Lazy::new(Instant::now);

const LOG_THROTTLE_WINDOW: Duration = Duration::from_secs(3);
const LOG_THROTTLE_RETENTION: Duration = Duration::from_secs(120);
const LOG_THROTTLE_CLEANUP_INTERVAL: Duration = Duration::from_secs(15);
const LOG_THROTTLE_MAX_TRACKED: usize = 4096;
const DEBUG_LOG_FILTER: &str = "bmcbl=debug,bmcbl::ui::window::map_viewer=debug,bedrock_leveldb=info,bedrock_world=debug,bedrock_map_render=debug,gpui=debug,plugin=debug,reqwest=info,hyper=warn,hyper_util=warn,h2=warn,rustls=warn,info";

static LOG_THROTTLE_STATE: Lazy<Mutex<LogThrottleState>> =
    Lazy::new(|| Mutex::new(LogThrottleState::default()));
static LATEST_LOG_PATH: OnceCell<PathBuf> = OnceCell::new();

#[derive(Default)]
struct LogThrottleState {
    entries: HashMap<LogThrottleKey, LogThrottleEntry>,
    last_cleanup: Option<Instant>,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct LogThrottleKey {
    level: Level,
    target: String,
    fields: String,
}

#[derive(Clone, Debug)]
struct LogThrottleEntry {
    last_emitted: Instant,
    last_seen: Instant,
    suppressed: u32,
}

impl LogThrottleState {
    fn cleanup(&mut self, now: Instant) {
        let should_cleanup = match self.last_cleanup {
            Some(last_cleanup) => now.duration_since(last_cleanup) >= LOG_THROTTLE_CLEANUP_INTERVAL,
            None => true,
        } || self.entries.len() > LOG_THROTTLE_MAX_TRACKED;

        if !should_cleanup {
            return;
        }

        self.entries
            .retain(|_, entry| now.duration_since(entry.last_seen) <= LOG_THROTTLE_RETENTION);
        self.last_cleanup = Some(now);

        if self.entries.len() <= LOG_THROTTLE_MAX_TRACKED {
            return;
        }

        let mut by_last_seen: Vec<_> = self
            .entries
            .iter()
            .map(|(key, entry)| (key.clone(), entry.last_seen))
            .collect();
        by_last_seen.sort_by_key(|(_, last_seen)| *last_seen);

        let overflow = by_last_seen.len().saturating_sub(LOG_THROTTLE_MAX_TRACKED);
        for (key, _) in by_last_seen.into_iter().take(overflow) {
            self.entries.remove(&key);
        }
    }
}

#[derive(Default)]
struct LogThrottleVisitor {
    fields: Vec<String>,
}

impl LogThrottleVisitor {
    fn push_value(&mut self, field: &Field, value: String) {
        self.fields.push(format!("{}={}", field.name(), value));
    }
}

impl Visit for LogThrottleVisitor {
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push_value(field, value.to_string());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push_value(field, value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push_value(field, value.to_string());
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.push_value(field, value.to_owned());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.push_value(field, value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.push_value(field, format!("{:?}", value));
    }
}

fn should_throttle_level(level: &Level) -> bool {
    matches!(*level, Level::ERROR | Level::WARN)
}

fn build_log_throttle_key(event: &Event<'_>) -> LogThrottleKey {
    let metadata = event.metadata();
    let mut visitor = LogThrottleVisitor::default();
    event.record(&mut visitor);

    LogThrottleKey {
        level: *metadata.level(),
        target: metadata.target().to_owned(),
        fields: visitor.fields.join(" | "),
    }
}

#[derive(Clone, Debug)]
struct LogThrottleLayer {
    window: Duration,
}

impl Default for LogThrottleLayer {
    fn default() -> Self {
        Self {
            window: LOG_THROTTLE_WINDOW,
        }
    }
}

impl<S> Layer<S> for LogThrottleLayer
where
    S: Subscriber,
{
    fn event_enabled(&self, event: &Event<'_>, _ctx: Context<'_, S>) -> bool {
        let level = event.metadata().level();
        if !should_throttle_level(level) {
            return true;
        }

        let now = Instant::now();
        let key = build_log_throttle_key(event);
        let mut state = LOG_THROTTLE_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        state.cleanup(now);

        match state.entries.get_mut(&key) {
            Some(entry) => {
                entry.last_seen = now;
                if now.duration_since(entry.last_emitted) < self.window {
                    entry.suppressed = entry.suppressed.saturating_add(1);
                    return false;
                }

                entry.last_emitted = now;
                entry.suppressed = 0;
                true
            }
            None => {
                state.entries.insert(
                    key,
                    LogThrottleEntry {
                        last_emitted: now,
                        last_seen: now,
                        suppressed: 0,
                    },
                );
                true
            }
        }
    }
}

// Optional attached terminal output is redacted too. A complete formatted event
// is accumulated before writing, so tokens split across fmt::Write calls cannot leak.
#[derive(Default)]
struct RedactedConsoleWriter {
    bytes: Vec<u8>,
}

impl std::io::Write for RedactedConsoleWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for RedactedConsoleWriter {
    fn drop(&mut self) {
        if self.bytes.is_empty() {
            return;
        }
        let decoded = String::from_utf8_lossy(&self.bytes);
        let output = crate::utils::log_privacy::redact_log_text(&decoded);
        let _ = crate::utils::console_output::write_stdout(&output);
    }
}

// 自定义启动时间计时器
struct UptimeTimer;

impl FormatTime for UptimeTimer {
    fn format_time(&self, w: &mut Writer<'_>) -> Result<(), std::fmt::Error> {
        write!(w, "{}", elapsed_time()) // 直接返回 `write!` 的结果
    }
}

// 返回程序启动后的运行时间
fn elapsed_time() -> String {
    let elapsed = START_TIME.elapsed();
    let millis = elapsed.as_millis();
    let seconds = millis / 1000;
    let minutes = seconds / 60;
    let hours = minutes / 60;

    let millis = millis % 1000;
    let seconds = seconds % 60;
    let minutes = minutes % 60;
    let hours = hours % 24;

    format!("{:02}:{:02}:{:02}.{:03}", hours, minutes, seconds, millis)
}

fn append_crash_line(message: &str) {
    let safe_message = crate::utils::log_privacy::redact_log_text(message);
    let message = safe_message.as_ref();
    // Keep crash diagnostics after the buffered context instead of racing the
    // asynchronous writer. This only runs on panic/unhandled-exception paths.
    let _ = crate::utils::log_manager::flush_async_logs(Duration::from_millis(200));
    let Some(path) = LATEST_LOG_PATH.get() else {
        let _ = crate::utils::console_output::write_stderr(&format!("{message}\n"));
        return;
    };

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{message}");
        let _ = file.flush();
    } else {
        let _ = crate::utils::console_output::write_stderr(&format!("{message}\n"));
    }
}

fn default_log_filter(debug_enabled: bool, gpui_trace_enabled: bool) -> String {
    let log_level = if debug_enabled {
        // Keep project diagnostics rich, but avoid frame-level network logs from dependencies.
        DEBUG_LOG_FILTER
    } else {
        "info"
    };
    // Enable only rendering diagnostics, including native Vulkan GPU queries.
    // Network crates and the rest of GPUI keep their original levels.
    let gpui_trace = if gpui_trace_enabled {
        ",gpui=debug,gpui::diagnostics=trace,bmcbl::ui::render_trace=trace,nova_dx12_surface=debug,gfx_vulkan::gpu=trace"
    } else {
        ""
    };
    format!("{log_level}{gpui_trace},blade_graphics=warn")
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|panic_info| {
        let location = panic_info
            .location()
            .map(|location| format!("{}:{}", location.file(), location.line()))
            .unwrap_or_else(|| "unknown".to_string());
        let payload = if let Some(payload) = panic_info.payload().downcast_ref::<&str>() {
            (*payload).to_string()
        } else if let Some(payload) = panic_info.payload().downcast_ref::<String>() {
            payload.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let backtrace = std::backtrace::Backtrace::force_capture();
        append_crash_line(&format!(
            "{} ERROR BMCBL::utils::logger: panic captured: location={} payload={} backtrace={backtrace}",
            elapsed_time(),
            location,
            payload
        ));
        if let Err(error) =
            diagnostics::record_panic_signal(Some(location), payload, Some(backtrace.to_string()))
        {
            let _ = crate::utils::console_output::write_stderr(&format!("Failed to persist panic diagnostics: {error:#}\n"));
        }
    }));
}

#[cfg(windows)]
fn install_unhandled_exception_hook() {
    use windows::Win32::System::Diagnostics::Debug::{
        EXCEPTION_EXECUTE_HANDLER, EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
    };

    fn exception_summary(exception_info: *const EXCEPTION_POINTERS) -> (u32, usize) {
        if exception_info.is_null() {
            return (0_u32, 0_usize);
        }

        // SAFETY: The OS invokes this callback with a valid pointer for the current crash.
        let record = unsafe { (*exception_info).ExceptionRecord };
        if record.is_null() {
            return (0_u32, 0_usize);
        }

        // SAFETY: `record` comes from the OS exception callback and is valid for this call.
        let record = unsafe { &*record };
        (
            record.ExceptionCode.0 as u32,
            record.ExceptionAddress as usize,
        )
    }

    unsafe extern "system" fn handle_unhandled_exception(
        exception_info: *const EXCEPTION_POINTERS,
    ) -> i32 {
        let (code, address) = exception_summary(exception_info);
        append_crash_line(&format!(
            "{} ERROR BMCBL::utils::logger: unhandled exception captured: code=0x{:08X} address=0x{:X}",
            elapsed_time(),
            code,
            address
        ));
        let _ = diagnostics::record_unhandled_exception_signal(code, address);

        EXCEPTION_EXECUTE_HANDLER
    }

    // First-chance vectored handlers observe normal debugger notifications
    // (0x40010006 / 0x4001000A) and handled language exceptions. Logging
    // each of those using append_crash_line synchronously flushes the async
    // writer and the file, severely stalling the GPU owner thread during
    // debugging. Only log true unhandled crashes through the last-chance
    // exception filter, retaining the separate panic hook.
    //
    // SAFETY: Installing a single process-wide unhandled exception filter is intended Win32 usage.
    unsafe {
        let _ = SetUnhandledExceptionFilter(Some(handle_unhandled_exception));
    }
}

#[cfg(not(windows))]
fn install_unhandled_exception_hook() {}

// 初始化日志系统
pub fn init_logging(
    debug_enabled: bool,
    gpui_trace_enabled: bool,
    log_management: &crate::config::settings::LogManagementConfig,
    console_output: bool,
) {
    let logs_dir: PathBuf = file_ops::logs_dir();
    let latest_log_file = logs_dir.join("latest.log");
    if LATEST_LOG_PATH.set(latest_log_file.clone()).is_err() {
        let _ = crate::utils::console_output::write_stderr("Latest log path was already initialized\n");
    }

    // tracing-subscriber installs its own log bridge from try_init below; calling
    // LogTracer::init here first makes try_init fail with "logger already set"
    // and leaves the process without any tracing subscriber.

    let log_writer = match ManagedLogWriter::initialize(&logs_dir, log_management) {
        Ok(writer) => writer,
        Err(error) => {
            let _ = crate::utils::console_output::write_stderr(&format!(
                "Failed to initialize managed logs in {}: {}\n",
                logs_dir.display(),
                error
            ));
            return;
        }
    };

    // 控制台层。只有真正连接到终端时才格式化控制台输出：release 的
    // windows_subsystem 没有控制台，重定向后的 stdout 也可能阻塞。UI/GPU owner
    // 线程不应为看不见的控制台承担格式化与管道写入成本。
    let console_enabled = console_output && std::io::stdout().is_terminal();
    // Being attached to a console does not imply VT support (notably on
    // older Windows hosts). Probe/enable VT once, without altering code pages.
    let console_color_enabled =
        console_enabled && crate::utils::console_output::supports_ansi_stdout();
    let console_layer = tracing_subscriber::fmt::layer()
        .with_writer(RedactedConsoleWriter::default)
        .with_timer(UptimeTimer) // 使用启动时间计时器
        .with_ansi(console_color_enabled) // 仅在 VT 实际可用时输出 ANSI
        .with_target(true) // 显示目标模块
        .with_filter(tracing_subscriber::filter::filter_fn(move |_| {
            console_enabled
        }));

    let latest_log_layer = tracing_subscriber::fmt::layer()
        .with_timer(UptimeTimer)
        .with_ansi(false)
        .with_target(true)
        .with_writer(log_writer);

    let default_filter = default_log_filter(debug_enabled, gpui_trace_enabled);
    // An explicit RUST_LOG replaces the preset so operators can scope plugin
    // namespaces, e.g. `RUST_LOG=info,plugin::worldport=debug`.
    let filter = match std::env::var("RUST_LOG") {
        Ok(directives) if !directives.trim().is_empty() => EnvFilter::new(directives),
        _ => EnvFilter::new(default_filter),
    };

    let registry = tracing_subscriber::registry()
        .with(filter) // 根据配置设置日志级别
        .with(LogThrottleLayer::default()) // 短时间内抑制重复 warn/error 日志风暴
        .with(console_layer) // 控制台日志层
        .with(latest_log_layer); // 最新日志文件层

    if let Err(error) = registry.try_init() {
        let _ = crate::utils::console_output::write_stderr(&format!("Failed to initialize tracing subscriber: {error}\n"));
        return;
    }

    install_panic_hook();
    install_unhandled_exception_hook();

    info!("Logging initialized");
    info!("Debug logging enabled: {}", debug_enabled);
    info!(
        "GPUI/Nova Trace enabled: {} (restart required to change)",
        gpui_trace_enabled
    );
    info!("Managed log files ready: latest.log and archive directory initialized");
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_log_filter_uses_current_crate_target() {
        assert!(DEBUG_LOG_FILTER.contains("bmcbl=debug"));
        assert!(DEBUG_LOG_FILTER.contains("bmcbl::ui::window::map_viewer=debug"));
        assert!(DEBUG_LOG_FILTER.contains("plugin=debug"));
        assert!(DEBUG_LOG_FILTER.contains("bedrock_leveldb=info"));
        assert!(!DEBUG_LOG_FILTER.contains("bedrock_leveldb=trace"));
        assert!(!DEBUG_LOG_FILTER.contains("BMCBL=debug"));
        assert!(!DEBUG_LOG_FILTER.contains("BMCBL::"));
    }

    #[test]
    fn default_debug_filter_enables_bmcbl_debug_logs() {
        let filter = default_log_filter(true, false);
        assert!(filter.contains("bmcbl=debug"));
        assert!(filter.contains("gpui=debug"));
        assert!(filter.contains("blade_graphics=warn"));
    }

    #[test]
    fn default_non_debug_filter_stays_at_info() {
        assert_eq!(
            default_log_filter(false, false),
            "info,blade_graphics=warn"
        );
    }

    #[test]
    fn gpui_trace_filter_is_explicit_and_independent_of_debug() {
        let trace_only = default_log_filter(false, true);
        assert!(trace_only.contains("gpui::diagnostics=trace"));
        assert!(trace_only.contains("bmcbl::ui::render_trace=trace"));
        assert!(trace_only.contains("gfx_vulkan::gpu=trace"));
        assert!(trace_only.contains("gpui=debug"));
        assert!(trace_only.starts_with("info,"));
        assert!(!trace_only.contains("bmcbl=debug"));

        let both = default_log_filter(true, true);
        assert!(both.contains("bmcbl=debug"));
        assert!(both.contains("gpui::diagnostics=trace"));
        assert!(both.contains("gfx_vulkan::gpu=trace"));

        let normal = default_log_filter(false, false);
        let debug_only = default_log_filter(true, false);
        assert!(!normal.contains("gpui::diagnostics=trace"));
        assert!(!debug_only.contains("gpui::diagnostics=trace"));
        assert!(!debug_only.contains("bmcbl::ui::render_trace=trace"));
        assert!(!normal.contains("gfx_vulkan::gpu=trace"));
        assert!(!debug_only.contains("gfx_vulkan::gpu=trace"));
    }

    #[test]
    fn test_logging_init() {
        init_logging(
            true,
            false,
            &crate::config::settings::LogManagementConfig::default(),
            true,
        );
        info!("这是 info 测试日志");
        debug!("这是 debug 测试日志");
        warn!("这是 warn 测试日志");
        error!("这是 error 测试日志");
    }
}
