//! Minecraft game diagnostics UI. Launcher/Sentry crashes have a separate overlay.
use crate::core::minecraft::diagnostics::{
    self, Confidence, CrashExportOptions, CrashFinding, CrashReason, EvidenceSource, ExitKind,
    GameSessionReport,
};
use crate::ui::components::modal;
use crate::ui::state::game_diagnostics::{GameDiagnosticsState, ReportPage};
use crate::ui::theme::ThemeColors;

use gpui::*;
use std::path::PathBuf;

mod panel;

#[derive(Clone, Copy)]
enum ExportField {
    Launcher,
    Game,
    Extensions,
    Windows,
    Dumps,
    Redact,
}

impl ExportField {
    fn checked(self, options: CrashExportOptions) -> bool {
        match self {
            Self::Launcher => options.include_launcher,
            Self::Game => options.include_game,
            Self::Extensions => options.include_extensions,
            Self::Windows => options.include_windows,
            Self::Dumps => options.include_dumps,
            Self::Redact => options.redact_text,
        }
    }

    fn toggle(self, options: &mut CrashExportOptions) {
        match self {
            Self::Launcher => options.include_launcher = !options.include_launcher,
            Self::Game => options.include_game = !options.include_game,
            Self::Extensions => options.include_extensions = !options.include_extensions,
            Self::Windows => options.include_windows = !options.include_windows,
            Self::Dumps => options.include_dumps = !options.include_dumps,
            Self::Redact => options.redact_text = !options.redact_text,
        }
    }
}

fn reason_title(reason: CrashReason) -> SharedString {
    match reason {
        CrashReason::MissingDependency => t!("GameCrash.reason.MissingDependency.title"),
        CrashReason::UnsupportedWineApi => t!("GameCrash.reason.UnsupportedWineApi.title"),
        CrashReason::WineGuestException => t!("GameCrash.reason.WineGuestException.title"),
        CrashReason::WineRuntime => t!("GameCrash.reason.WineRuntime.title"),
        CrashReason::VulkanUnavailable => t!("GameCrash.reason.VulkanUnavailable.title"),
        CrashReason::GraphicsDeviceLost => t!("GameCrash.reason.GraphicsDeviceLost.title"),
        CrashReason::InsufficientMemory => t!("GameCrash.reason.InsufficientMemory.title"),
        CrashReason::DiskFull => t!("GameCrash.reason.DiskFull.title"),
        CrashReason::PermissionDenied => t!("GameCrash.reason.PermissionDenied.title"),
        CrashReason::ModLoadFailure => t!("GameCrash.reason.ModLoadFailure.title"),
        CrashReason::LoaderFailure => t!("GameCrash.reason.LoaderFailure.title"),
        CrashReason::AccessViolation => t!("GameCrash.reason.AccessViolation.title"),
        CrashReason::IllegalInstruction => t!("GameCrash.reason.IllegalInstruction.title"),
        CrashReason::StackOverflow => t!("GameCrash.reason.StackOverflow.title"),
        CrashReason::FastFail => t!("GameCrash.reason.FastFail.title"),
        CrashReason::RunnerExited => t!("GameCrash.reason.RunnerExited.title"),
        CrashReason::Unclassified => t!("GameCrash.reason.Unclassified.title"),
        CrashReason::InitializationFailure => t!("GameCrash.reason.InitializationFailure.title"),
        CrashReason::InPageError => t!("GameCrash.reason.InPageError.title"),
        CrashReason::ArithmeticFault => t!("GameCrash.reason.ArithmeticFault.title"),
        CrashReason::HeapCorruption => t!("GameCrash.reason.HeapCorruption.title"),
        CrashReason::UnhandledCppException => t!("GameCrash.reason.UnhandledCppException.title"),
        CrashReason::LoaderInitializationFailure => {
            t!("GameCrash.reason.LoaderInitializationFailure.title")
        }
        CrashReason::ModDependencyFailure => t!("GameCrash.reason.ModDependencyFailure.title"),
        CrashReason::LoaderSymbolFailure => t!("GameCrash.reason.LoaderSymbolFailure.title"),
        CrashReason::LoaderHookFailure => t!("GameCrash.reason.LoaderHookFailure.title"),
    }
}

fn reason_detail(reason: CrashReason) -> SharedString {
    match reason {
        CrashReason::MissingDependency => t!("GameCrash.reason.MissingDependency.detail"),
        CrashReason::UnsupportedWineApi => t!("GameCrash.reason.UnsupportedWineApi.detail"),
        CrashReason::WineGuestException => t!("GameCrash.reason.WineGuestException.detail"),
        CrashReason::WineRuntime => t!("GameCrash.reason.WineRuntime.detail"),
        CrashReason::VulkanUnavailable => t!("GameCrash.reason.VulkanUnavailable.detail"),
        CrashReason::GraphicsDeviceLost => t!("GameCrash.reason.GraphicsDeviceLost.detail"),
        CrashReason::InsufficientMemory => t!("GameCrash.reason.InsufficientMemory.detail"),
        CrashReason::DiskFull => t!("GameCrash.reason.DiskFull.detail"),
        CrashReason::PermissionDenied => t!("GameCrash.reason.PermissionDenied.detail"),
        CrashReason::ModLoadFailure => t!("GameCrash.reason.ModLoadFailure.detail"),
        CrashReason::LoaderFailure => t!("GameCrash.reason.LoaderFailure.detail"),
        CrashReason::AccessViolation => t!("GameCrash.reason.AccessViolation.detail"),
        CrashReason::IllegalInstruction => t!("GameCrash.reason.IllegalInstruction.detail"),
        CrashReason::StackOverflow => t!("GameCrash.reason.StackOverflow.detail"),
        CrashReason::FastFail => t!("GameCrash.reason.FastFail.detail"),
        CrashReason::RunnerExited => t!("GameCrash.reason.RunnerExited.detail"),
        CrashReason::Unclassified => t!("GameCrash.reason.Unclassified.detail"),
        CrashReason::InitializationFailure => t!("GameCrash.reason.InitializationFailure.detail"),
        CrashReason::InPageError => t!("GameCrash.reason.InPageError.detail"),
        CrashReason::ArithmeticFault => t!("GameCrash.reason.ArithmeticFault.detail"),
        CrashReason::HeapCorruption => t!("GameCrash.reason.HeapCorruption.detail"),
        CrashReason::UnhandledCppException => t!("GameCrash.reason.UnhandledCppException.detail"),
        CrashReason::LoaderInitializationFailure => {
            t!("GameCrash.reason.LoaderInitializationFailure.detail")
        }
        CrashReason::ModDependencyFailure => t!("GameCrash.reason.ModDependencyFailure.detail"),
        CrashReason::LoaderSymbolFailure => t!("GameCrash.reason.LoaderSymbolFailure.detail"),
        CrashReason::LoaderHookFailure => t!("GameCrash.reason.LoaderHookFailure.detail"),
    }
}

fn reason_action(reason: CrashReason) -> SharedString {
    match reason {
        CrashReason::MissingDependency => t!("GameCrash.reason.MissingDependency.action"),
        CrashReason::UnsupportedWineApi => t!("GameCrash.reason.UnsupportedWineApi.action"),
        CrashReason::WineGuestException => t!("GameCrash.reason.WineGuestException.action"),
        CrashReason::WineRuntime => t!("GameCrash.reason.WineRuntime.action"),
        CrashReason::VulkanUnavailable => t!("GameCrash.reason.VulkanUnavailable.action"),
        CrashReason::GraphicsDeviceLost => t!("GameCrash.reason.GraphicsDeviceLost.action"),
        CrashReason::InsufficientMemory => t!("GameCrash.reason.InsufficientMemory.action"),
        CrashReason::DiskFull => t!("GameCrash.reason.DiskFull.action"),
        CrashReason::PermissionDenied => t!("GameCrash.reason.PermissionDenied.action"),
        CrashReason::ModLoadFailure => t!("GameCrash.reason.ModLoadFailure.action"),
        CrashReason::LoaderFailure => t!("GameCrash.reason.LoaderFailure.action"),
        CrashReason::AccessViolation => t!("GameCrash.reason.AccessViolation.action"),
        CrashReason::IllegalInstruction => t!("GameCrash.reason.IllegalInstruction.action"),
        CrashReason::StackOverflow => t!("GameCrash.reason.StackOverflow.action"),
        CrashReason::FastFail => t!("GameCrash.reason.FastFail.action"),
        CrashReason::RunnerExited => t!("GameCrash.reason.RunnerExited.action"),
        CrashReason::Unclassified => t!("GameCrash.reason.Unclassified.action"),
        CrashReason::InitializationFailure => t!("GameCrash.reason.InitializationFailure.action"),
        CrashReason::InPageError => t!("GameCrash.reason.InPageError.action"),
        CrashReason::ArithmeticFault => t!("GameCrash.reason.ArithmeticFault.action"),
        CrashReason::HeapCorruption => t!("GameCrash.reason.HeapCorruption.action"),
        CrashReason::UnhandledCppException => t!("GameCrash.reason.UnhandledCppException.action"),
        CrashReason::LoaderInitializationFailure => {
            t!("GameCrash.reason.LoaderInitializationFailure.action")
        }
        CrashReason::ModDependencyFailure => t!("GameCrash.reason.ModDependencyFailure.action"),
        CrashReason::LoaderSymbolFailure => t!("GameCrash.reason.LoaderSymbolFailure.action"),
        CrashReason::LoaderHookFailure => t!("GameCrash.reason.LoaderHookFailure.action"),
    }
}

fn confidence_label(value: Confidence) -> SharedString {
    match value {
        Confidence::High => t!("GameCrash.ui.confidence.high"),
        Confidence::Medium => t!("GameCrash.ui.confidence.medium"),
        Confidence::Low => t!("GameCrash.ui.confidence.low"),
    }
}
fn evidence_label(value: EvidenceSource) -> SharedString {
    match value {
        EvidenceSource::GameLog => t!("GameCrash.ui.source.game"),
        EvidenceSource::ModLog => t!("GameCrash.ui.source.mod"),
        EvidenceSource::RunnerLog => t!("GameCrash.ui.source.runner"),
        EvidenceSource::LauncherLog => t!("GameCrash.ui.source.launcher"),
        EvidenceSource::LoaderLog => t!("GameCrash.ui.source.loader"),
        EvidenceSource::WindowsWer => t!("GameCrash.ui.source.wer"),
        EvidenceSource::CrashDump => t!("GameCrash.ui.source.dump"),
        EvidenceSource::ExitStatus => t!("GameCrash.ui.source.exit"),
    }
}

/// File picker and compression both run off the GPUI main thread.
/// Export is tracked by report identity and a monotonically increasing ticket.
fn start_export(cx: &mut App, id: String, options: CrashExportOptions) {
    let ticket = cx.update_global(|state: &mut GameDiagnosticsState, _| {
        if state.exporting
            || !options.includes_any()
            || state.pending.as_ref().is_none_or(|r| r.id != id)
        {
            return None;
        }
        state.exporting = true;
        state.export_generation = state.export_generation.wrapping_add(1);
        state.awaiting_sensitive_confirmation = false;
        state.export_status = Some(t!("GameCrash.ui.pickPath").to_string());
        state.export_location = None;
        Some(state.export_generation)
    });
    let Some(ticket) = ticket else { return };

    cx.spawn(async move |cx| {
        let identity = id.clone();
        let filename = format!("BMCBL-Game-Crash-{id}.zip");
        let outcome = crate::tasks::runtime::blocking::run_io(move || {
            let chosen = crate::utils::file_picker::pick_save_path(
                &t!("GameCrash.ui.zipFilter"),
                &["zip"],
                &filename,
            );
            let Some(chosen) = chosen else {
                return Ok::<Option<String>, String>(None);
            };
            let path = PathBuf::from(chosen);
            diagnostics::export_zip(&identity, &path, options)?;
            Ok(Some(path.to_string_lossy().into_owned()))
        })
        .await;

        let _ = cx.update_global(|state: &mut GameDiagnosticsState, _| {
            if state.export_generation != ticket {
                return;
            }
            state.exporting = false;
            let selected = state.pending.as_ref().is_some_and(|r| r.id == id);
            if !selected {
                return;
            }
            match outcome {
                Ok(Ok(Some(path))) => {
                    state.export_status = Some(t!("GameCrash.ui.exportDone").to_string());
                    state.export_location = Some(path);
                }
                Ok(Ok(None)) => {
                    state.export_status = Some(t!("GameCrash.ui.exportCancel").to_string());
                }
                Ok(Err(error)) | Err(error) => {
                    state.export_status =
                        Some(t!("GameCrash.ui.exportFail", error = error).to_string());
                }
            }
        });
    })
    .detach();
}

fn request_export(cx: &mut App, id: String) {
    let selection = cx.update_global(|state: &mut GameDiagnosticsState, _| {
        if state.exporting || state.pending.as_ref().is_none_or(|r| r.id != id) {
            return None;
        }
        if !state.options.includes_any() {
            state.export_status = Some(t!("GameCrash.ui.selectEvidence").to_string());
            return None;
        }
        if state.options.confirmation_required() {
            state.awaiting_sensitive_confirmation = true;
            state.export_status = None;
            return None;
        }
        Some(state.options)
    });
    if let Some(options) = selection {
        start_export(cx, id, options);
    }
}

fn loader_kind_label(
    kind: crate::core::minecraft::diagnostics::forensics::LoaderIssueKind,
) -> SharedString {
    use crate::core::minecraft::diagnostics::forensics::LoaderIssueKind;
    match kind {
        LoaderIssueKind::NativeException => t!("GameCrash.loader.NativeException"),
        LoaderIssueKind::LoaderLoadFailure => t!("GameCrash.loader.LoaderLoadFailure"),
        LoaderIssueKind::ModLoadFailure => t!("GameCrash.loader.ModLoadFailure"),
        LoaderIssueKind::DependencyFailure => t!("GameCrash.loader.DependencyFailure"),
        LoaderIssueKind::SymbolFailure => t!("GameCrash.loader.SymbolFailure"),
        LoaderIssueKind::HookFailure => t!("GameCrash.loader.HookFailure"),
        LoaderIssueKind::RuntimeError => t!("GameCrash.loader.RuntimeError"),
    }
}

/// Show precise, sanitized forensic signals without attaching raw stack traces
/// or pretending that shared logs establish a culprit or game PID.
fn forensic_lines(report: &GameSessionReport) -> Vec<String> {
    let evidence = &report.forensics;
    let mut lines = Vec::new();
    lines.push(
        t!(
            "GameCrash.forensics.logsAnalyzed",
            count = evidence.log_sources_analyzed
        )
        .to_string(),
    );
    if evidence.log_sources_analyzed == 0 {
        lines.push(t!("GameCrash.forensics.noLogEvidence").to_string());
    }
    if !evidence.loader_issues.is_empty() {
        use crate::core::minecraft::diagnostics::forensics::{LoaderFamily, NativeExceptionPhase};
        for issue in &evidence.loader_issues {
            let loader: String = match issue.loader {
                LoaderFamily::BLoader => "BLoader",
                LoaderFamily::PreLoader => "PreLoader",
                LoaderFamily::LeviLamina => "LeviLamina",
                LoaderFamily::LiteLoader => "LiteLoader",
                LoaderFamily::Other => "Mod Loader",
            }
            .to_string();
            let mut details = Vec::<String>::new();
            if let Some(module) = &issue.module {
                details.push(module.clone());
            }
            if let Some(phase) = issue.phase {
                details.push(
                    match phase {
                        NativeExceptionPhase::Seh => "SEH",
                        NativeExceptionPhase::Veh => "VEH",
                        NativeExceptionPhase::Debugger => "DBG",
                    }
                    .to_string(),
                );
            }
            if let Some(code) = issue.exception_code {
                details.push(format!("NTSTATUS 0x{code:08X}"));
            }
            if let Some(code) = issue.win32_error {
                details.push(format!("Win32 {code}"));
            }
            let suffix = if details.is_empty() {
                String::new()
            } else {
                format!(" · {}", details.join(" · "))
            };
            lines.push(
                t!(
                    "GameCrash.forensics.loaderIssue",
                    loader = loader,
                    kind = loader_kind_label(issue.kind),
                    detail = suffix
                )
                .to_string(),
            );
        }
        lines.push(t!("GameCrash.forensics.loaderWarning").to_string());
        if evidence
            .loader_issues
            .iter()
            .any(|issue| issue.phase == Some(NativeExceptionPhase::Veh))
        {
            lines.push(t!("GameCrash.forensics.vehWarning").to_string());
        }
        if evidence
            .loader_issues
            .iter()
            .any(|issue| !issue.session_private)
        {
            lines.push(t!("GameCrash.forensics.shared").to_string());
        }
    }
    if !evidence.missing_dependencies.is_empty() {
        let libraries = evidence
            .missing_dependencies
            .iter()
            .map(|issue| issue.identifier.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(t!("GameCrash.forensics.libraries", libraries = libraries).to_string());
    }
    if let Some(wer) = &report.wer_fault {
        // Present an exact exception and faulting module alongside the
        // interpretation; this describes evidence, not component blame.
        let module = crate::utils::log_privacy::redact_log_text(&wer.module);
        lines.push(format!(
            "{}: {} (0x{})",
            t!("GameCrash.ui.wer"),
            module,
            wer.exception_code
                .trim_start_matches("0x")
                .trim_start_matches("0X")
                .to_ascii_uppercase(),
        ));
    }
    if !evidence.failed_mods.is_empty() {
        let mods = evidence
            .failed_mods
            .iter()
            .map(|m| m.identifier.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(t!("GameCrash.forensics.mods", mods = mods).to_string());
        if evidence.failed_mods.iter().any(|m| !m.session_private) {
            lines.push(t!("GameCrash.forensics.shared").to_string());
        } else {
            lines.push(t!("GameCrash.forensics.private").to_string());
        }
    }
    if let Some(stack) = &evidence.wine_stack {
        let module = stack
            .module
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| t!("GameCrash.forensics.unknown").to_string());
        lines.push(
            t!(
                "GameCrash.forensics.wine",
                module = module,
                frames = stack.frames
            )
            .to_string(),
        );
    }
    if !evidence.minidumps.is_empty() {
        let code = evidence
            .minidumps
            .iter()
            .find_map(|dump| dump.exception_code)
            .map(|value| format!("0x{value:08X}"))
            .unwrap_or_else(|| t!("GameCrash.forensics.unknown").to_string());
        lines.push(
            t!(
                "GameCrash.forensics.dump",
                count = evidence.minidumps.len(),
                code = code
            )
            .to_string(),
        );
        if let Some(module) = evidence
            .minidumps
            .iter()
            .find_map(|dump| dump.fault_module.as_deref())
        {
            lines.push(t!("GameCrash.forensics.module", module = module).to_string());
        }
        lines.push(t!("GameCrash.forensics.dumpWarning").to_string());
    }
    lines
}

fn session_facts(report: &GameSessionReport) -> Vec<(SharedString, String)> {
    let compatibility = report.compatibility_prefix.is_some();
    let pid_label = if compatibility {
        t!("GameCrash.ui.runnerPid")
    } else {
        t!("GameCrash.ui.nativePid")
    };
    let exit_label = if compatibility {
        t!("GameCrash.ui.runnerExit")
    } else {
        t!("GameCrash.ui.nativeExit")
    };
    let unknown = t!("GameCrash.ui.statusNone").to_string();
    vec![
        (t!("GameCrash.ui.session"), report.id.clone()),
        (t!("GameCrash.ui.version"), report.version.clone()),
        (t!("GameCrash.ui.platform"), report.platform.clone()),
        (pid_label, report.pid.to_string()),
        (
            t!("GameCrash.ui.start"),
            report
                .started_at
                .format("%Y-%m-%d %H:%M:%S UTC")
                .to_string(),
        ),
        (
            t!("GameCrash.ui.end"),
            report.ended_at.map_or_else(
                || unknown.clone(),
                |date| date.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            ),
        ),
        (
            exit_label,
            report
                .exit_code
                .map_or_else(|| unknown.clone(), |code| format!("0x{code:08X}")),
        ),
    ]
}

fn session_notes(report: &GameSessionReport) -> Vec<String> {
    let mut notes = Vec::new();
    if report.compatibility_prefix.is_some() {
        notes.push(t!("GameCrash.ui.runnerNote").to_string());
    }
    if report.early_exit {
        notes.push(t!("GameCrash.ui.earlyExit").to_string());
    }
    if let Some(signal) = report.exit_signal {
        notes.push(format!("{}: {signal}", t!("GameCrash.ui.signal")));
    }
    if let Some(fault) = report.compatibility_fault {
        notes.push(format!("{}: {fault:?}", t!("GameCrash.ui.fault")));
    }
    if let Some(wer) = &report.wer_fault {
        notes.push(format!(
            "{}: {} ({})",
            t!("GameCrash.ui.wer"),
            wer.module,
            wer.exception_code
        ));
    }
    notes
}

fn details(report: &GameSessionReport) -> String {
    let mut result = session_facts(report)
        .into_iter()
        .map(|(key, val)| format!("{key}: {val}"))
        .collect::<Vec<_>>()
        .join("\n");
    result.push_str(&format!("\n{}", t!("GameCrash.ui.analysis")));
    for finding in &report.findings {
        result.push_str(&format!(
            "\n{}",
            t!(
                "GameCrash.ui.detectedReason",
                reason = reason_title(finding.reason)
            )
        ));
    }
    for note in session_notes(report) {
        result.push('\n');
        result.push_str(&note);
    }
    let evidence = forensic_lines(report);
    if !evidence.is_empty() {
        result.push_str(&format!("\n\n{}", t!("GameCrash.forensics.title")));
        for line in evidence {
            result.push_str("\n");
            result.push_str(&line);
        }
    }
    result
}

/// A useful community support payload contains the readable diagnosis and
/// actionable recommendations, not just a stack of opaque exit codes.
fn shareable_diagnosis(report: &GameSessionReport, findings: &[CrashFinding]) -> String {
    let mut output = details(report);
    output.push_str(&format!("\n\n{}", t!("GameCrash.ui.analysis")));
    for finding in findings {
        output.push_str(&format!(
            "\n\n{}\n{}\n{}: {} ({})\n{}",
            reason_title(finding.reason),
            reason_detail(finding.reason),
            t!("GameCrash.ui.evidence"),
            evidence_label(finding.source),
            confidence_label(finding.confidence),
            reason_action(finding.reason),
        ));
    }
    crate::utils::log_privacy::redact_log_text(&output).into_owned()
}

fn displayed_finding(finding: &CrashFinding) -> panel::Finding {
    panel::Finding {
        title: reason_title(finding.reason),
        explanation: reason_detail(finding.reason),
        evidence: format!(
            "{} · {}",
            confidence_label(finding.confidence),
            evidence_label(finding.source)
        )
        .into(),
        action: reason_action(finding.reason),
    }
}

fn findings(report: &GameSessionReport) -> std::borrow::Cow<'_, [CrashFinding]> {
    if report.findings.is_empty() {
        diagnostics::analysis::analyze(report, &[], &report.forensics).into()
    } else {
        std::borrow::Cow::Borrowed(&report.findings)
    }
}

/// Dispatch only against the incident that rendered the control. A delayed input must
/// never export or acknowledge another incident after a background refresh.
fn dispatch(id: &str, intent: panel::Intent, cx: &mut App) {
    use panel::Intent;
    let state = cx.global::<GameDiagnosticsState>();
    let Some(report) = state.pending.as_ref().filter(|r| r.id == id) else {
        return;
    };
    match intent {
        Intent::Close => {
            let id = id.to_owned();
            if cx.update_global(|state: &mut GameDiagnosticsState, _| {
                state.dismiss_pending_if_matches(&id)
            }) {
                let _ = crate::tasks::runtime::spawn_io(async move {
                    let _ = crate::tasks::runtime::blocking::run_io(move || {
                        diagnostics::acknowledge(&id)
                    })
                    .await;
                });
            }
        }
        Intent::Page(page) => cx.update_global(|state: &mut GameDiagnosticsState, _| {
            state.page = page;
        }),
        Intent::Select(id) => cx.update_global(|state: &mut GameDiagnosticsState, _| {
            if let Some(previous) = state.history.iter().find(|r| r.id == id).cloned() {
                if state.pending.as_ref().is_some_and(|r| r.id == id) {
                    state.page = ReportPage::Overview;
                } else {
                    state.select_report(previous);
                }
            }
        }),
        Intent::EditOptions => cx.update_global(|state: &mut GameDiagnosticsState, _| {
            if state.awaiting_sensitive_confirmation {
                state.awaiting_sensitive_confirmation = false;
            } else {
                state.page = ReportPage::Overview;
            }
        }),
        Intent::Toggle(field) => cx.update_global(|state: &mut GameDiagnosticsState, _| {
            if !state.exporting && !state.awaiting_sensitive_confirmation {
                field.toggle(&mut state.options);
                state.export_status = None;
                state.export_location = None;
            }
        }),
        Intent::Copy => {
            let text = shareable_diagnosis(report, &findings(report));
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        Intent::CopyPath => {
            if let Some(path) = state.export_location.clone() {
                cx.write_to_clipboard(ClipboardItem::new_string(path));
            }
        }
        Intent::Export => request_export(cx, id.to_owned()),
        Intent::Confirm => {
            if state.awaiting_sensitive_confirmation && state.options.confirmation_required() {
                let options = state.options;
                start_export(cx, id.to_owned(), options);
            }
        }
    }
}

pub fn render(
    colors: &ThemeColors,
    window_width: Pixels,
    window_height: Pixels,
    state: &GameDiagnosticsState,
) -> Option<AnyElement> {
    let report = state.pending.as_ref()?;
    let selection = state.options;
    let page = if state.awaiting_sensitive_confirmation {
        panel::Page::Confirm(if !selection.redact_text && selection.include_dumps {
            t!("GameCrash.ui.riskBoth")
        } else if !selection.redact_text {
            t!("GameCrash.ui.riskRaw")
        } else {
            t!("GameCrash.ui.riskDump")
        })
    } else {
        match state.page {
            ReportPage::Overview => panel::Page::Overview {
                first: findings(report).first().map(displayed_finding),
                count: state.history.len(),
            },
            ReportPage::Technical => panel::Page::Technical {
                other_findings: findings(report)
                    .iter()
                    .skip(1)
                    .map(displayed_finding)
                    .collect(),
                facts: session_facts(report),
                evidence: forensic_lines(report)
                    .into_iter()
                    .chain(session_notes(report))
                    .collect(),
            },
            ReportPage::History => panel::Page::History(
                state
                    .history
                    .iter()
                    .map(|r| panel::Entry {
                        id: r.id.clone(),
                        version: format!("{} · {}", r.version, r.platform),
                        date: r.started_at.format("%Y-%m-%d %H:%M UTC").to_string(),
                        selected: r.id == report.id,
                    })
                    .collect(),
            ),
            ReportPage::Export => {
                let options = [
                    (
                        ExportField::Launcher,
                        t!("GameCrash.ui.launcherTitle"),
                        t!("GameCrash.ui.launcherDesc"),
                    ),
                    (
                        ExportField::Game,
                        t!("GameCrash.ui.gameTitle"),
                        t!("GameCrash.ui.gameDesc"),
                    ),
                    (
                        ExportField::Extensions,
                        t!("GameCrash.ui.modsTitle"),
                        t!("GameCrash.ui.modsDesc"),
                    ),
                    #[cfg(target_os = "windows")]
                    (
                        ExportField::Windows,
                        t!("GameCrash.ui.werTitle"),
                        t!("GameCrash.ui.werDesc"),
                    ),
                    (
                        ExportField::Dumps,
                        t!("GameCrash.ui.dumpTitle"),
                        t!("GameCrash.ui.dumpDesc"),
                    ),
                    (
                        ExportField::Redact,
                        t!("GameCrash.ui.redactTitle"),
                        t!("GameCrash.ui.redactDesc"),
                    ),
                ]
                .into_iter()
                .map(|(field, name, hint)| (field, name, hint, field.checked(selection)))
                .collect();
                panel::Page::Export {
                    options,
                    raw: !selection.redact_text,
                    busy: state.exporting,
                    can_export: selection.includes_any(),
                    status: state.export_status.clone(),
                    location: state.export_location.clone(),
                }
            }
        }
    };

    let title = match report.kind {
        ExitKind::RunnerFailure => t!("GameCrash.ui.title.runner"),
        ExitKind::Unknown => t!("GameCrash.ui.title.unknown"),
        ExitKind::ConfirmedCrash => t!("GameCrash.ui.title.confirmed"),
        _ => t!("GameCrash.ui.title.unexpected"),
    };
    let meta = format!(
        "{} · {} · PID {}",
        report.version, report.platform, report.pid
    );
    let id = report.id.clone();
    let body = panel::surface(
        colors,
        size(window_width, window_height),
        id.clone(),
        title,
        meta,
        page,
        std::rc::Rc::new(move |action, cx| dispatch(&id, action, cx)),
    );
    if crate::core::ui_prefs::reduced_motion() {
        Some(modal::animated_layer(body, colors.backdrop, 1.0, true).into_any_element())
    } else {
        Some(modal::layer(body, colors.backdrop))
    }
}
