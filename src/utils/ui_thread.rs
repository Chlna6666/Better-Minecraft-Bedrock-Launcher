//! UI 线程阻塞操作诊断。
//!
//! GPUI 事件循环线程在 [`mark_event_loop_thread`] 注册。此后受监控的阻塞入口通过
//! [`blocking_scope`] 声明自己，若在事件循环线程上执行，会按模式记录或拒绝。
//!
//! 模式由 `BMCBL_UI_IO_GUARD` 控制：`off`/`0` 关闭，`report`/`on`/`1` 记录，
//! `panic` 直接断言。未设置时 debug 构建记录、release 构建关闭，因此 release 默认零开销。
//!
//! 事件循环之前的启动初始化（例如认证、首次版本扫描）是合法的同步路径，注册发生在其后，
//! 不会误报。

use std::collections::HashSet;
use std::panic::Location;
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::Instant;

use tracing::{debug, warn};

/// 覆盖诊断模式的环境变量。
pub(crate) const GUARD_ENV: &str = "BMCBL_UI_IO_GUARD";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Off,
    Report,
    Panic,
}

static MODE: OnceLock<Mode> = OnceLock::new();
static EVENT_LOOP_THREAD: OnceLock<ThreadId> = OnceLock::new();
static REPORTED_OPERATIONS: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();

fn decide_mode(value: Option<&str>, debug_build: bool) -> Mode {
    match value.map(str::trim) {
        Some("off" | "0") => Mode::Off,
        Some("panic" | "strict") => Mode::Panic,
        Some("") | None => {
            if debug_build {
                Mode::Report
            } else {
                Mode::Off
            }
        }
        Some(_) => Mode::Report,
    }
}

fn active_mode() -> Mode {
    *MODE.get().unwrap_or(&Mode::Off)
}

/// 在 GPUI 事件循环入口注册当前线程身份与诊断模式。
pub(crate) fn mark_event_loop_thread() {
    let _ = EVENT_LOOP_THREAD.set(std::thread::current().id());
    let _ = MODE.set(decide_mode(
        std::env::var(GUARD_ENV).ok().as_deref(),
        cfg!(debug_assertions),
    ));
}

pub(crate) fn is_event_loop_thread() -> bool {
    EVENT_LOOP_THREAD
        .get()
        .is_some_and(|thread| *thread == std::thread::current().id())
}

/// 声明一段可能阻塞的同步工作，返回记录耗时的作用域。
///
/// 仅在事件循环线程且诊断开启时产生日志或断言；其他线程上等价于一次 `Instant::now()`。
#[must_use]
#[track_caller]
pub(crate) fn blocking_scope(operation: &'static str) -> BlockingScope {
    BlockingScope {
        operation,
        location: Location::caller(),
        started: Instant::now(),
        on_event_loop: active_mode() != Mode::Off && is_event_loop_thread(),
    }
}

pub(crate) struct BlockingScope {
    operation: &'static str,
    location: &'static Location<'static>,
    started: Instant,
    on_event_loop: bool,
}

impl Drop for BlockingScope {
    fn drop(&mut self) {
        if !self.on_event_loop {
            return;
        }

        let elapsed_ms = self.started.elapsed().as_secs_f64() * 1000.0;

        if active_mode() == Mode::Panic && !std::thread::panicking() {
            panic!(
                "UI 线程执行了阻塞操作 {}（{elapsed_ms:.3} ms）：{}",
                self.operation, self.location
            );
        }

        if report_once(self.operation) {
            warn!(
                operation = self.operation,
                location = %self.location,
                elapsed_ms,
                "UI 线程执行了阻塞操作"
            );
        } else {
            debug!(
                operation = self.operation,
                location = %self.location,
                elapsed_ms,
                "UI 线程重复执行阻塞操作"
            );
        }
    }
}

fn report_once(operation: &'static str) -> bool {
    let reported = REPORTED_OPERATIONS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut reported = reported
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reported.insert(operation)
}

#[cfg(test)]
mod tests {
    use super::{Mode, decide_mode};

    #[test]
    fn guard_defaults_follow_build_profile() {
        assert_eq!(decide_mode(None, true), Mode::Report);
        assert_eq!(decide_mode(None, false), Mode::Off);
    }

    #[test]
    fn guard_env_selects_reject_or_silence() {
        assert_eq!(decide_mode(Some("off"), true), Mode::Off);
        assert_eq!(decide_mode(Some("0"), false), Mode::Off);
        assert_eq!(decide_mode(Some("panic"), false), Mode::Panic);
        assert_eq!(decide_mode(Some("strict"), true), Mode::Panic);
        assert_eq!(decide_mode(Some("report"), false), Mode::Report);
        assert_eq!(decide_mode(Some("1"), false), Mode::Report);
        assert_eq!(decide_mode(Some("unexpected"), false), Mode::Report);
    }

    #[test]
    fn reporting_is_deduplicated_per_operation() {
        assert!(super::report_once("test::operation"));
        assert!(!super::report_once("test::operation"));
        assert!(super::report_once("test::other_operation"));
    }
}
