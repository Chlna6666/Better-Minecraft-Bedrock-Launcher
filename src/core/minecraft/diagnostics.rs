//! Persistent, per-launch Minecraft process diagnostics.
//! This module deliberately does not use the launcher's own panic/Sentry reports.
use crate::utils::{file_ops, log_privacy};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tokio::sync::broadcast;
use uuid::Uuid;
use zip::write::SimpleFileOptions;

pub mod analysis;
pub mod forensics;
pub use analysis::{CrashFinding, CrashReason, Confidence, EvidenceSource};
const GAME_DIAGNOSTICS_SCHEMA: u32 = 7;
const WINDOWS_CONTROL_C_EXIT: u32 = 0xC000_013A;
const MAX_TEXT_BYTES: u64 = 512 * 1024;
const MAX_DUMP_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct CrashExportOptions {
    pub include_launcher: bool,
    pub include_game: bool,
    pub include_extensions: bool,
    pub include_windows: bool,
    pub include_dumps: bool,
    pub redact_text: bool,
}

impl Default for CrashExportOptions {
    fn default() -> Self {
        Self {
            include_launcher: true,
            include_game: true,
            include_extensions: true,
            include_windows: cfg!(target_os = "windows"),
            include_dumps: false,
            redact_text: true,
        }
    }
}

impl CrashExportOptions {
    pub fn includes_any(self) -> bool {
        self.include_launcher || self.include_game || self.include_extensions
            || self.include_windows || self.include_dumps
    }

    pub fn confirmation_required(self) -> bool {
        !self.redact_text || self.include_dumps
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EvidenceCategory {
    Launcher,
    Game,
    Extension,
}

fn evidence_category(name: &str) -> EvidenceCategory {
    if name == "logs/launch-task.log" {
        EvidenceCategory::Launcher
    } else if name == "logs/game.log" {
        EvidenceCategory::Game
    } else {
        EvidenceCategory::Extension
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitKind {
    Running,
    Normal,
    SuspectedCrash,
    ConfirmedCrash,
    RunnerFailure,
    Unknown,
}

impl ExitKind {
    pub fn is_abnormal(self) -> bool {
        matches!(self, Self::SuspectedCrash | Self::ConfirmedCrash | Self::RunnerFailure)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GameSessionReport {
    pub schema_version: u32,
    pub id: String,
    pub task_id: String,
    pub version: String,
    pub game_directory: PathBuf,
    pub platform: String,
    pub pid: u32,
    pub process_created_at: Option<u64>,
    pub compatibility_prefix: Option<PathBuf>,
    pub compatibility_logs: Option<PathBuf>,
    pub compatibility_fault: Option<CompatibilityFault>,
    pub early_exit: bool,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub exit_code: Option<u32>,
    pub exit_signal: Option<i32>,
    pub kind: ExitKind,
    pub summary: String,
    pub acknowledged: bool,
    pub wer_fault: Option<WerFault>,
    pub findings: Vec<CrashFinding>,
    pub forensics: forensics::ForensicSummary,
    pub log_offsets: HashMap<String, u64>,
}

/// Wine and Proton diagnostics do not establish which Windows guest process
/// emitted the error; the observed process is still the native runner.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityFault {
    WineUnhandledException,
    WineDependencyFailure,
    RuntimeFailure,
}

impl CompatibilityFault {
    /// Prefer explicit runner initialization failure over an optional
    /// dependency probe, without overriding a recorded unhandled exception.
    pub const fn diagnostic_priority(self) -> u8 {
        match self {
            Self::WineDependencyFailure => 1,
            Self::RuntimeFailure => 2,
            Self::WineUnhandledException => 3,
        }
    }
}

pub fn classify_compatibility_output(text: &str) -> Option<CompatibilityFault> {
    // Analyze individual lines. A harmless "unhandled exception handler"
    // message must not suppress a real exception on a later line; likewise
    // an optional DLL probe must not hide a fatal runner initialization error.
    let mut dependency = false;
    let mut runtime = false;
    for line in text.lines().take(8192) {
        let lower = line.to_ascii_lowercase();
        let unhandled = ["unhandled page fault", "unhandled exception:",
            "unhandled exception in", "unhandled exception at",
            "wine: unhandled", "wine: assertion failed"]
            .iter().any(|term| lower.contains(term));
        let negated = ["no unhandled exception", "ignoring unhandled exception",
            "unhandled exception handler", "unhandled exception filter"]
            .iter().any(|term| lower.contains(term));
        if unhandled && !negated {
            return Some(CompatibilityFault::WineUnhandledException);
        }
        runtime |= ["wineserver: failed", "failed to initialize wine",
            "proton: fatal", "pressure-vessel-wrap: error"]
            .iter().any(|term| lower.contains(term));
        dependency |= ["err:module:import_dll", "unimplemented function",
            "library not found", "module not found"]
            .iter().any(|term| lower.contains(term));
    }
    if runtime {
        Some(CompatibilityFault::RuntimeFailure)
    } else if dependency {
        Some(CompatibilityFault::WineDependencyFailure)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn parse_linux_proc_starttime(stat: &str) -> Option<u64> {
    // Linux /proc/PID/stat field 2 may contain whitespace and parentheses.
    // Field 22 is the starttime tick counter (index 19 after comm).
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(target_os = "linux")]
fn process_creation_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_linux_proc_starttime(&stat)
}

static REPORT_EVENTS: OnceLock<broadcast::Sender<GameSessionReport>> = OnceLock::new();
static ACTIVE_SESSIONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static REPORT_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn sessions() -> &'static Mutex<HashSet<String>> {
    ACTIVE_SESSIONS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Used by the hidden-window policy to avoid closing the monitor while any
/// launched Minecraft instance remains alive.
pub fn active_sessions() -> usize {
    sessions().lock().map_or(0, |active| active.len())
}

fn event_bus() -> &'static broadcast::Sender<GameSessionReport> {
    REPORT_EVENTS.get_or_init(|| broadcast::channel(64).0)
}

pub fn subscribe() -> broadcast::Receiver<GameSessionReport> {
    event_bus().subscribe()
}

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "Win32 OpenProcess/GetProcessTimes/CloseHandle are unsafe FFI; the HANDLE is checked and closed in this function"
)]
fn process_creation_filetime(pid: u32) -> Option<u64> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: OpenProcess yields a valid owned HANDLE or an error. GetProcessTimes
    // receives initialized FILETIME storage, and the HANDLE is closed on both
    // success and error paths. PID reuse is checked by the caller using this timestamp.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let result = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user)
            .ok()
            .map(|_| ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64);
        let _ = CloseHandle(handle);
        result
    }
}

fn root() -> PathBuf {
    file_ops::state_subdir("diagnostics/game")
}

fn report_path(id: &str) -> Result<PathBuf, String> {
    Uuid::parse_str(id).map_err(|_| "无效的诊断报告 ID".to_string())?;
    Ok(root().join(format!("{id}.json")))
}

/// Monotonic confirmation: a stale running/suspected snapshot or late
/// acknowledgement must not erase a confirmed exit or its immutable evidence.
fn merge_persisted_confirmation(latest: &mut GameSessionReport, existing: GameSessionReport) {
    let acknowledged = latest.acknowledged || existing.acknowledged;
    if (latest.wer_fault.is_none() && existing.wer_fault.is_some())
        || (existing.kind == ExitKind::ConfirmedCrash && latest.kind != ExitKind::ConfirmedCrash)
    {
        *latest = existing;
    }
    latest.acknowledged = acknowledged;
}

/// Caller holds REPORT_WRITE_LOCK; merge immutable crash evidence so a late
/// acknowledgement cannot overwrite a more recent confirmation.
fn save_locked(report: &GameSessionReport) -> Result<(), String> {
    let path = report_path(&report.id)?;
    fs::create_dir_all(root()).map_err(|error| error.to_string())?;
    let mut latest = report.clone();
    if let Ok(existing) = read_report(&report.id) {
        merge_persisted_confirmation(&mut latest, existing);
    }
    let temp = root().join(format!("{}.{}.tmp", report.id, Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(&latest).map_err(|error| error.to_string())?;
    fs::write(&temp, bytes).map_err(|error| error.to_string())?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(temp);
        return Err(error.to_string());
    }
    Ok(())
}

fn save(report: &GameSessionReport) -> Result<(), String> {
    let _guard = REPORT_WRITE_LOCK.lock().map_err(|e| e.to_string())?;
    save_locked(report)
}

impl GameSessionReport {
    pub fn begin(
        task_id: &str, version: &str, game_directory: &Path,
        platform: &str, pid: u32, compatibility_prefix: Option<PathBuf>,
        compatibility_logs: Option<PathBuf>,
        log_offsets: HashMap<String, u64>,
    ) -> Self {
        let report = Self {
            schema_version: GAME_DIAGNOSTICS_SCHEMA,
            id: Uuid::new_v4().to_string(),
            task_id: task_id.to_string(),
            version: version.to_string(),
            game_directory: game_directory.to_path_buf(),
            platform: platform.to_string(),
            pid,
            process_created_at: {
                #[cfg(target_os = "windows")]
                { process_creation_filetime(pid) }
                #[cfg(target_os = "linux")]
                { process_creation_ticks(pid) }
            },
            compatibility_prefix,
            compatibility_logs,
            compatibility_fault: None,
            early_exit: false,
            started_at: Utc::now(),
            ended_at: None,
            exit_code: None,
            exit_signal: None,
            kind: ExitKind::Running,
            summary: "游戏运行中".to_string(),
            acknowledged: false,
            wer_fault: None,
            findings: Vec::new(),
            forensics: forensics::ForensicSummary::default(),
            log_offsets,
        };
        if let Err(error) = save(&report) {
            tracing::warn!(%error, session_id = %report.id, "无法保存游戏会话");
        }
        if let Ok(mut active) = sessions().lock() { active.insert(report.id.clone()); }
        tracing::info!(session_id = %report.id, pid, platform, "游戏会话已开始");
        report
    }

    pub fn finish_compatibility(
        mut self, result: Result<u32, String>, output: &str, early_exit: bool,
    ) -> Self {
        self.early_exit = early_exit;
        let mut start = output.len().saturating_sub(MAX_TEXT_BYTES as usize);
        while !output.is_char_boundary(start) {
            start += 1;
        }
        let tail = &output[start..];
        self.compatibility_fault = self.compatibility_fault.or_else(|| classify_compatibility_output(tail));
        if !tail.is_empty() {
            if let Err(error) = fs::write(
                root().join(format!("{}.runner.log", self.id)), tail.as_bytes()
            ) {
                tracing::warn!(%error, session_id=%self.id, "无法保存兼容运行器输出");
            }
        }
        self.finish(result)
    }

    pub fn finish(mut self, result: Result<u32, String>) -> Self {
        self.ended_at = Some(Utc::now());
        match result {
            Ok(code) => {
                self.exit_code = Some(code);
                self.kind = classify_exit(self.platform.as_str(), code);
                self.summary = exit_description(self.kind, code);
                // The native Wine/Proton/UMU command can exit zero without
                // proving that the Windows Minecraft guest exited cleanly.
                if self.compatibility_prefix.is_some() && code == 0 {
                    self.summary =
                        "Linux 兼容运行器已结束（状态码 0）；未独立确认 Minecraft 客户端的退出状态"
                            .to_string();
                }
            }
            Err(error) => {
                self.kind = ExitKind::Unknown;
                let role = if self.compatibility_prefix.is_some() { "兼容运行器" } else { "游戏进程" };
                self.summary = format!("无法读取{role}的退出状态：{error}");
            }
        }
        if let Some(signal) = self.exit_signal {
            self.kind = classify_linux_runner_signal(signal);
            self.summary = if self.kind == ExitKind::RunnerFailure {
                format!("Linux 兼容运行器收到致命信号 {signal}，运行器可能发生故障；不能据此确认 Minecraft 本体崩溃")
            } else {
                format!("Linux 兼容运行器收到终止信号 {signal}；无法区分用户关闭、外部停止与系统终止")
            };
        }
        if let Some(fault) = self.compatibility_fault {
            match fault {
                CompatibilityFault::WineUnhandledException => {
                    // Wine errors can originate from auxiliary processes. Never
                    // classify a successful runner as a Minecraft crash.
                    if self.exit_signal.is_none() && self.exit_code == Some(0) {
                        self.kind = ExitKind::Unknown;
                        self.summary = "兼容运行器已成功退出，但日志曾出现未处理异常；尚未确认异常进程及 Minecraft 的退出状态".to_string();
                    } else if self.exit_signal.is_none()
                        && self.kind == ExitKind::RunnerFailure
                    {
                        self.summary = "兼容运行器非零退出且日志出现未处理异常；尚不能确认 Minecraft 子进程崩溃".to_string();
                    }
                }
                CompatibilityFault::WineDependencyFailure => {
                    // Wine can log optional DLL failures even during a healthy
                    // session. Do not elevate a zero-exit runner to a crash.
                    if self.early_exit
                        && self.kind == ExitKind::RunnerFailure
                        && self.exit_signal.is_none()
                    {
                        self.summary = "兼容运行器启动期非零退出，并报告依赖库或未实现函数错误；尚不能确认具体责任组件".to_string();
                    }
                }
                CompatibilityFault::RuntimeFailure => {
                    if self.kind == ExitKind::RunnerFailure && self.exit_signal.is_none() {
                        self.summary = "Proton/UMU/Wine 运行器报告运行环境错误，尚未确认 Minecraft 子进程的退出原因".to_string();
                    }
                }
            }
        }
        if self.early_exit && self.kind == ExitKind::Normal {
            self.kind = ExitKind::Unknown;
            self.summary = "兼容运行器在启动检测期退出（状态码 0），无法确认游戏已启动".to_string();
        }
        if let Err(error) = save(&self) {
            tracing::warn!(%error, session_id = %self.id, "无法保存游戏退出记录");
        }
        // Preserve task-specific launch lines before the launch task is evicted
        // or latest.log is rotated. This is local-only, never sent automatically.
        let lines = crate::tasks::task_manager::task_logs(&self.task_id);
        if !lines.is_empty() {
            let contents = lines.iter().map(|line| line.as_ref()).collect::<Vec<_>>().join("\n");
            let path = root().join(format!("{}.task.log", self.id));
            if let Err(error) = fs::write(path, log_privacy::redact_log_text(&contents).as_bytes()) {
                tracing::warn!(%error, session_id = %self.id, "无法保存游戏启动任务日志");
            }
        }
        // Freeze evidence only for abnormal sessions. Normal play should not
        // create unnecessary raw log copies or increase persistent disk usage.
        let needs_evidence = self.kind.is_abnormal() || self.early_exit;
        let may_need_late_wer = self.kind == ExitKind::Unknown
            && matches!(self.platform.as_str(), "gdk" | "uwp" | "win32")
            && self.exit_code.is_some_and(|code|
                code != 0 && code != WINDOWS_CONTROL_C_EXIT
            );
        if needs_evidence || may_need_late_wer {
            // Preserve launch-scoped logs before a delayed WER confirmation.
            // Do not create large snapshots for ordinary control-event exits.
            snapshot_text_evidence(&self);
        }
        if needs_evidence || may_need_late_wer {
            // Keep precise, searchable findings in manual history even when
            // a nonzero exit status is insufficient for an automatic popup.
            let (findings, evidence) = analyze_snapshot(&self);
            self.findings = findings;
            self.forensics = evidence;
            if let Err(error) = save(&self) {
                tracing::warn!(%error, session_id=%self.id, "无法保存游戏崩溃自动分析");
            }
        }
        // Delayed Proton crash reporters can write *after* the runner exits.
        // Preserve abnormal sessions' private logs/dumps until the user exports
        // them; only normal sessions may discard transient logging now.
        if self.kind == ExitKind::Normal && !self.early_exit {
            if let Some(logs) = self.compatibility_logs.as_ref()
            && logs.parent() == Some(root().join("compat-logs").as_path())
            && logs.file_name().and_then(|name| name.to_str())
                .is_some_and(|name| Uuid::parse_str(name).is_ok())
        {
            // Proton crash-report directories may contain minidumps, which
            // cannot be safely text-redacted. Keep bounded dumps available
            // for explicit opt-in export; delete ordinary verbose logs once
            // frozen so they do not accumulate after normal play.
            let contains_dump = fs::read_dir(logs.join("crash-reports"))
                .ok().is_some_and(|entries| {
                    entries.flatten().take(128).any(|entry| {
                        let path = entry.path();
                        path.extension().and_then(|ext| ext.to_str()).is_some_and(
                            |ext| ext.eq_ignore_ascii_case("dmp")
                                || ext.eq_ignore_ascii_case("mdmp")
                        ) && fs::symlink_metadata(&path).is_ok_and(
                            |meta| meta.file_type().is_file() && meta.len() <= MAX_DUMP_BYTES
                        )
                    })
                });
            if !contains_dump {
                if let Err(error) = fs::remove_dir_all(logs)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(%error, session_id=%self.id, "清理临时 Proton 日志失败");
                }
            }
        }
        }
        tracing::info!(
            session_id = %self.id,
            pid = self.pid,
            exit_code = ?self.exit_code,
            kind = ?self.kind,
            "游戏会话结束"
        );
        if let Ok(mut active) = sessions().lock() { active.remove(&self.id); }
        // Windows may report a matching WER exception shortly after the
        // process exits. Do not show a premature "unclassified" crash popup
        // before that evidence has been checked by the launch monitor.
        // Normal/unknown exits still publish to drive launcher visibility.
        if !cfg!(target_os = "windows")
            || !wer_correlation_required(&self)
        {
            let _ = event_bus().send(self.clone());
        }
        #[cfg(target_os = "linux")]
        if self.compatibility_logs.is_some()
            && (self.kind.is_abnormal() || self.early_exit)
        {
            let id = self.id.clone();
            if let Err(error) = crate::tasks::runtime::spawn_io(async move {
                // One bounded rescan, never polling on the UI/render thread.
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                match crate::tasks::runtime::blocking::run_io(move || {
                    refresh_late_compatibility_dumps(&id)
                }).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) | Err(error) =>
                        tracing::warn!(%error, "Proton 延迟崩溃证据复查失败"),
                }
            }) {
                tracing::warn!(%error, "无法安排 Proton 延迟崩溃证据复查");
            }
        }
        self
    }
}

/// Windows Error Reporting data accepted only after a PID + timestamp match.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WerFault {
    pub event_at: DateTime<Utc>,
    pub module: String,
    pub exception_code: String,
}

#[cfg(target_os = "windows")]
fn match_application_error(xml: &str, report: &GameSessionReport) -> Option<WerFault> {
    use regex::Regex;
    let events = Regex::new(r"(?s)<Event(?:\s|>).*?</Event>").ok()?;
    let data = |block: &str, key: &str| -> Option<String> {
        let regex = Regex::new(&format!(r#"<Data Name="{}">([^<]*)</Data>"#, regex::escape(key))).ok()?;
        regex.captures(block).map(|c| c[1].to_string())
    };
    let event_time = Regex::new(r#"TimeCreated[^>]*SystemTime="([^"]+)""#).ok()?;
    let event_id = Regex::new(r"<EventID(?:\s[^>]*)?>1000</EventID>").ok()?;
    for found in events.find_iter(xml) {
        let block = found.as_str();
        if !event_id.is_match(block) { continue; }
        let Some(pid_text) = data(block, "ProcessId") else { continue };
        let actual_pid = if pid_text.starts_with("0x") || pid_text.starts_with("0X") {
            u32::from_str_radix(&pid_text[2..], 16).ok()
        } else {
            pid_text.parse::<u32>().ok()
        };
        let Some(actual_pid) = actual_pid else { continue };
        if actual_pid != report.pid { continue; }
        // All WER confirmations must match the exact process generation.
        // A PID alone is insufficient even for suspected (not only recovered) sessions.
        let (Some(expected), Some(app_start)) =
            (report.process_created_at, data(block, "AppStartTime")) else {
            continue;
        };
        let parsed = if app_start.starts_with("0x") || app_start.starts_with("0X") {
            u64::from_str_radix(&app_start[2..], 16).ok()
        } else {
            app_start.parse::<u64>().ok()
        };
        if parsed != Some(expected) { continue; }
        let app_name = data(block, "AppName").unwrap_or_default().to_ascii_lowercase();
        if !matches!(app_name.rsplit(['\\', '/']).next(),
            Some("minecraft.windows.exe" | "minecraftpreview.exe"))
        {
            continue;
        }
        let Some(timestamp) = event_time.captures(block)
            .and_then(|c| DateTime::parse_from_rfc3339(&c[1]).ok())
            .map(|value| value.with_timezone(&Utc)) else {
                continue;
            };
        if timestamp < report.started_at - chrono::Duration::seconds(30) { continue; }
        if report.ended_at.is_some_and(|end| timestamp > end + chrono::Duration::seconds(120)) {
            continue;
        }
        return Some(WerFault {
            event_at: timestamp,
            module: data(block, "ModuleName").unwrap_or_else(|| "unknown".to_string()),
            exception_code: data(block, "ExceptionCode").unwrap_or_else(|| "unknown".to_string()),
        });
    }
    None
}

#[cfg(any(windows, test))]
fn strict_native_crash_candidate(report: &GameSessionReport) -> Option<(u32, u32, DateTime<Utc>)> {
    // Unknown application-defined exits, ordinary exits, and compatibility
    // runners cannot be promoted by a guest/debugger report.
    let code = report.exit_code?;
    if !wer_correlation_required(report) || report.wer_fault.is_some()
        || report.pid == 0 || report.exit_signal.is_some()
        || report.compatibility_prefix.is_some() || report.compatibility_logs.is_some()
        || report.compatibility_fault.is_some()
        || classify_exit(&report.platform, code) != ExitKind::SuspectedCrash
    { return None; }
    const FILETIME_EPOCH: u64 = 116_444_736_000_000_000;
    let created_unix = u32::try_from(
        report.process_created_at?.checked_sub(FILETIME_EPOCH)? / 10_000_000
    ).ok()?;
    let ended = report.ended_at?;
    if created_unix == 0 || ended < report.started_at
        || i64::from(created_unix) > ended.timestamp()
    { return None; }
    Some((code, created_unix, ended))
}

#[cfg(any(windows, test))]
fn plain_local_file(path: &Path, max: u64) -> Option<(fs::File, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > max { return None; }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return None; } // reparse point
    }
    let file = fs::File::open(path).ok()?;
    let actual = file.metadata().ok()?;
    if !actual.is_file() || actual.len() != meta.len() { return None; }
    Some((file, actual.len()))
}

#[cfg(any(windows, test))]
fn read_complete_evidence(path: &Path) -> Option<Vec<u8>> {
    let (file, size) = plain_local_file(path, MAX_TEXT_BYTES)?;
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(size + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == size).then_some(bytes)
}

#[cfg(any(windows, test))]
fn correlated_debugger_dump(
    report: &GameSessionReport,
    frozen: &[(String, PathBuf)],
    dumps: &[PathBuf],
) -> Option<forensics::DebuggerCrash> {
    let (code, created_unix, ended) = strict_native_crash_candidate(report)?;
    // Only an already-frozen provider JSON from this session may be used.
    // The manifest stores numbered aliases, not original absolute paths.
    let mut exact_frozen = Vec::new();
    for (name, path) in frozen.iter().take(64) {
        if !name.strip_prefix("logs/mod-provider-").and_then(|n| n.strip_suffix(".json"))
            .is_some_and(|n| n.len() == 2 && n.bytes().all(|b| b.is_ascii_digit()))
        { continue; }
        let Some(bytes) = read_complete_evidence(path) else { continue; };
        let Some(metadata) = forensics::parse_debugger_crash_json(&bytes) else { continue; };
        if metadata.pid == report.pid && metadata.code == code
            && metadata.at >= report.started_at && metadata.at <= ended
        {
            // Bound aggregate memory even if every candidate is a huge JSON.
            if exact_frozen.len() == 4 { return None; }
            exact_frozen.push((metadata, bytes));
        }
    }
    if exact_frozen.is_empty() { return None; }
    for dump in dumps.iter().take(4) {
        // The companion JSON is always a sibling of an already-correlated
        // BLoader dump in a known crash-report directory, never a path
        // supplied by any JSON field.
        if !dump.parent().is_some_and(|parent|
            parent == report.game_directory.join("logs/crash-reports")
            || parent == report.game_directory.join("Minecraft Bedrock/logs/crash-reports"))
        { continue; }
        let Some(original) = read_complete_evidence(&dump.with_extension("json")) else { continue; };
        let Some((metadata, _)) = exact_frozen.iter().find(|(_, bytes)| *bytes == original) else { continue; };
        if dump.file_name().and_then(|name| name.to_str()) != Some(metadata.dump_basename.as_str()) {
            continue;
        }
        let Some((mut file, size)) = plain_local_file(dump, MAX_DUMP_BYTES) else { continue; };
        let Some(evidence) = forensics::parse_confirmable_dump(&mut file, size) else { continue; };
        let stamp = i64::from(evidence.at_unix);
        // The MINIDUMP header has whole-second precision. Match the session
        // interval at that resolution and require capture close to the JSON
        // event (a bounded 30-second allowance for writing a large dump).
        if evidence.pid != report.pid || evidence.created_unix != created_unix
            || evidence.code != code || evidence.thread != metadata.thread
            || evidence.address != metadata.address || !evidence.module.eq_ignore_ascii_case(&metadata.module)
            || stamp < report.started_at.timestamp() || stamp > ended.timestamp()
            || stamp.abs_diff(metadata.at.timestamp()) > 30
        { continue; }
        // Ensure the same complete JSON and file length survived the read.
        if !file.metadata().is_ok_and(|meta| meta.len() == size)
            || read_complete_evidence(&dump.with_extension("json")).as_deref() != Some(original.as_slice())
        { continue; }
        return Some(forensics::DebuggerCrash {
            pid: metadata.pid, thread: metadata.thread, code, address: metadata.address,
            at: metadata.at, module: metadata.module.clone(), dump_basename: metadata.dump_basename.clone(),
        });
    }
    None
}

#[cfg(windows)]
fn confirm_after_failed_wer(mut report: GameSessionReport) -> Option<GameSessionReport> {
    strict_native_crash_candidate(&report)?;
    let fault = correlated_debugger_dump(&report, &frozen_text_files(&report), &dump_candidates(&report))?;
    report.kind = ExitKind::ConfirmedCrash;
    report.summary = format!(
        "BLoader 外部调试器与同一会话的小型转储确认 Minecraft 发生崩溃：0x{:08X}（故障模块 {}）",
        fault.code, fault.module,
    );
    let (findings, evidence) = analyze_snapshot(&report);
    report.findings = findings;
    report.forensics = evidence;
    Some(report)
}

/// Query a bounded number of Application Error records without changing Windows
/// registry settings. A missing/inaccessible event log is not a fatal error.
#[cfg(target_os = "windows")]
pub async fn enrich_windows_wer(mut report: GameSessionReport) -> GameSessionReport {
    if report.kind != ExitKind::SuspectedCrash && report.kind != ExitKind::Unknown {
        return report;
    }
    // WER often writes Event 1000 after the crashed process has exited.
    // Bounded retries avoid permanently missing a late event without polling at
    // frame rate. Every probe is outside the GPUI thread.
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        let mut command = tokio::process::Command::new("wevtutil.exe");
        command.args([
            "qe", "Application",
            "/q:*[System[(EventID=1000)]]",
            "/c:64", "/rd:true", "/f:xml",
        ]).kill_on_drop(true);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5), command.output()
        ).await;
        if let Ok(Ok(output)) = result
            && output.status.success()
            && let Some(wer) = match_application_error(
                &String::from_utf8_lossy(&output.stdout), &report
            )
        {
            report.kind = ExitKind::ConfirmedCrash;
            report.summary = format!(
                "Windows 确认 Minecraft 发生崩溃：{}（故障模块 {}）",
                wer.exception_code, wer.module
            );
            report.wer_fault = Some(wer);
            let (findings, evidence) = analyze_snapshot(&report);
            report.findings = findings;
            report.forensics = evidence;
            if let Err(error) = save(&report) {
                tracing::warn!(%error, session_id = %report.id, "无法保存 Windows WER 证据");
            }
            // Respect an acknowledgement that may have happened while WER
            // was being written. Never reopen dismissed reports.
            if let Ok(saved) = read_report(&report.id) {
                report.acknowledged = saved.acknowledged;
            }
            if !report.acknowledged {
                let _ = event_bus().send(report.clone());
            }
            break;
        }
    }
    if report.wer_fault.is_none() && strict_native_crash_candidate(&report).is_some() {
        let candidate = report.clone();
        if let Ok(Some(mut confirmed)) = crate::tasks::runtime::blocking::run_io(move ||
            confirm_after_failed_wer(candidate)
        ).await {
            if let Err(error) = save(&confirmed) {
                tracing::warn!(%error, session_id = %confirmed.id, "无法保存外部调试器崩溃证据");
            }
            if let Ok(saved) = read_report(&confirmed.id) {
                // A concurrently confirmed WER result always has priority;
                // acknowledgements must survive either kind of confirmation.
                confirmed.acknowledged |= saved.acknowledged;
                if saved.kind == ExitKind::ConfirmedCrash {
                    confirmed = saved;
                }
            }
            if !confirmed.acknowledged {
                let _ = event_bus().send(confirmed.clone());
            }
            report = confirmed;
        }
    }
    report
}

/// The native runner's signal says nothing about the Windows guest's PID.
fn classify_linux_runner_signal(signal: i32) -> ExitKind {
    // Linux SIGILL, SIGTRAP, SIGABRT, SIGBUS, SIGFPE, SIGSEGV.
    // SIGINT, SIGTERM, SIGHUP and SIGKILL may be user or host initiated.
    if matches!(signal, 4 | 5 | 6 | 7 | 8 | 11) {
        ExitKind::RunnerFailure
    } else {
        ExitKind::Unknown
    }
}

/// True for native Windows suspects whose preliminary diagnosis is still
/// waiting for independent WER correlation.
fn wer_correlation_required(report: &GameSessionReport) -> bool {
    matches!(report.kind, ExitKind::SuspectedCrash | ExitKind::Unknown)
        && matches!(report.platform.as_str(), "gdk" | "uwp" | "win32")
        && report.exit_code.is_some_and(|code|
            code != 0 && code != WINDOWS_CONTROL_C_EXIT
        )
}

/// Publish a final *suspected* incident after bounded WER lookup fails.
/// WER-confirmed incidents are published by enrich_windows_wer itself.
#[cfg(target_os = "windows")]
pub fn publish_unconfirmed_windows_exit(report: &GameSessionReport) {
    if !wer_correlation_required(report) {
        return;
    }
    // Respect an acknowledgement if another UI path dismissed the report.
    if read_report(&report.id).is_ok_and(|stored| stored.acknowledged || stored.kind == ExitKind::ConfirmedCrash) {
        return;
    }
    let _ = event_bus().send(report.clone());
}

pub fn classify_exit(platform: &str, code: u32) -> ExitKind {
    if code == 0 {
        return ExitKind::Normal;
    }
    if matches!(platform, "proton" | "wine" | "umu") {
        // A shell runner often returns 128 + signal instead of a signal status.
        // This still does not identify an actual Minecraft guest crash.
        return if matches!(code, 129 | 130 | 131 | 137 | 143) {
            ExitKind::Unknown
        } else {
            ExitKind::RunnerFailure
        };
    }
    if !matches!(platform, "gdk" | "uwp" | "win32") || code == WINDOWS_CONTROL_C_EXIT {
        return ExitKind::Unknown;
    }
    // Only well-known Windows failure/exception statuses provide enough
    // evidence to show a *suspected* native incident. An application-defined
    // nonzero exit (such as 1) must not automatically become a game crash.
    if matches!(code,
        0xC0000005 | // STATUS_ACCESS_VIOLATION
        0xC000007B | // STATUS_INVALID_IMAGE_FORMAT
        0xC0000139 | // STATUS_ENTRYPOINT_NOT_FOUND
        0xC0000374 | // STATUS_HEAP_CORRUPTION
        0xE06D7363 | // MSVC C++ exception, only suspected without WER
        0xC0000006 | // STATUS_IN_PAGE_ERROR
        0xC0000017 | // STATUS_NO_MEMORY
        0xC000001D | // STATUS_ILLEGAL_INSTRUCTION
        0xC0000094 | // STATUS_INTEGER_DIVIDE_BY_ZERO
        0xC0000096 | // STATUS_PRIVILEGED_INSTRUCTION
        0xC00000FD | // STATUS_STACK_OVERFLOW
        0xC0000135 | // STATUS_DLL_NOT_FOUND
        0xC0000142 | // STATUS_DLL_INIT_FAILED
        0xC0000409   // STATUS_STACK_BUFFER_OVERRUN / fast fail
    ) {
        ExitKind::SuspectedCrash
    } else {
        // WER can still confirm a genuine exception with a matched process
        // generation. Unknown outcomes are recorded, not auto-popuped.
        ExitKind::Unknown
    }
}

pub fn exit_description(kind: ExitKind, code: u32) -> String {
    match kind {
        ExitKind::Normal => "游戏已正常退出".to_string(),
        ExitKind::Unknown if code == WINDOWS_CONTROL_C_EXIT =>
            "Windows 控制事件结束了游戏会话（0xC000013A）；无法仅凭该状态判断游戏崩溃，需以独立故障证据确认".to_string(),
        ExitKind::Unknown => format!(
            "退出状态 0x{code:08X} 无法单独证明 Minecraft 崩溃；会话已记录，可结合独立证据检查"
        ),
        ExitKind::RunnerFailure => format!("兼容运行器异常退出（状态码 0x{code:08X}）；尚不能确认游戏崩溃"),
        _ => {
            let detail = match code {
                0xC0000005 => "访问冲突",
                0xC0000006 => "内存页 I/O 错误",
                0xC0000017 => "内存分配不足",
                0xC000007B => "程序或 DLL 映像格式无效",
                0xC0000094 => "整数除零",
                0xC0000139 => "DLL 入口点未找到",
                0xC0000142 => "DLL 初始化失败",
                0xC0000374 => "堆内存损坏",
                0xE06D7363 => "C++ 异常",
                0xC000001D => "非法指令",
                0xC00000FD => "栈溢出",
                0xC0000409 => "快速失败或栈缓冲区检查失败",
                0xC0000135 => "缺少运行库或依赖组件",
                _ => "未识别的异常退出状态",
            };
            format!("游戏意外退出（0x{code:08X}，{detail}）；需要结合崩溃日志确认原因")
        }
    }
}

pub fn read_report(id: &str) -> Result<GameSessionReport, String> {
    let bytes = fs::read(report_path(id)?).map_err(|error| error.to_string())?;
    decode_report(&bytes)
}

fn decode_report(bytes: &[u8]) -> Result<GameSessionReport, String> {
    let report: GameSessionReport =
        serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    if report.schema_version != GAME_DIAGNOSTICS_SCHEMA {
        return Err(format!(
            "不支持的开发诊断格式 {}（当前为 {}）",
            report.schema_version, GAME_DIAGNOSTICS_SCHEMA
        ));
    }
    Ok(report)
}

/// Reconcile sessions left as Running when a previous launcher instance ended
/// unexpectedly. This never calls a missing process a "game crash": only WER
/// evidence can later promote it from Unknown to ConfirmedCrash.
pub fn recover_interrupted_sessions() -> Vec<GameSessionReport> {
    let Ok(entries) = fs::read_dir(root()) else { return Vec::new() };
    let mut pending = Vec::new();
    for entry in entries.flatten().take(256) {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else { continue };
        let Ok(mut report) = decode_report(&bytes) else { continue };
        if report.kind != ExitKind::Running { continue }
        if sessions().lock().is_ok_and(|active| active.contains(&report.id)) {
            continue;
        }
        #[cfg(target_os = "windows")]
        {
            let running = match (report.process_created_at, process_creation_filetime(report.pid)) {
                (Some(expected), Some(actual)) => expected == actual,
                // Without original creation time, do not claim a live process
                // is another one just because its PID has been recycled.
                (None, Some(_)) => true,
                _ => false,
            };
            if running { continue; }
        }
        #[cfg(target_os = "linux")]
        {
            let observed = process_creation_ticks(report.pid);
            if observed.is_some()
                && (report.process_created_at.is_none()
                    || observed == report.process_created_at)
            {
                continue;
            }
        }
        report.ended_at = Some(Utc::now()); // Reconciliation time, NOT observed exit time.
        report.kind = ExitKind::Unknown;
        report.summary =
            "上次启动器在游戏会话结束前关闭，无法确认游戏是正常退出还是崩溃；需要系统事件证据".to_string();
        if let Err(error) = save(&report) {
            tracing::warn!(%error, session_id=%report.id, "无法恢复中断的游戏会话");
        }
        pending.push(report);
    }
    pending
}

pub fn recent_reports(limit: usize, unacknowledged_only: bool) -> Vec<GameSessionReport> {
    let Ok(entries) = fs::read_dir(root()) else { return Vec::new() };
    let mut reports = entries.flatten().filter_map(|entry| {
        if entry.path().extension().is_none_or(|ext| ext != "json") { return None; }
        let bytes = fs::read(entry.path()).ok()?;
        let report = decode_report(&bytes).ok()?;
        // Unknown sessions remain inspectable in history but must not
        // trigger an automatic game-crash popup without supporting evidence.
        // Suppress any pre-fix false-positive report for this control status.
        // Confirmed PID-matched WER faults still take priority.
        if unacknowledged_only
            && matches!(report.platform.as_str(), "gdk" | "uwp" | "win32")
            && report.exit_code == Some(WINDOWS_CONTROL_C_EXIT)
            && report.wer_fault.is_none()
        {
            return None;
        }
        if !(report.kind.is_abnormal() || (!unacknowledged_only && report.kind == ExitKind::Unknown))
            || (unacknowledged_only && report.acknowledged)
        {
            return None;
        }
        Some(report)
    }).collect::<Vec<_>>();
    reports.sort_unstable_by(|a, b| b.started_at.cmp(&a.started_at));
    reports.truncate(limit);
    reports
}

pub fn acknowledge(id: &str) -> Result<(), String> {
    let _guard = REPORT_WRITE_LOCK.lock().map_err(|e| e.to_string())?;
    let mut report = read_report(id)?;
    report.acknowledged = true;
    save_locked(&report)
}

/// Capture log lengths BEFORE spawning the game or runner. Capturing after
/// obtaining PID discards startup failures already written to the logs.
/// Only fixed known paths are inspected: no recursive mod/world directory IO.
pub fn capture_log_offsets(game_dir: &Path) -> HashMap<String, u64> {
    let mut offsets = HashMap::new();
    for (name, path) in [
        ("logs/game.log", game_dir.join("logs/latest.log")),
        ("logs/levilamina.log", game_dir.join("logs/LeviLamina.log")),
        ("logs/bloader.log", game_dir.join("logs/BLoader.log")),
        ("logs/preloader.log", game_dir.join("logs/PreLoader.log")),
        ("logs/loader-latest.log", game_dir.join("LeviLamina/logs/latest.log")),
        ("logs/bloader-latest.log", game_dir.join("BLoader/logs/latest.log")),
        // BLoader's real owned log: src/platform/logging/backend.rs writes
        // logs/bloader/latest.log, truncating it at each native startup.
        ("logs/bloader-runtime.log", game_dir.join("logs/bloader/latest.log")),
        ("logs/redirected-bloader-runtime.log",
            game_dir.join("Minecraft Bedrock/logs/bloader/latest.log")),
        ("logs/redirected-preloader.log", game_dir.join("Minecraft Bedrock/logs/PreLoader.log")),
        ("logs/redirected-game.log", game_dir.join("Minecraft Bedrock/logs/latest.log")),
        ("logs/redirected-levilamina.log", game_dir.join("Minecraft Bedrock/logs/LeviLamina.log")),
        ("logs/redirected-bloader.log", game_dir.join("Minecraft Bedrock/logs/BLoader.log")),
    ] {
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_file()
        {
            offsets.insert(name.to_string(), meta.len());
            if matches!(name, "logs/bloader-runtime.log" | "logs/redirected-bloader-runtime.log")
                && let Some(timestamp) = meta.modified().ok()
                    .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
            {
                offsets.insert(format!("{name}@mtime_ns"), timestamp);
            }
        }
    }
    offsets
}

/// Reads only appended text for a preexisting log. If the file was rotated
/// and became shorter, treat it as a new file; a same-length rewrite cannot
/// be attributed safely and is conservatively ignored.
fn tail_after_baseline(path: &Path, baseline: u64, max: u64) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() { return None; }
    let mut file = fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size == baseline { return None; }
    let start = if size < baseline { size.saturating_sub(max) }
        else { baseline.max(size.saturating_sub(max)) };
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() { return None; }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn tail_bytes(path: &Path, max: u64) -> Option<String> {
    // Never follow symlinks from a mod-controlled log directory into private files.
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size > max {
        use std::io::{Seek, SeekFrom};
        file.seek(SeekFrom::Start(size - max)).ok()?;
    }
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Bounded evidence provider discovery; never traverse world saves or resource packs.
fn text_files(report: &GameSessionReport) -> Vec<(String, PathBuf)> {
    let mut files = vec![
        // Global latest.log may already belong to another Minecraft session.
        // Export only the launch task snapshot tied to this report ID.
        ("logs/launch-task.log".to_string(), root().join(format!("{}.task.log", report.id))),
        ("logs/game.log".to_string(), report.game_directory.join("logs/latest.log")),
        ("logs/compatibility-runner.log".to_string(),
            root().join(format!("{}.runner.log", report.id))),
        ("logs/levilamina.log".to_string(), report.game_directory.join("logs/LeviLamina.log")),
        ("logs/bloader.log".to_string(), report.game_directory.join("logs/BLoader.log")),
        ("logs/preloader.log".to_string(), report.game_directory.join("logs/PreLoader.log")),
        ("logs/loader-latest.log".to_string(),
            report.game_directory.join("LeviLamina/logs/latest.log")),
        ("logs/bloader-latest.log".to_string(),
            report.game_directory.join("BLoader/logs/latest.log")),
        ("logs/bloader-runtime.log".to_string(),
            report.game_directory.join("logs/bloader/latest.log")),
        ("logs/redirected-bloader-runtime.log".to_string(),
            report.game_directory.join("Minecraft Bedrock/logs/bloader/latest.log")),
        ("logs/redirected-preloader.log".to_string(),
            report.game_directory.join("Minecraft Bedrock/logs/PreLoader.log")),
        // BLoader redirects instance data under the package's Minecraft Bedrock
        // directory. Ordinary latest.log was previously excluded by directory
        // discovery because its name contains neither "crash" nor "bloader".
        ("logs/redirected-game.log".to_string(),
            report.game_directory.join("Minecraft Bedrock/logs/latest.log")),
        ("logs/redirected-levilamina.log".to_string(),
            report.game_directory.join("Minecraft Bedrock/logs/LeviLamina.log")),
        ("logs/redirected-bloader.log".to_string(),
            report.game_directory.join("Minecraft Bedrock/logs/BLoader.log")),
    ];
    let directories = [
        // Prioritize BLoader's per-crash JSON over rotating general logs so
        // a busy mod directory cannot consume the bounded evidence budget.
        report.game_directory.join("logs/crash-reports"),
        report.game_directory.join("Minecraft Bedrock/logs/crash-reports"),
        report.game_directory.join("logs"),
        report.game_directory.join("logs/mods"),
        report.game_directory.join("Minecraft Bedrock/logs/mods"),
        report.game_directory.join("PreLoader/logs"),
        report.game_directory.join("logs/bloader"),
        report.game_directory.join("crash-logs"),
        report.game_directory.join("logs/crash"),
        report.game_directory.join("LeviLamina/logs"),
        report.game_directory.join("Minecraft Bedrock/logs"),
        report.game_directory.join("Minecraft Bedrock/CrashLogs"),
        report.game_directory.join("BLoader/logs"),
        report.compatibility_logs.clone().unwrap_or_default(),
        report.compatibility_logs.as_ref()
            .map(|logs| logs.join("crash-reports")).unwrap_or_default(),
    ];
    let mut number = 0usize;
    #[cfg(target_os = "linux")]
    let mut directories = directories.to_vec();
    #[cfg(not(target_os = "linux"))]
    let directories = directories;
    #[cfg(target_os = "linux")]
    if let Some(prefix) = &report.compatibility_prefix {
        if let Ok(users) = fs::read_dir(prefix.join("drive_c/users")) {
            for user in users.take(16).flatten() {
                let profile = user.path();
                if !fs::symlink_metadata(&profile)
                    .is_ok_and(|meta| meta.file_type().is_dir())
                {
                    continue;
                }
                directories.push(profile.join("AppData/Local/CrashDumps"));
                directories.push(profile.join("AppData/Local/Microsoft/Windows/WER"));
                directories.push(profile.join("Temp"));
            }
        }
    }
    for dir in directories {
        if !fs::symlink_metadata(&dir)
            .is_ok_and(|meta| meta.file_type().is_dir())
        {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut entries = entries.flatten().take(128).collect::<Vec<_>>();
        // Newest evidence first. DirEntry order is otherwise filesystem
        // dependent and could hide a current crash behind dozens of old logs.
        entries.sort_by_key(|entry| std::cmp::Reverse(
            fs::symlink_metadata(entry.path()).ok()
                .and_then(|meta| meta.modified().ok())
        ));
        for entry in entries {
            if number >= 48 { return files; }
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else { continue };
            if !matches!(ext.to_ascii_lowercase().as_str(), "log" | "txt" | "json") { continue }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue };
            let name = name.to_ascii_lowercase();
            // BLoader writes per-mod output into logs/mods/<mod>-<id>.log.
            // Its scope/owner is retained in the log itself, but this shared
            // directory must never be treated as session-private evidence.
            let is_mod_log_dir = dir.file_name().is_some_and(|v| v == "mods")
                && dir.parent().is_some_and(|parent| parent.ends_with("logs"));
            if !is_mod_log_dir
                && report.compatibility_logs.as_ref() != Some(&dir)
                && report.compatibility_logs.as_ref().is_none_or(|logs| dir != logs.join("crash-reports"))
                && !name.contains("crash")
                && !name.contains("levilamina")
                && !name.contains("bloader")
                && !name.contains("preloader")
                && !name.contains("liteloader")
                && !name.contains("first-chance")
                && !name.starts_with("trace_")
            {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if !meta.file_type().is_file() { continue }
            let Some(modified) = meta.modified().ok().map(DateTime::<Utc>::from) else { continue };
            if modified < report.started_at - chrono::Duration::minutes(5) { continue; }
            if report.ended_at.is_some_and(|end| modified > end + chrono::Duration::minutes(10)) {
                continue;
            }
            let compatibility_source = report.compatibility_logs.as_ref()
                .is_some_and(|root| dir.starts_with(root))
                || report.compatibility_prefix.as_ref()
                    .is_some_and(|prefix| dir.starts_with(prefix));
            let category = if compatibility_source {
                "runner"
            } else if is_mod_log_dir {
                "mod-owned"
            } else {
                "mod"
            };
            files.push((format!("logs/{category}-provider-{number:02}.{ext}"), path));
            number += 1;
        }
    }
    files
}

fn evidence_dir(report: &GameSessionReport) -> PathBuf {
    root().join(format!("{}-evidence", report.id))
}

/// Snapshot only bounded, redacted text during the session's exit processing.
/// Never store absolute source paths in the exported evidence manifest.
fn snapshot_text_evidence(report: &GameSessionReport) {
    let directory = evidence_dir(report);
    // Retain the original bounded evidence locally. Redaction is performed
    // when exporting; an already-redacted snapshot could never provide a
    // truthful "raw text" option later. No network upload is performed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::create_dir_all(&directory).is_ok() {
            let _ = fs::set_permissions(&directory, fs::Permissions::from_mode(0o700));
        }
    }
    let mut included = Vec::<String>::new();
    for (name, path) in text_files(report) {
        if name != "logs/launch-task.log" {
            let Some(modified) = fs::symlink_metadata(&path).ok()
                .and_then(|meta| meta.modified().ok())
                .map(DateTime::<Utc>::from) else { continue };
            if modified < report.started_at - chrono::Duration::minutes(5)
                || report.ended_at.is_some_and(|end| {
                    modified > end + chrono::Duration::minutes(5)
                })
            {
                continue;
            }
        }
        let contents = if matches!(name.as_str(),
            "logs/bloader-runtime.log" | "logs/redirected-bloader-runtime.log"
        ) {
            // BLoader truncates this file at process start. Its new contents
            // may grow past the previous size before we snapshot the exit:
            // tail_after_baseline would silently omit the first error lines.
            // Compare prelaunch modification identity before taking the full
            // new-session tail; an untouched old log must never be reused.
            let before = report.log_offsets.get(&format!("{name}@mtime_ns")).copied();
            let current = fs::symlink_metadata(&path).ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|duration| u64::try_from(duration.as_nanos()).ok());
            if current.is_some() && current != before {
                tail_bytes(&path, MAX_TEXT_BYTES)
            } else {
                None
            }
        } else {
            match report.log_offsets.get(&name) {
                Some(baseline) => tail_after_baseline(&path, *baseline, MAX_TEXT_BYTES),
                None => tail_bytes(&path, MAX_TEXT_BYTES),
            }
        };
        let Some(contents) = contents else { continue };
        let target = directory.join(&name);
        if let Some(parent) = target.parent()
            && fs::create_dir_all(parent).is_err()
        {
            continue;
        }
        // The source is already bounded by MAX_TEXT_BYTES. The raw snapshot
        // stays in the application's local diagnostics store.
        if fs::write(&target, contents.as_bytes()).is_ok() {
            included.push(name);
        }
    }
    // The manifest is written last: a partial capture never falsely claims
    // that missing log entries were preserved.
    if let Ok(data) = serde_json::to_vec(&included) {
        let _ = fs::create_dir_all(&directory);
        if let Err(error) = fs::write(directory.join("manifest.json"), data) {
            tracing::warn!(%error, session_id=%report.id, "无法保存游戏诊断证据清单");
        }
    }
}

/// Evaluate only immutable, bounded per-session evidence on the I/O worker.
/// Stored findings contain stable reason identifiers and evidence origin only.
fn analyze_snapshot(
    report: &GameSessionReport,
) -> (Vec<CrashFinding>, forensics::ForensicSummary) {
    let mut sources = Vec::new();
    let mut total = 0usize;
    for (name, path) in frozen_text_files(report).into_iter().take(32) {
        if total >= 2 * 1024 * 1024 { break; }
        let remaining = 2 * 1024 * 1024 - total;
        if let Some(text) = tail_bytes(&path, (MAX_TEXT_BYTES as usize).min(remaining) as u64) {
            total += text.len();
            sources.push((name, text));
        }
    }
    let mut evidence = forensics::inspect_text(&sources);
    // BLoader owns logs/crash-reports/crash-{veh,seh}-*.json. Unlike
    // free-form loader lines these reports include a native process PID and
    // offset-aware timestamp. Use only precisely correlated metadata.
    for confirmed in forensics::inspect_bloader_crash_json(
        &sources,
        report.pid,
        report.started_at,
        report.ended_at,
        report.compatibility_prefix.is_none(),
    ) {
        if let Some(existing) = evidence.loader_issues.iter_mut().find(|issue|
            issue.loader == confirmed.loader
            && issue.kind == confirmed.kind
            && issue.exception_code == confirmed.exception_code
            && issue.module == confirmed.module
        ) {
            existing.session_private = confirmed.session_private;
            existing.phase = confirmed.phase;
        } else if evidence.loader_issues.len() < 12 {
            evidence.loader_issues.push(confirmed);
        }
    }
    evidence.minidumps = forensics::inspect_dumps(&dump_candidates(report));
    let findings = analysis::analyze(report, &sources, &evidence);
    (findings, evidence)
}

#[cfg(target_os = "linux")]
fn refresh_late_compatibility_dumps(id: &str) -> Result<(), String> {
    let mut report = read_report(id)?;
    if report.compatibility_logs.is_none()
        || (!report.kind.is_abnormal() && !report.early_exit)
    {
        return Ok(());
    }
    // Do not reread shared game/mod logs at a later time: a second instance
    // may have overwritten them. Analyze the immutable snapshot plus late DMPs.
    let (findings, evidence) = analyze_snapshot(&report);
    if evidence == report.forensics && findings == report.findings {
        return Ok(());
    }
    report.findings = findings;
    report.forensics = evidence;
    save(&report)?;
    let latest = read_report(id)?;
    if !latest.acknowledged {
        let _ = event_bus().send(latest);
    }
    Ok(())
}

fn frozen_text_files(report: &GameSessionReport) -> Vec<(String, PathBuf)> {
    let directory = evidence_dir(report);
    if let Ok(data) = fs::read(directory.join("manifest.json"))
        && let Ok(names) = serde_json::from_slice::<Vec<String>>(&data)
    {
        return names.into_iter().take(64).filter_map(|name| {
            let valid = name.starts_with("logs/")
                && !name.contains('\\')
                && name.split('/').all(|segment| {
                    !segment.is_empty() && segment != "." && segment != ".."
                });
            valid.then(|| {
                let path = directory.join(&name);
                (name, path)
            })
        }).collect();
    }
    // No migration/fallback for prior development snapshot formats.
    Vec::new()
}

/// A dump in a shared directory must carry the native game's exact PID.
fn dump_matches_session(report: &GameSessionReport, path: &Path) -> bool {
    if report.compatibility_logs.as_ref().is_some_and(|logs| {
        path.parent() == Some(logs.join("crash-reports").as_path())
    }) {
        // This crash-report directory was created specifically for one launch.
        return true;
    }
    if report.compatibility_prefix.is_some() {
        // A Wine runner PID is not the Windows guest PID. Shared-prefix
        // dumps cannot be correlated safely by timestamp alone.
        return false;
    }
    let is_bloader_crash_report = path.parent().is_some_and(|parent|
        parent == report.game_directory.join("logs/crash-reports")
        || parent == report.game_directory.join("Minecraft Bedrock/logs/crash-reports")
    );
    if is_bloader_crash_report {
        // BLoader names its crash-SEH dumps after an owner and timestamp, not
        // the game PID. Its sibling JSON has process_id, timestamp and phase.
        // Never accept an orphan dump or a first-chance (VEH) capture as an
        // unhandled game crash.
        let sibling = path.with_extension("json");
        let Some(size) = fs::symlink_metadata(&sibling).ok()
            .filter(|meta| meta.file_type().is_file() && meta.len() <= 1024 * 1024)
            .map(|meta| meta.len())
        else { return false; };
        let _ = size;
        let Ok(json) = fs::read_to_string(&sibling) else { return false; };
        return forensics::inspect_bloader_crash_json(
            &[("logs/bloader-crash.json".to_string(), json)],
            report.pid, report.started_at, report.ended_at, true,
        ).iter().any(|issue|
            matches!(
                issue.phase,
                Some(forensics::NativeExceptionPhase::Seh)
                    | Some(forensics::NativeExceptionPhase::Debugger)
            ));
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    let pid_suffix = format!(".{}.", report.pid);
    ["minecraft.windows.exe", "minecraftpreview.exe"].iter()
        .any(|exe| name.starts_with(&format!("{exe}{pid_suffix}")))
}

fn dump_candidates(report: &GameSessionReport) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut dirs = vec![
        report.game_directory.join("logs/crash-reports"),
        report.game_directory.join("Minecraft Bedrock/logs/crash-reports"),
        report.game_directory.clone(),
        report.game_directory.join("crash-logs"),
        report.game_directory.join("logs"),
        report.game_directory.join("LeviLamina/logs"),
    ];
    if let Some(logs) = &report.compatibility_logs {
        dirs.push(logs.join("crash-reports"));
    }
    #[cfg(target_os = "linux")]
    if let Some(prefix) = &report.compatibility_prefix {
        if let Ok(users) = fs::read_dir(prefix.join("drive_c/users")) {
            for user in users.take(16).flatten() {
                let profile = user.path();
                if !fs::symlink_metadata(&profile)
                    .is_ok_and(|meta| meta.file_type().is_dir())
                {
                    continue;
                }
                dirs.push(profile.join("AppData/Local/CrashDumps"));
                dirs.push(profile.join("Local Settings/Application Data/CrashDumps"));
            }
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local_app_data).join("CrashDumps"));
    }
    for dir in dirs {
        // A Wine prefix or mod-controlled directory may contain symlinks.
        // Never follow a linked directory into unrelated private files.
        if !fs::symlink_metadata(&dir)
            .is_ok_and(|meta| meta.file_type().is_dir())
        {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.take(128).flatten() {
            let path = entry.path();
            if !dump_matches_session(report, &path) { continue; }
            if !path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext|
                ext.eq_ignore_ascii_case("dmp") || ext.eq_ignore_ascii_case("mdmp")) { continue }
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if !meta.file_type().is_file() || meta.len() > MAX_DUMP_BYTES { continue }
            let Some(modified) = meta.modified().ok().map(DateTime::<Utc>::from) else { continue };
            if modified < report.started_at - chrono::Duration::minutes(5) { continue }
            if report.ended_at.is_some_and(|end| modified > end + chrono::Duration::minutes(10)) {
                continue;
            }
            candidates.push(path);
            if candidates.len() >= 4 { return candidates; }
        }
    }
    candidates
}

/// Export the user-selected evidence categories to a local ZIP.
///
/// Every text source comes from the immutable per-session snapshot, not from
/// a rotating global latest.log. The default redact_text=true scrubs on export.
/// No automatic upload is performed. DMPs are never text-redacted.
pub fn export_zip(
    id: &str,
    destination: &Path,
    options: CrashExportOptions,
) -> Result<(), String> {
    if !options.includes_any() {
        return Err("请选择至少一类诊断材料".to_string());
    }
    let report = read_report(id)?;
    let parent = destination.parent().ok_or("无效的导出目录")?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    if destination.exists() {
        return Err("目标 ZIP 已存在，请另选文件名以免覆盖现有诊断材料".to_string());
    }
    let temp = parent.join(format!(".bmcbl-crash-{}.partial", Uuid::new_v4()));
    let result = (|| -> Result<(), String> {
        let file = fs::File::create(&temp).map_err(|error| error.to_string())?;
        let mut writer = zip::ZipWriter::new(file);
        let compression = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let text = |value: &str| -> String {
            if options.redact_text {
                log_privacy::redact_log_text(value).into_owned()
            } else {
                value.to_string()
            }
        };
        let summary = format!(
            "BMCBL 游戏诊断\n会话：{}\n版本：{}\n平台：{}\nPID：{}\n退出状态：{}\n{}\n文本脱敏：{}\n",
            report.id, report.version, report.platform, report.pid,
            report.exit_code.map_or_else(|| "未知".to_string(), |code| format!("0x{code:08X}")),
            report.summary,
            if options.redact_text { "开启" } else { "关闭（用户主动选择）" },
        );
        writer.start_file("summary.txt", compression).map_err(|error| error.to_string())?;
        writer.write_all(text(&summary).as_bytes()).map_err(|error| error.to_string())?;

        // Source directory is intentionally never serialized into the ZIP.
        let metadata = serde_json::json!({
            "schema_version": report.schema_version,
            "session_id": report.id, "task_id": report.task_id, "version": report.version,
            "platform": report.platform, "pid": report.pid,
            "process_created_at": report.process_created_at,
            "started_at": report.started_at, "ended_at": report.ended_at,
            "exit_code": report.exit_code, "exit_signal": report.exit_signal,
            "kind": report.kind,
            "findings": report.findings,
            "forensics": report.forensics,
            "compatibility_fault": report.compatibility_fault,
            "observed_process": if report.compatibility_prefix.is_some() { "runner" } else { "game" },
            "early_exit": report.early_exit,
        });
        writer.start_file("session.json", compression).map_err(|error| error.to_string())?;
        let json = serde_json::to_string_pretty(&metadata).map_err(|error| error.to_string())?;
        writer.write_all(text(&json).as_bytes()).map_err(|error| error.to_string())?;

        if options.include_windows {
            if let Some(wer) = &report.wer_fault {
                writer.start_file("windows/application-error.json", compression)
                    .map_err(|error| error.to_string())?;
                let raw = serde_json::to_string_pretty(wer).map_err(|error| error.to_string())?;
                writer.write_all(text(&raw).as_bytes()).map_err(|error| error.to_string())?;
            }
        }

        let sources = frozen_text_files(&report)
            .into_iter()
            .filter(|(name, _)| match evidence_category(name) {
                EvidenceCategory::Launcher => options.include_launcher,
                EvidenceCategory::Game => options.include_game,
                EvidenceCategory::Extension => options.include_extensions,
            })
            .collect::<Vec<_>>();
        let mut manifest = Vec::with_capacity(sources.len());
        for (entry_name, path) in sources {
            let Some(contents) = tail_bytes(&path, MAX_TEXT_BYTES) else {
                manifest.push(serde_json::json!({
                    "archive_path": entry_name, "included": false,
                    "reason": "会话快照不可读取"
                }));
                continue;
            };
            writer.start_file(entry_name.as_str(), compression)
                .map_err(|error| error.to_string())?;
            writer.write_all(text(&contents).as_bytes()).map_err(|error| error.to_string())?;
            manifest.push(serde_json::json!({
                "archive_path": entry_name, "included": true,
                "text_redacted": options.redact_text
            }));
        }
        writer.start_file("evidence.json", compression).map_err(|error| error.to_string())?;
        let manifest_text = serde_json::to_string_pretty(&manifest)
            .map_err(|error| error.to_string())?;
        writer.write_all(text(&manifest_text).as_bytes())
            .map_err(|error| error.to_string())?;

        if options.include_dumps {
            // Dumps may contain secrets and cannot be safely redacted.
            // UI requires an explicit opt-in and a separate warning.
            for (index, dump) in dump_candidates(&report).iter().enumerate() {
                writer.start_file(format!("dumps/game-{index}.dmp"), compression)
                    .map_err(|error| error.to_string())?;
                let mut source = fs::File::open(dump).map_err(|error| error.to_string())?;
                std::io::copy(&mut source, &mut writer).map_err(|error| error.to_string())?;
            }
        }
        writer.finish().map_err(|error| error.to_string())?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    if destination.exists() {
        let _ = fs::remove_file(&temp);
        return Err("目标 ZIP 已存在，请另选文件名以免覆盖现有诊断材料".to_string());
    }
    if let Err(error) = fs::rename(&temp, destination) {
        let _ = fs::remove_file(&temp);
        return Err(error.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_nonzero_exits_wait_for_wer_before_publishing() {
        let report = GameSessionReport {
            schema_version: GAME_DIAGNOSTICS_SCHEMA,
            id: Uuid::new_v4().to_string(),
            task_id: "test".into(), version: "dev".into(),
            game_directory: PathBuf::new(), platform: "gdk".into(),
            pid: 1, process_created_at: None,
            compatibility_prefix: None, compatibility_logs: None,
            compatibility_fault: None, early_exit: false,
            started_at: Utc::now(), ended_at: Some(Utc::now()),
            exit_code: Some(0xC0000005), exit_signal: None,
            kind: ExitKind::SuspectedCrash, summary: String::new(),
            acknowledged: false, wer_fault: None,
            findings: Vec::new(), forensics: forensics::ForensicSummary::default(),
            log_offsets: HashMap::new(),
        };
        assert!(wer_correlation_required(&report));
        assert!(wer_correlation_required(&GameSessionReport {
            kind: ExitKind::Unknown, exit_code: Some(1), ..report.clone()
        }));
        assert!(!wer_correlation_required(&GameSessionReport {
            kind: ExitKind::Normal, exit_code: Some(0), ..report.clone()
        }));
        assert!(!wer_correlation_required(&GameSessionReport {
            kind: ExitKind::Unknown, exit_code: Some(WINDOWS_CONTROL_C_EXIT), ..report.clone()
        }));
        assert!(!wer_correlation_required(&GameSessionReport {
            platform: "proton".into(), ..report
        }));
    }

    #[test]
    fn distinguishes_runner_failures_from_native_game_crashes() {
        assert_eq!(classify_exit("gdk", 0), ExitKind::Normal);
        assert_eq!(classify_exit("gdk", 0xC0000005), ExitKind::SuspectedCrash);
        assert_eq!(classify_exit("gdk", 1), ExitKind::Unknown);
        assert_eq!(classify_exit("gdk", 0xffff_ffff), ExitKind::Unknown);
        assert_eq!(classify_exit("gdk", 0xC0000142), ExitKind::SuspectedCrash);
        assert_eq!(classify_exit("gdk", 0xC0000374), ExitKind::SuspectedCrash);
        assert_eq!(classify_exit("gdk", 0xE06D7363), ExitKind::SuspectedCrash);
        assert_eq!(classify_exit("gdk", 0xC000007B), ExitKind::SuspectedCrash);
        assert_eq!(classify_exit("gdk", 0xC0000139), ExitKind::SuspectedCrash);
        assert_eq!(classify_exit("unknown", 1), ExitKind::Unknown);
        assert_eq!(classify_exit("wine", 143), ExitKind::Unknown);
        assert_eq!(classify_exit("wine", 130), ExitKind::Unknown);
        assert_eq!(classify_exit("gdk", WINDOWS_CONTROL_C_EXIT), ExitKind::Unknown);
        assert_eq!(classify_exit("uwp", WINDOWS_CONTROL_C_EXIT), ExitKind::Unknown);
        assert_eq!(classify_exit("wine", WINDOWS_CONTROL_C_EXIT), ExitKind::RunnerFailure);
        assert_eq!(classify_linux_runner_signal(15), ExitKind::Unknown);
        assert_eq!(classify_linux_runner_signal(2), ExitKind::Unknown);
        assert_eq!(classify_linux_runner_signal(9), ExitKind::Unknown);
        assert_eq!(classify_linux_runner_signal(11), ExitKind::RunnerFailure);
        assert_eq!(classify_linux_runner_signal(6), ExitKind::RunnerFailure);
        assert!(exit_description(ExitKind::Unknown, WINDOWS_CONTROL_C_EXIT).contains("无法仅凭"));
        assert_eq!(classify_exit("proton", 1), ExitKind::RunnerFailure);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn wer_match_requires_pid_and_creation_time_for_recovered_session() {
        let now = Utc::now();
        let mut report = GameSessionReport {
            schema_version: GAME_DIAGNOSTICS_SCHEMA,
            id: Uuid::new_v4().to_string(),
            task_id: "task-1".to_string(),
            version: "1.26.51".to_string(),
            game_directory: PathBuf::from("C:/game"),
            platform: "gdk".to_string(),
            pid: 0x112A,
            process_created_at: Some(0xABCD),
            compatibility_prefix: None,
            compatibility_logs: None,
            compatibility_fault: None,
            early_exit: false,
            started_at: now - chrono::Duration::seconds(8),
            ended_at: Some(now),
            exit_code: None,
            exit_signal: None,
            kind: ExitKind::Unknown,
            summary: "未确认".to_string(),
            acknowledged: false,
            wer_fault: None,
            findings: Vec::new(),
            forensics: forensics::ForensicSummary::default(),
            log_offsets: HashMap::new(),
        };
        let event = |process_id: &str, app_start: &str| format!(
            r#"<Event><System><EventID>1000</EventID><TimeCreated SystemTime="{}"/></System><EventData><Data Name="ProcessId">{process_id}</Data><Data Name="AppStartTime">{app_start}</Data><Data Name="AppName">Minecraft.Windows.exe</Data><Data Name="ModuleName">example.dll</Data><Data Name="ExceptionCode">c0000005</Data></EventData></Event>"#,
            now.to_rfc3339()
        );
        assert!(match_application_error(&event("0x112a", "0xabcd"), &report).is_some());
        let qualified = event("0x112a", "0xabcd")
            .replace("<EventID>1000</EventID>", "<EventID Qualifiers=\"0\">1000</EventID>");
        assert!(match_application_error(&qualified, &report).is_some());
        assert!(match_application_error(&event("0x112b", "0xabcd"), &report).is_none());
        assert!(match_application_error(&event("0x112a", "0xff00"), &report).is_none());
        assert!(match_application_error(&event("0x112a", "invalid"), &report).is_none());
        report.process_created_at = None;
        assert!(match_application_error(&event("0x112a", "0xabcd"), &report).is_none());
        report.kind = ExitKind::SuspectedCrash;
        assert!(match_application_error(&event("0x112a", "0xabcd"), &report).is_none());
        report.process_created_at = Some(0xABCD);
        let unrelated = event("0x112a", "0xabcd")
            .replace("Minecraft.Windows.exe", "MinecraftLauncher.exe");
        assert!(match_application_error(&unrelated, &report).is_none());
        let missing_generation = event("0x112a", "0xabcd")
            .replace("AppStartTime", "OtherField");
        assert!(match_application_error(&missing_generation, &report).is_none());
    }

    #[test]
    fn shared_dumps_do_not_supply_unrelated_exception_evidence() {
        let report = GameSessionReport {
            schema_version: GAME_DIAGNOSTICS_SCHEMA,
            id: Uuid::new_v4().to_string(),
            task_id: "task".into(), version: "dev".into(),
            game_directory: PathBuf::new(), platform: "gdk".into(),
            pid: 44184, process_created_at: None,
            compatibility_prefix: None, compatibility_logs: None,
            compatibility_fault: None, early_exit: false,
            started_at: Utc::now(), ended_at: None,
            exit_code: Some(0xC0000005), exit_signal: None,
            kind: ExitKind::SuspectedCrash, summary: String::new(),
            acknowledged: false, wer_fault: None,
            findings: Vec::new(), forensics: forensics::ForensicSummary::default(),
            log_offsets: HashMap::new(),
        };
        assert!(dump_matches_session(&report, Path::new("Minecraft.Windows.exe.44184.dmp")));
        assert!(!dump_matches_session(&report, Path::new("Minecraft.Windows.exe.441840.dmp")));
        assert!(!dump_matches_session(&report, Path::new("OtherGame.exe.44184.dmp")));
        assert!(!dump_matches_session(&report, Path::new("crash-2026.dmp")));
        let linux = GameSessionReport {
            compatibility_prefix: Some(PathBuf::from("/prefix")),
            compatibility_logs: Some(PathBuf::from("/session-logs")),
            platform: "proton".into(), ..report
        };
        assert!(!dump_matches_session(&linux, Path::new("/prefix/CrashDumps/Minecraft.Windows.exe.44184.dmp")));
        assert!(dump_matches_session(&linux, Path::new("/session-logs/crash-reports/crash.dmp")));
    }

    #[test]
    fn export_options_are_private_by_default() {
        let options = CrashExportOptions::default();
        assert!(options.redact_text);
        assert!(!options.include_dumps);
        assert!(!options.confirmation_required());
        assert_eq!(evidence_category("logs/launch-task.log"), EvidenceCategory::Launcher);
        assert_eq!(evidence_category("logs/game.log"), EvidenceCategory::Game);
        assert_eq!(evidence_category("logs/provider-00.log"), EvidenceCategory::Extension);
    }

    #[test]
    fn risky_export_requires_confirmation() {
        let options = CrashExportOptions { redact_text: false, ..Default::default() };
        assert!(options.confirmation_required());
        let options = CrashExportOptions { include_dumps: true, ..Default::default() };
        assert!(options.confirmation_required());
    }

    #[test]
    fn wine_faults_are_not_inferred_from_runner_exit_code() {
        assert_eq!(
            classify_compatibility_output("wine: Unhandled page fault on read access"),
            Some(CompatibilityFault::WineUnhandledException)
        );
        assert_eq!(
            classify_compatibility_output("0024:err:module:import_dll Library foo.dll not found"),
            Some(CompatibilityFault::WineDependencyFailure)
        );
        assert_eq!(classify_compatibility_output("exited with code 1"), None);
        assert_eq!(classify_compatibility_output("unhandled exception handler installed"), None);
        assert_eq!(classify_compatibility_output("no unhandled exception occurred"), None);
        assert_eq!(
            classify_compatibility_output("no unhandled exception occurred\nwine: unhandled exception in guest"),
            Some(CompatibilityFault::WineUnhandledException)
        );
        assert_eq!(
            classify_compatibility_output("err:module:import_dll Library optional.dll not found\nfailed to initialize wine"),
            Some(CompatibilityFault::RuntimeFailure)
        );
    }

    #[test]
    fn previous_dev_schema_is_not_migrated() {
        let json = br#"{"schema_version":1,"id":"x"}"#;
        assert!(decode_report(json).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_process_generation_ignores_parenthesized_comm() {
        let mut fields = vec!["S".to_string()];
        fields.extend((4..=52).map(|value| value.to_string()));
        fields[19] = "987654321".to_string();
        let stat = format!("123 (Minecraft (Wine) Windows.exe) {}", fields.join(" "));
        assert_eq!(parse_linux_proc_starttime(&stat), Some(987654321));
    }

    #[test]
    fn strict_format_requires_current_schema() {
        let report = GameSessionReport {
            schema_version: GAME_DIAGNOSTICS_SCHEMA,
            id: Uuid::new_v4().to_string(),
            task_id: "dev-test".to_string(),
            version: "test".to_string(),
            game_directory: PathBuf::new(),
            platform: "wine".to_string(),
            pid: 123,
            process_created_at: Some(42),
            compatibility_prefix: Some(PathBuf::from("/tmp/wine-test")),
            compatibility_logs: None,
            compatibility_fault: None,
            early_exit: false,
            started_at: Utc::now(),
            ended_at: None,
            exit_code: None,
            exit_signal: None,
            kind: ExitKind::Running,
            summary: String::new(),
            acknowledged: false,
            wer_fault: None,
            findings: Vec::new(),
            forensics: forensics::ForensicSummary::default(),
            log_offsets: HashMap::new(),
        };
        let bytes = serde_json::to_vec(&report).unwrap();
        assert!(decode_report(&bytes).is_ok());
        let mut obsolete = serde_json::to_value(&report).unwrap();
        obsolete["schema_version"] = serde_json::json!(GAME_DIAGNOSTICS_SCHEMA - 1);
        let obsolete = serde_json::to_vec(&obsolete).unwrap();
        assert!(decode_report(&obsolete).is_err());
    }

    #[test]
    fn redirected_logs_are_baselined_before_launch() {
        use std::io::Write as _;
        let root = std::env::temp_dir()
            .join(format!("bmcbl-capture-offsets-{}", Uuid::new_v4()));
        let path = root.join("Minecraft Bedrock/logs/latest.log");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"previous game session\n").unwrap();
        let offsets = capture_log_offsets(&root);
        let baseline = offsets["logs/redirected-game.log"];
        fs::OpenOptions::new().append(true).open(&path).unwrap()
            .write_all(b"failed to initialize minecraft\n").unwrap();
        let delta = tail_after_baseline(&path, baseline, MAX_TEXT_BYTES).unwrap();
        assert!(delta.contains("failed to initialize minecraft"));
        assert!(!delta.contains("previous game session"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn old_log_failure_is_not_attributed_to_a_new_session() {
        use std::io::Write as _;
        let file = std::env::temp_dir().join(format!("bmcbl-game-log-{}.log", Uuid::new_v4()));
        fs::write(&file, b"Failed to load plugin: OldAddon.dll\n").unwrap();
        let offset = fs::metadata(&file).unwrap().len();
        assert!(tail_after_baseline(&file, offset, MAX_TEXT_BYTES).is_none());
        let mut output = fs::OpenOptions::new().append(true).open(&file).unwrap();
        output.write_all(b"Failed to load plugin: NewAddon.dll\n").unwrap();
        let tail = tail_after_baseline(&file, offset, MAX_TEXT_BYTES).unwrap();
        assert!(tail.contains("NewAddon.dll"));
        assert!(!tail.contains("OldAddon.dll"));
        let _ = fs::remove_file(file);
    }

    #[test]
    fn report_identifiers_cannot_traverse_directories() {
        assert!(report_path("../../settings.toml").is_err());
        assert!(report_path(&Uuid::new_v4().to_string()).is_ok());
    }
}

#[cfg(test)]
mod confirmed_debugger_tests {
    use super::*;

    fn u32_at(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn u64_at(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    const EPOCH: u32 = 1_798_800_000;
    const CODE: u32 = 0xc0000409;
    const PID: u32 = 4242;
    const THREAD: u32 = 4343;
    const IP: u64 = 0x1010;

    fn report(root: &Path) -> GameSessionReport {
        GameSessionReport {
            schema_version: GAME_DIAGNOSTICS_SCHEMA,
            id: Uuid::new_v4().to_string(), task_id: "test".into(), version: "test".into(),
            game_directory: root.to_path_buf(), platform: "gdk".into(), pid: PID,
            process_created_at: Some(116_444_736_000_000_000 + u64::from(EPOCH) * 10_000_000 + 1234),
            compatibility_prefix: None, compatibility_logs: None, compatibility_fault: None,
            early_exit: false, started_at: DateTime::from_timestamp(i64::from(EPOCH), 0).unwrap(),
            ended_at: DateTime::from_timestamp(i64::from(EPOCH + 20), 0),
            exit_code: Some(CODE), exit_signal: None, kind: ExitKind::SuspectedCrash,
            summary: String::new(), acknowledged: false, wer_fault: None,
            findings: Vec::new(), forensics: forensics::ForensicSummary::default(),
            log_offsets: HashMap::new(),
        }
    }

    fn metadata() -> serde_json::Value {
        serde_json::json!({
            "timestamp": DateTime::<Utc>::from_timestamp(i64::from(EPOCH + 9), 0).unwrap().to_rfc3339(),
            "loader_version": "0.2.136", "loader_profile": "external-debugger", "phase": "debugger",
            "process_id": PID, "thread_id": THREAD, "exception_code": format!("0x{CODE:08X}"),
            "exception_address": format!("0x{IP:X}"), "exception_module": r"C:\Windows\System32\ucrtbase.dll",
            "fault_module": "ucrtbase.dll", "dump_ok": true, "attribution": {}, "recent_mod_events": "",
            "minidump": r"C:\never-follow-this-path\crash-debugger.dmp",
        })
    }

    fn dump() -> Vec<u8> {
        let mut bytes = vec![0u8; 1024];
        bytes[..4].copy_from_slice(b"MDMP");
        u32_at(&mut bytes, 4, 0xa793);
        u32_at(&mut bytes, 8, 4); // three metadata streams + unused entry
        u32_at(&mut bytes, 12, 32);
        u32_at(&mut bytes, 20, EPOCH + 10);
        for (index, (kind, size, rva)) in [(6,168,128),(15,24,320),(4,112,360)].into_iter().enumerate() {
            let offset = 32 + index * 12;
            u32_at(&mut bytes, offset, kind);
            u32_at(&mut bytes, offset + 4, size);
            u32_at(&mut bytes, offset + 8, rva);
        }
        u32_at(&mut bytes, 128, THREAD);
        u32_at(&mut bytes, 136, CODE);
        u64_at(&mut bytes, 152, IP);
        u32_at(&mut bytes, 160, 2); // exception parameter count
        u32_at(&mut bytes, 288, 128); // context descriptor only
        u32_at(&mut bytes, 292, 800); // synthetic bounded context
        u32_at(&mut bytes, 320, 24);
        u32_at(&mut bytes, 324, 3);
        u32_at(&mut bytes, 328, PID);
        u32_at(&mut bytes, 332, EPOCH);
        u32_at(&mut bytes, 360, 1);
        u64_at(&mut bytes, 364, 0x1000);
        u32_at(&mut bytes, 372, 0x100);
        u32_at(&mut bytes, 384, 480);
        let name: Vec<u8> = "ucrtbase.dll".encode_utf16().flat_map(u16::to_le_bytes).collect();
        u32_at(&mut bytes, 480, name.len() as u32);
        bytes[484..484+name.len()].copy_from_slice(&name);
        bytes
    }

    #[test]
    fn confirmed_dump_and_wer_are_monotonic_under_stale_save() {
        let mut confirmed = report(Path::new("unused"));
        confirmed.kind = ExitKind::ConfirmedCrash;
        confirmed.summary = "confirmed dump".into();
        let mut stale = GameSessionReport {
            kind: ExitKind::Running, exit_code: None, ended_at: None,
            acknowledged: true, ..confirmed.clone()
        };
        merge_persisted_confirmation(&mut stale, confirmed.clone());
        assert_eq!(stale.kind, ExitKind::ConfirmedCrash);
        assert_eq!(stale.ended_at, confirmed.ended_at);
        assert!(stale.acknowledged);
        let mut wer = confirmed.clone();
        wer.wer_fault = Some(WerFault {
            event_at: confirmed.ended_at.unwrap(), module: "ucrtbase.dll".into(),
            exception_code: "0xC0000409".into(),
        });
        merge_persisted_confirmation(&mut stale, wer);
        assert!(stale.wer_fault.is_some());
        assert!(stale.acknowledged);
        merge_persisted_confirmation(&mut confirmed, stale.clone());
        assert!(confirmed.wer_fault.is_some());
    }

    #[test]
    fn verifies_exact_frozen_debugger_sibling_and_dump_with_strict_negatives() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let report = report(root);
        let crash = root.join("logs/crash-reports");
        fs::create_dir_all(&crash).unwrap();
        let path = crash.join("crash-debugger.dmp");
        let sibling = path.with_extension("json");
        let frozen_path = root.join("frozen.json");
        let frozen = vec![("logs/mod-provider-00.json".to_string(), frozen_path.clone())];
        let dumps = vec![path.clone()];
        let valid_json = serde_json::to_vec(&metadata()).unwrap();
        let valid_dump = dump();
        fs::write(&frozen_path, &valid_json).unwrap();
        fs::write(&sibling, &valid_json).unwrap();
        fs::write(&path, &valid_dump).unwrap();
        let confirm = |report: &GameSessionReport| correlated_debugger_dump(report, &frozen, &dumps);
        let verified = confirm(&report).unwrap();
        assert_eq!((verified.pid, verified.thread, verified.code, verified.address), (PID, THREAD, CODE, IP));
        assert_eq!(verified.module, "ucrtbase.dll");
        for (field, bad) in [
            ("phase", serde_json::json!("veh")), ("loader_profile", serde_json::json!("normal")),
            ("dump_ok", serde_json::json!(false)), ("process_id", serde_json::json!(PID+1)),
            ("thread_id", serde_json::json!(THREAD+1)), ("exception_code", serde_json::json!("0xC0000005")),
            ("exception_address", serde_json::json!("0x1020")),
            ("fault_module", serde_json::json!("kernelbase.dll")),
            ("exception_module", serde_json::json!("kernelbase.dll")),
            ("minidump", serde_json::json!("other.dmp")),
            ("minidump", serde_json::json!("crash-debugger.txt")),
            ("minidump", serde_json::json!("")),
            ("timestamp", serde_json::json!("2020-01-01T00:00:00Z")),
        ] {
            let mut bad_json = metadata();
            bad_json[field] = bad;
            let bytes = serde_json::to_vec(&bad_json).unwrap();
            fs::write(&frozen_path, &bytes).unwrap();
            fs::write(&sibling, &bytes).unwrap();
            assert!(confirm(&report).is_none(), "{field}");
        }
        fs::write(&frozen_path, &valid_json).unwrap();
        // Original bytes must match, even if selected fields remain equal.
        let mut mismatched = valid_json.clone();
        mismatched.push(b' ');
        fs::write(&sibling, mismatched).unwrap();
        assert!(confirm(&report).is_none());
        fs::remove_file(&sibling).unwrap();
        assert!(confirm(&report).is_none());
        fs::write(&sibling, &valid_json).unwrap();

        for (offset, value) in [
            (4, 0), (12, 0), (20, EPOCH-1), (32+8, 1020),
            (128, THREAD+1), (136, 0xc0000005), (152, 0x1020),
            (160, 16), (288, 0), (292, 0), (292, 1000),
            (320, 16), (324, 1), (328, PID+1), (332, EPOCH-1),
            (372, 0), (384, 1022),
        ] {
            let mut bad = valid_dump.clone();
            u32_at(&mut bad, offset, value);
            fs::write(&path, bad).unwrap();
            assert!(confirm(&report).is_none(), "dump offset {offset}");
        }
        for kind in [6, 15, 4] {
            let mut duplicate = valid_dump.clone();
            u32_at(&mut duplicate, 68, kind);
            u32_at(&mut duplicate, 72, 24);
            u32_at(&mut duplicate, 76, 800);
            fs::write(&path, duplicate).unwrap();
            assert!(confirm(&report).is_none(), "duplicate {kind}");
        }
        fs::write(&path, &valid_dump[..400]).unwrap();
        assert!(confirm(&report).is_none());
        fs::write(&path, &valid_dump).unwrap();
        assert!(correlated_debugger_dump(&report, &[], &dumps).is_none());
        for bad in [
            GameSessionReport { process_created_at: None, ..report.clone() },
            GameSessionReport { process_created_at: Some(report.process_created_at.unwrap()+10_000_000), ..report.clone() },
            GameSessionReport { platform: "wine".into(), ..report.clone() },
            GameSessionReport { compatibility_prefix: Some(root.to_path_buf()), ..report.clone() },
            GameSessionReport { kind: ExitKind::Normal, exit_code: Some(0), ..report.clone() },
            GameSessionReport { exit_code: Some(1), ..report.clone() },
            GameSessionReport { exit_code: Some(0xc0000005), ..report.clone() },
            GameSessionReport { ended_at: None, ..report.clone() },
            GameSessionReport { pid: PID+1, ..report.clone() },
        ] {
            assert!(confirm(&bad).is_none());
        }
        assert!(confirm(&report).is_some());
    }
}
