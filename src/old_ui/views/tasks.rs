use crate::tasks::TaskStage;
use crate::tasks::task_manager::{self, TaskSnapshot};
use gpui::{Context, RenderFingerprint, SharedString, Subscription, Timer};
use std::collections::HashMap;
use std::collections::HashSet;
use std::hash::Hash;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod data;
mod render;

pub use render::render_overlay;

const MAX_RENDER_ACTIVE_TASKS: usize = 12;
const MAX_FINISHED_TASKS_IN_LIST: usize = 120;
const MAX_RENDER_FINISHED_TASKS: usize = 20;
const DISABLE_TASKS_PAGE_LAYOUT_NOTIFY: bool = false;
// 动画时长与 render/card.rs 的弹簧窗口对齐（spring_smooth ≈ 640ms 稳定，
// spring_snappy ≈ 600ms 稳定），清理定时器不能早于弹簧收敛。
const TASK_CARD_ENTER_ANIMATION_MS: u64 = 640;
const TASK_CARD_COMPLETE_ANIMATION_MS: u64 = 640;
const TASK_CARD_WARNING_ANIMATION_MS: u64 = 640;
const TASK_CARD_EXIT_ANIMATION_MS: u64 = 600;
const TASK_FINISHED_HOLD_COMPLETED_MS: u64 = 1_200;
const TASK_FINISHED_HOLD_CANCELLED_BY_USER_MS: u64 = 400;
const TASK_FINISHED_HOLD_TERMINAL_DEFAULT_MS: u64 = 800;

pub struct TasksPageView {
    _subscriptions: Vec<Subscription>,
    confirm_dialog: Option<TaskConfirmDialog>,
    task_snapshots: HashMap<Arc<str>, Arc<TaskSnapshot>>,
    render_model: TasksPageRenderModel,
    card_motions: HashMap<Arc<str>, TaskCardMotionState>,
    finished_hold_until: HashMap<Arc<str>, Instant>,
    hidden_finished_ids: HashSet<Arc<str>>,
    user_cancelled_ids: HashSet<Arc<str>>,
    pending_exit_motions: HashMap<Arc<str>, TaskCardMotionKind>,
    transition_cards: HashMap<Arc<str>, TaskTransitionCard>,
    motion_sequence: u64,
    active: bool,
}

#[derive(Clone)]
pub(super) enum TaskConfirmAction {
    CancelTask,
    RemoveTask,
    DeleteDownloadFile,
}

#[derive(Clone)]
struct TaskConfirmDialog {
    task_id: Arc<str>,
    title: SharedString,
    description: SharedString,
    action: TaskConfirmAction,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskCardMotionKind {
    Enter,
    Complete,
    Warn,
    Exit,
}

#[derive(Clone)]
struct TaskCardMotionState {
    kind: TaskCardMotionKind,
    sequence: u64,
}

#[derive(Clone)]
pub(super) struct TaskTransitionCard {
    model: TaskCardViewModel,
    motion: TaskCardMotionKind,
    sequence: u64,
}

/// Normalized progress data for a single worker thread, used by the segmented
/// progress bar renderer.
#[derive(Clone, PartialEq)]
pub(super) struct ThreadSegment {
    pub(super) active: bool,
    /// Normalized start position of this work unit in the file (0.0–1.0).
    pub(super) start_offset: f32,
    /// Normalized width of this work unit relative to the file (0.0–1.0).
    pub(super) width_fraction: f32,
    /// Fraction of this work unit that is done (0.0–1.0).
    pub(super) progress: f32,
}

#[derive(Clone, PartialEq)]
pub(super) struct DownloadedRangeSegment {
    pub(super) start_offset: f32,
    pub(super) width_fraction: f32,
}

#[derive(Clone, PartialEq)]
pub(super) struct TaskCardViewModel {
    pub(super) id: Arc<str>,
    pub(super) title: Arc<str>,
    pub(super) detail: Option<Arc<str>>,
    pub(super) stage: TaskStage,
    pub(super) status: Arc<str>,
    pub(super) worker_total: Option<u32>,
    pub(super) worker_active: Option<u32>,
    pub(super) speed_text: Option<Arc<str>>,
    pub(super) eta_text: Option<Arc<str>>,
    pub(super) message: Option<Arc<str>>,
    pub(super) percent_basis_points: Option<u16>,
    pub(super) started_at_unix: u64,
    pub(super) last_update_unix: u64,
    pub(super) can_pause: bool,
    pub(super) can_cancel: bool,
    pub(super) can_remove: bool,
    pub(super) done: u64,
    pub(super) total: Option<u64>,
    pub(super) percent: Option<f64>,
    pub(super) speed_bytes_per_sec: f64,
    pub(super) downloaded_segments: Option<Vec<DownloadedRangeSegment>>,
    /// Per-worker-thread progress segments; empty when the task has no thread breakdown.
    pub(super) thread_segments: Vec<ThreadSegment>,
    pub(super) task_type: task_manager::TaskType,
    pub(super) children: Vec<TaskChildViewModel>,
}

#[derive(Clone, PartialEq)]
pub(super) struct TaskChildViewModel {
    pub(super) id: Arc<str>,
    pub(super) title: Arc<str>,
    pub(super) stage: TaskStage,
    pub(super) status: Arc<str>,
    pub(super) message: Option<Arc<str>>,
    pub(super) percent: Option<f64>,
    pub(super) speed_text: Option<Arc<str>>,
    pub(super) depth: usize,
    /// Segmented transfer visualization (multi-threaded downloads only).
    pub(super) downloaded_segments: Option<Vec<DownloadedRangeSegment>>,
    pub(super) thread_segments: Vec<ThreadSegment>,
}

#[derive(Clone)]
pub(super) struct TasksPageRenderModel {
    pub(super) loading: bool,
    pub(super) signature: u64,
    pub(super) total_count: usize,
    pub(super) active_total: usize,
    pub(super) finished_total: usize,
    pub(super) thread_total: usize,
    pub(super) active: Vec<TaskCardViewModel>,
    pub(super) finished: Vec<TaskCardViewModel>,
}

impl TasksPageRenderModel {
    fn loading() -> Self {
        Self {
            loading: true,
            signature: 0,
            total_count: 0,
            active_total: 0,
            finished_total: 0,
            thread_total: 0,
            active: Vec::new(),
            finished: Vec::new(),
        }
    }
}

/// Resolves a task stage to display text in the active locale.
///
/// Custom stage codes (plugins, external bridges) have no translation key and
/// fall back to the raw code so callers never display localized text as data.
pub(crate) fn task_stage_text(stage: &TaskStage) -> SharedString {
    let Some(key) = stage.label_key() else {
        return SharedString::from(stage.code().to_owned());
    };
    crate::old_ui::state::i18n::global_i18n()
        .lookup(key)
        .unwrap_or_else(|| SharedString::from(stage.code().to_owned()))
}

fn task_subject(snapshot: &TaskSnapshot) -> String {
    match snapshot.detail.as_deref() {
        Some(detail) if !detail.trim().is_empty() => {
            format!("{} {}", snapshot.title, detail.trim())
        }
        _ => snapshot.title.as_ref().to_owned(),
    }
}

fn non_empty_arc(text: Option<&Arc<str>>) -> Option<Arc<str>> {
    text.filter(|value| !value.trim().is_empty()).cloned()
}

fn format_task_speed(speed_bytes_per_sec: f64) -> Arc<str> {
    const KILOBYTE: f64 = 1024.0;
    const MEGABYTE: f64 = KILOBYTE * 1024.0;
    const GIGABYTE: f64 = MEGABYTE * 1024.0;

    let speed_text = if speed_bytes_per_sec < KILOBYTE {
        format!("{:.0} B/s", speed_bytes_per_sec.round())
    } else if speed_bytes_per_sec < MEGABYTE {
        format!(
            "{:.1} KB/s",
            (speed_bytes_per_sec / KILOBYTE * 10.0).round() / 10.0
        )
    } else if speed_bytes_per_sec < GIGABYTE {
        format!(
            "{:.1} MB/s",
            (speed_bytes_per_sec / MEGABYTE * 10.0).round() / 10.0
        )
    } else {
        format!(
            "{:.1} GB/s",
            (speed_bytes_per_sec / GIGABYTE * 10.0).round() / 10.0
        )
    };

    Arc::from(speed_text)
}

/// Builds the segmented transfer bars from a snapshot's visualization. Shared by
/// top-level cards and child rows: any task reporting `downloaded_ranges` shows
/// the segmented progress, not only downloads.
fn downloaded_segments_for(snapshot: &TaskSnapshot) -> Option<Vec<DownloadedRangeSegment>> {
    let file_total = snapshot.total.unwrap_or(0);
    snapshot
        .visualization
        .as_ref()
        .and_then(|visualization| visualization.downloaded_ranges.as_ref())
        .map(|ranges| {
            ranges
                .iter()
                .filter_map(|range| {
                    let start = range.start.min(file_total);
                    let end = range.end.min(file_total);
                    (start < end && file_total > 0).then(|| DownloadedRangeSegment {
                        start_offset: (start as f64 / file_total as f64) as f32,
                        width_fraction: ((end - start) as f64 / file_total as f64) as f32,
                    })
                })
                .collect()
        })
}

fn thread_segments_for(snapshot: &TaskSnapshot) -> Vec<ThreadSegment> {
    let file_total = snapshot.total.unwrap_or(0);
    snapshot
        .visualization
        .as_ref()
        .and_then(|vis| vis.threads.as_ref())
        .filter(|threads| !threads.is_empty() && file_total > 0)
        .map(|threads| {
            threads
                .iter()
                .map(|thread| {
                    let start_offset = (thread.start as f64 / file_total as f64) as f32;
                    let width_fraction = if thread.total > 0 {
                        (thread.total as f64 / file_total as f64) as f32
                    } else {
                        0.0
                    };
                    let progress = if thread.total > 0 {
                        (thread.done as f32 / thread.total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    ThreadSegment {
                        active: thread.active,
                        start_offset: start_offset.clamp(0.0, 1.0),
                        width_fraction: width_fraction.clamp(0.0, 1.0),
                        progress,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn build_task_card_model(snapshot: &TaskSnapshot) -> TaskCardViewModel {
    let display_title = if snapshot.generic_title {
        non_empty_arc(snapshot.detail.as_ref()).unwrap_or_else(|| snapshot.title.clone())
    } else {
        snapshot.title.clone()
    };

    let downloaded_segments = downloaded_segments_for(snapshot);
    let thread_segments = thread_segments_for(snapshot);

    TaskCardViewModel {
        id: snapshot.id.clone(),
        title: display_title,
        detail: non_empty_arc(snapshot.detail.as_ref()),
        stage: snapshot.stage.clone(),
        status: snapshot.status.clone(),
        worker_total: snapshot
            .visualization
            .as_ref()
            .and_then(|visualization| visualization.worker_total),
        worker_active: snapshot
            .visualization
            .as_ref()
            .and_then(|visualization| visualization.worker_active),
        speed_text: (snapshot.task_type != task_manager::TaskType::Workflow
            && snapshot.speed_bytes_per_sec > 0.0)
            .then(|| format_task_speed(snapshot.speed_bytes_per_sec)),
        eta_text: (snapshot.task_type != task_manager::TaskType::Workflow
            && snapshot.eta.as_ref() != "unknown")
            .then(|| snapshot.eta.clone()),
        message: non_empty_arc(snapshot.message.as_ref()),
        percent_basis_points: snapshot
            .percent
            .map(|value| (value.clamp(0.0, 100.0) * 100.0).round() as u16),
        started_at_unix: snapshot.started_at_unix,
        last_update_unix: snapshot.last_update_unix,
        // Pause toggles between running/paused; `pausing` is already mid-request
        // so the button stays available only for resume (toggle logic below).
        can_pause: snapshot.supports_pause
            && matches!(snapshot.status.as_ref(), "running" | "paused" | "pausing"),
        can_cancel: matches!(
            snapshot.status.as_ref(),
            "running" | "paused" | "pausing" | "cancelling" | "queued"
        ),
        can_remove: matches!(
            snapshot.status.as_ref(),
            "completed" | "cancelled" | "error"
        ),
        done: snapshot.done,
        total: snapshot.total,
        percent: snapshot.percent,
        speed_bytes_per_sec: snapshot.speed_bytes_per_sec,
        downloaded_segments,
        thread_segments,
        task_type: snapshot.task_type,
        children: Vec::new(),
    }
}

fn hash_optional_text(hasher: &mut RenderFingerprint, text: Option<&Arc<str>>) {
    match text {
        Some(text) => {
            true.hash(hasher);
            text.hash(hasher);
        }
        None => false.hash(hasher),
    }
}

fn hash_optional_f64(hasher: &mut RenderFingerprint, val: Option<f64>) {
    match val {
        Some(f) => {
            true.hash(hasher);
            f.to_bits().hash(hasher);
        }
        None => false.hash(hasher),
    }
}

fn hash_task_card_model(hasher: &mut RenderFingerprint, model: &TaskCardViewModel) {
    model.id.hash(hasher);
    model.title.hash(hasher);
    hash_optional_text(hasher, model.detail.as_ref());
    model.stage.hash(hasher);
    model.status.hash(hasher);
    model.worker_total.hash(hasher);
    model.worker_active.hash(hasher);
    hash_optional_text(hasher, model.speed_text.as_ref());
    hash_optional_text(hasher, model.eta_text.as_ref());
    hash_optional_text(hasher, model.message.as_ref());
    model.percent_basis_points.hash(hasher);
    model.started_at_unix.hash(hasher);
    model.last_update_unix.hash(hasher);
    model.can_pause.hash(hasher);
    model.can_cancel.hash(hasher);
    model.can_remove.hash(hasher);
    model.done.hash(hasher);
    model.total.hash(hasher);
    hash_optional_f64(hasher, model.percent);
    model.speed_bytes_per_sec.to_bits().hash(hasher);
    match &model.downloaded_segments {
        Some(segments) => {
            true.hash(hasher);
            segments.len().hash(hasher);
            for segment in segments {
                segment.start_offset.to_bits().hash(hasher);
                segment.width_fraction.to_bits().hash(hasher);
            }
        }
        None => false.hash(hasher),
    }
    model.task_type.hash(hasher);
    model.children.len().hash(hasher);
    for child in &model.children {
        child.id.hash(hasher);
        child.title.hash(hasher);
        child.stage.hash(hasher);
        child.status.hash(hasher);
        hash_optional_text(hasher, child.message.as_ref());
        hash_optional_f64(hasher, child.percent);
        hash_optional_text(hasher, child.speed_text.as_ref());
        child.depth.hash(hasher);
    }
    model.thread_segments.len().hash(hasher);
    for seg in &model.thread_segments {
        seg.active.hash(hasher);
        seg.start_offset.to_bits().hash(hasher);
        seg.width_fraction.to_bits().hash(hasher);
        seg.progress.to_bits().hash(hasher);
    }
}

fn compute_render_model_signature(
    loading: bool,
    active_total: usize,
    finished_total: usize,
    thread_total: usize,
    active: &[TaskCardViewModel],
    finished: &[TaskCardViewModel],
) -> u64 {
    let mut hasher = RenderFingerprint::new();
    loading.hash(&mut hasher);
    active_total.hash(&mut hasher);
    finished_total.hash(&mut hasher);
    thread_total.hash(&mut hasher);
    active.len().hash(&mut hasher);
    finished.len().hash(&mut hasher);
    for item in active {
        hash_task_card_model(&mut hasher, item);
    }
    for item in finished {
        hash_task_card_model(&mut hasher, item);
    }
    hasher.value()
}

pub(super) fn build_render_model() -> TasksPageRenderModel {
    build_render_model_from_snapshots(task_manager::snapshot_arcs())
}

fn append_child_models(
    parent_id: &str,
    depth: usize,
    by_parent: &HashMap<Arc<str>, Vec<&Arc<TaskSnapshot>>>,
    visited: &mut HashSet<Arc<str>>,
    output: &mut Vec<TaskChildViewModel>,
) {
    if let Some(children) = by_parent.get(parent_id) {
        for child in children {
            if !visited.insert(child.id.clone()) {
                continue;
            }
            output.push(TaskChildViewModel {
                id: child.id.clone(),
                title: child.title.clone(),
                stage: child.stage.clone(),
                status: child.status.clone(),
                message: non_empty_arc(child.message.as_ref()),
                percent: child.percent,
                speed_text: (child.speed_bytes_per_sec > 0.0)
                    .then(|| format_task_speed(child.speed_bytes_per_sec)),
                depth,
                downloaded_segments: downloaded_segments_for(child),
                thread_segments: thread_segments_for(child),
            });
            append_child_models(child.id.as_ref(), depth + 1, by_parent, visited, output);
        }
    }
}

pub(super) fn build_render_model_from_snapshots(
    snapshots: impl IntoIterator<Item = Arc<TaskSnapshot>>,
) -> TasksPageRenderModel {
    let snapshots: Vec<Arc<TaskSnapshot>> = snapshots.into_iter().collect();
    let snapshot_lists = task_manager::render_snapshots_from(
        snapshots.iter().cloned(),
        MAX_RENDER_ACTIVE_TASKS,
        MAX_FINISHED_TASKS_IN_LIST,
        MAX_RENDER_FINISHED_TASKS,
    );

    let active_total = snapshot_lists.active_total;
    let finished_total = snapshot_lists.finished_total;
    // Worker threads belong to leaf tasks (downloads etc.), not top-level cards.
    // Count active descendants too, without counting finished task worker pools.
    let thread_total = snapshots
        .iter()
        .filter(|snapshot| {
            snapshot.visibility == task_manager::TaskVisibility::Visible && !snapshot.is_terminal()
        })
        .filter_map(|snapshot| snapshot.visualization.as_ref())
        .map(|visualization| visualization.worker_total.unwrap_or(0) as usize)
        .sum();
    let mut by_parent: HashMap<Arc<str>, Vec<&Arc<TaskSnapshot>>> = HashMap::new();
    for snapshot in &snapshots {
        if snapshot.visibility == task_manager::TaskVisibility::Visible {
            if let Some(parent_id) = snapshot.parent_id.as_ref() {
                by_parent
                    .entry(parent_id.clone())
                    .or_default()
                    .push(snapshot);
            }
        }
    }
    for children in by_parent.values_mut() {
        children.sort_by(|left, right| {
            left.started_at_unix
                .cmp(&right.started_at_unix)
                .then_with(|| left.id.cmp(&right.id))
        });
    }
    let make_model = |snapshot: &Arc<TaskSnapshot>| {
        let mut model = build_task_card_model(snapshot);
        append_child_models(
            snapshot.id.as_ref(),
            0,
            &by_parent,
            &mut HashSet::new(),
            &mut model.children,
        );
        // A workflow card owns no transfer visualization of its own: mirror the
        // active child's percent so the parent bar tracks the live phase. The
        // segmented transfer bars stay on the child row that actually downloads
        // — the total task shows a plain percent bar.
        let mirrored = model
            .children
            .iter()
            .find(|child| {
                child.downloaded_segments.is_some()
                    && !is_terminal_task_status(child.status.as_ref())
            })
            .or_else(|| {
                model
                    .children
                    .iter()
                    .find(|child| !is_terminal_task_status(child.status.as_ref()))
            });
        if let Some(child) = mirrored {
            if child.percent.is_some() {
                model.percent = child.percent;
                model.percent_basis_points = model
                    .percent
                    .map(|value| (value.clamp(0.0, 100.0) * 100.0).round() as u16);
            }
        }
        model
    };
    let active: Vec<_> = snapshot_lists.active.iter().map(make_model).collect();
    let finished: Vec<_> = snapshot_lists.finished.iter().map(make_model).collect();
    let signature = compute_render_model_signature(
        false,
        active_total,
        finished_total,
        thread_total,
        &active,
        &finished,
    );

    TasksPageRenderModel {
        loading: false,
        signature,
        total_count: active_total + finished_total,
        active_total,
        finished_total,
        thread_total,
        active,
        finished,
    }
}

fn is_terminal_task_status(status: &str) -> bool {
    matches!(status, "completed" | "cancelled" | "error")
}

fn terminal_hold_duration_ms(status: &str, user_cancelled: bool) -> Option<u64> {
    match status {
        "completed" => Some(TASK_FINISHED_HOLD_COMPLETED_MS),
        "cancelled" => Some(if user_cancelled {
            TASK_FINISHED_HOLD_CANCELLED_BY_USER_MS
        } else {
            TASK_FINISHED_HOLD_TERMINAL_DEFAULT_MS
        }),
        // Failures stay visible until the user removes them so the full error
        // dialog remains discoverable after a background task finishes.
        "error" => None,
        _ => None,
    }
}

fn hold_deadline(now: Instant, status: &str, user_cancelled: bool) -> Option<Instant> {
    terminal_hold_duration_ms(status, user_cancelled)
        .map(|duration_ms| now + Duration::from_millis(duration_ms))
}

fn hold_deadline_from_update(
    now: Instant,
    now_unix_seconds: u64,
    last_update_unix: u64,
    status: &str,
    user_cancelled: bool,
) -> Option<Instant> {
    let duration_ms = terminal_hold_duration_ms(status, user_cancelled)?;
    let elapsed_ms = now_unix_seconds
        .saturating_sub(last_update_unix)
        .saturating_mul(1_000);
    let remaining_ms = duration_ms.saturating_sub(elapsed_ms);
    Some(now + Duration::from_millis(remaining_ms))
}

fn should_hide_finished(deadline: Option<Instant>, now: Instant) -> bool {
    deadline.is_some_and(|deadline| now >= deadline)
}

fn terminal_hold_elapsed(
    now_unix_seconds: u64,
    last_update_unix: u64,
    status: &str,
    user_cancelled: bool,
) -> bool {
    let Some(duration_ms) = terminal_hold_duration_ms(status, user_cancelled) else {
        return false;
    };
    now_unix_seconds
        .saturating_sub(last_update_unix)
        .saturating_mul(1_000)
        >= duration_ms
}

fn current_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn prune_terminal_visibility_state(
    visible_models: &HashMap<Arc<str>, TaskCardViewModel>,
    finished_hold_until: &mut HashMap<Arc<str>, Instant>,
    hidden_finished_ids: &mut HashSet<Arc<str>>,
    user_cancelled_ids: &mut HashSet<Arc<str>>,
    pending_exit_motions: &mut HashMap<Arc<str>, TaskCardMotionKind>,
) {
    finished_hold_until.retain(|task_id, _| {
        visible_models
            .get(task_id)
            .is_some_and(|model| is_terminal_task_status(model.status.as_ref()))
    });
    hidden_finished_ids.retain(|task_id| {
        visible_models
            .get(task_id)
            .is_some_and(|model| is_terminal_task_status(model.status.as_ref()))
    });
    user_cancelled_ids.retain(|task_id| {
        visible_models
            .get(task_id)
            .is_some_and(|model| model.status.as_ref() == "cancelled")
    });
    pending_exit_motions.retain(|task_id, _| {
        visible_models
            .get(task_id)
            .is_some_and(|model| is_terminal_task_status(model.status.as_ref()))
    });
}

impl TasksPageView {
    pub(super) fn local_render_model(&self) -> TasksPageRenderModel {
        build_render_model_from_snapshots(self.task_snapshots.values().cloned())
    }

    pub(super) fn refresh_task_snapshots(&mut self) {
        self.task_snapshots = task_manager::snapshot_arcs_map();
    }

    pub(super) fn apply_task_snapshot(&mut self, snapshot: Arc<TaskSnapshot>) -> bool {
        if snapshot.visibility == task_manager::TaskVisibility::Hidden {
            return self.remove_task_snapshot(snapshot.id.as_ref());
        }

        let current = self.task_snapshots.get(snapshot.id.as_ref());
        if current.is_some_and(|current| current.sequence > snapshot.sequence) {
            return false;
        }

        let affects_render_model = snapshot.parent_id.is_some()
            || current.is_none_or(|current| {
                is_terminal_task_status(current.status.as_ref())
                    != is_terminal_task_status(snapshot.status.as_ref())
                    || self.render_model_contains_task(&snapshot.id)
            });
        self.task_snapshots.insert(snapshot.id.clone(), snapshot);
        affects_render_model
    }

    pub(super) fn remove_task_snapshot(&mut self, task_id: &str) -> bool {
        let removed = self.task_snapshots.remove(task_id).is_some();
        removed && self.render_model_contains_task(task_id)
    }

    fn render_model_contains_task(&self, task_id: &str) -> bool {
        self.render_model
            .active
            .iter()
            .chain(&self.render_model.finished)
            .any(|task| {
                task.id.as_ref() == task_id
                    || task
                        .children
                        .iter()
                        .any(|child| child.id.as_ref() == task_id)
            })
            || self.transition_cards.contains_key(task_id)
    }

    pub(super) fn apply_render_model(
        &mut self,
        next_render_model: TasksPageRenderModel,
        cx: &mut Context<Self>,
    ) {
        let next_render_model = self.prepare_render_model(next_render_model);
        if self.render_model.signature == next_render_model.signature {
            return;
        }

        let previous_models = visible_task_models(&self.render_model);
        let next_models = visible_task_models(&next_render_model);
        let next_visible_ids: HashSet<_> = next_models.keys().cloned().collect();

        for (task_id, next_model) in &next_models {
            if let Some(previous_model) = previous_models.get(task_id.as_ref()) {
                if previous_model.status.as_ref() != next_model.status.as_ref()
                    && is_terminal_task_status(next_model.status.as_ref())
                {
                    self.schedule_terminal_visibility(task_id.clone(), next_model, cx);
                }
            } else if is_terminal_task_status(next_model.status.as_ref()) {
                self.schedule_terminal_visibility(task_id.clone(), next_model, cx);
            } else {
                self.schedule_card_motion(
                    task_id.clone(),
                    TaskCardMotionKind::Enter,
                    TASK_CARD_ENTER_ANIMATION_MS,
                    cx,
                );
            }
        }

        for (task_id, previous_model) in &previous_models {
            if next_visible_ids.contains(task_id.as_ref()) {
                continue;
            }

            if matches!(previous_model.status.as_ref(), "cancelled" | "cancelling")
                || self.pending_exit_motions.contains_key(task_id.as_ref())
            {
                let motion = self
                    .pending_exit_motions
                    .remove(task_id.as_ref())
                    .unwrap_or(TaskCardMotionKind::Exit);
                let transition_sequence = self.next_motion_sequence();
                self.transition_cards.insert(
                    task_id.clone(),
                    TaskTransitionCard {
                        model: previous_model.clone(),
                        motion,
                        sequence: transition_sequence,
                    },
                );
                self.schedule_transition_cleanup(
                    task_id.clone(),
                    transition_sequence,
                    TASK_CARD_EXIT_ANIMATION_MS,
                    cx,
                );
            }
        }

        self.render_model = next_render_model;
        self.notify_task_layout(cx);
    }

    pub(super) fn notify_task_layout(&self, cx: &mut Context<Self>) {
        if DISABLE_TASKS_PAGE_LAYOUT_NOTIFY {
            return;
        }

        if self.active {
            cx.notify();
        }
    }

    pub(super) fn task_motion_kind(&self, task_id: &str) -> Option<TaskCardMotionKind> {
        self.card_motions.get(task_id).map(|state| state.kind)
    }

    pub(super) fn transition_cards(&self) -> impl Iterator<Item = &TaskTransitionCard> {
        self.transition_cards.values()
    }

    pub(super) fn has_transition_cards(&self) -> bool {
        !self.transition_cards.is_empty()
    }

    pub(super) fn mark_user_cancelled(&mut self, task_id: Arc<str>) {
        self.user_cancelled_ids.insert(task_id);
    }

    fn schedule_card_motion(
        &mut self,
        task_id: Arc<str>,
        kind: TaskCardMotionKind,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let sequence = self.next_motion_sequence();
        self.card_motions
            .insert(task_id.clone(), TaskCardMotionState { kind, sequence });
        let task_id_for_cleanup = task_id.clone();
        cx.spawn(async move |handle, cx| -> anyhow::Result<()> {
            Timer::after(Duration::from_millis(duration_ms)).await;
            handle.update(cx, move |this, cx| {
                if this
                    .card_motions
                    .get(task_id_for_cleanup.as_ref())
                    .is_some_and(|state| state.sequence == sequence)
                {
                    this.card_motions.remove(task_id_for_cleanup.as_ref());
                    this.notify_task_layout(cx);
                }
            })?;
            Ok(())
        })
        .detach_logged(cx);
    }

    pub(super) fn schedule_exit_motion(
        &mut self,
        task_id: Arc<str>,
        _model: TaskCardViewModel,
        _cx: &mut Context<Self>,
    ) {
        self.pending_exit_motions
            .insert(task_id.clone(), TaskCardMotionKind::Exit);
    }

    fn schedule_transition_cleanup(
        &mut self,
        task_id: Arc<str>,
        sequence: u64,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let task_id_for_cleanup = task_id.clone();
        cx.spawn(async move |handle, cx| -> anyhow::Result<()> {
            Timer::after(Duration::from_millis(duration_ms)).await;
            handle.update(cx, move |this, cx| {
                if this
                    .transition_cards
                    .get(task_id_for_cleanup.as_ref())
                    .is_some_and(|entry| entry.sequence == sequence)
                {
                    this.transition_cards.remove(task_id_for_cleanup.as_ref());
                    this.pending_exit_motions
                        .remove(task_id_for_cleanup.as_ref());
                    this.notify_task_layout(cx);
                }
            })?;
            Ok(())
        })
        .detach_logged(cx);
    }

    fn prepare_render_model(
        &mut self,
        mut render_model: TasksPageRenderModel,
    ) -> TasksPageRenderModel {
        let raw_models = visible_task_models(&render_model);
        prune_terminal_visibility_state(
            &raw_models,
            &mut self.finished_hold_until,
            &mut self.hidden_finished_ids,
            &mut self.user_cancelled_ids,
            &mut self.pending_exit_motions,
        );

        let now_unix_seconds = current_unix_seconds();
        for model in &render_model.finished {
            if !is_terminal_task_status(model.status.as_ref())
                || self.finished_hold_until.contains_key(model.id.as_ref())
                || self.hidden_finished_ids.contains(model.id.as_ref())
            {
                continue;
            }

            let user_cancelled = self.user_cancelled_ids.contains(model.id.as_ref());
            if terminal_hold_elapsed(
                now_unix_seconds,
                model.last_update_unix,
                model.status.as_ref(),
                user_cancelled,
            ) {
                self.hidden_finished_ids.insert(model.id.clone());
                self.user_cancelled_ids.remove(model.id.as_ref());
                self.pending_exit_motions.remove(model.id.as_ref());
            }
        }

        render_model.finished.retain(|model| {
            !self.hidden_finished_ids.contains(model.id.as_ref())
                || !is_terminal_task_status(model.status.as_ref())
        });
        render_model.finished_total = render_model.finished.len();
        render_model.total_count = render_model.active_total + render_model.finished_total;
        render_model.signature = compute_render_model_signature(
            render_model.loading,
            render_model.active_total,
            render_model.finished_total,
            render_model.thread_total,
            &render_model.active,
            &render_model.finished,
        );
        render_model
    }

    fn schedule_terminal_visibility(
        &mut self,
        task_id: Arc<str>,
        model: &TaskCardViewModel,
        cx: &mut Context<Self>,
    ) {
        if self.finished_hold_until.contains_key(task_id.as_ref())
            || self.hidden_finished_ids.contains(task_id.as_ref())
        {
            return;
        }

        let user_cancelled = self.user_cancelled_ids.contains(task_id.as_ref());
        let now = Instant::now();
        let Some(deadline) = hold_deadline_from_update(
            now,
            current_unix_seconds(),
            model.last_update_unix,
            model.status.as_ref(),
            user_cancelled,
        ) else {
            return;
        };

        self.finished_hold_until.insert(task_id.clone(), deadline);
        if deadline <= now {
            self.schedule_finished_hide(task_id, deadline, cx);
            return;
        }

        let (motion_kind, duration_ms) = if model.status.as_ref() == "completed" {
            (
                TaskCardMotionKind::Complete,
                TASK_CARD_COMPLETE_ANIMATION_MS,
            )
        } else {
            (TaskCardMotionKind::Warn, TASK_CARD_WARNING_ANIMATION_MS)
        };
        self.schedule_card_motion(task_id.clone(), motion_kind, duration_ms, cx);
        self.schedule_finished_hide(task_id, deadline, cx);
    }

    fn schedule_finished_hide(
        &mut self,
        task_id: Arc<str>,
        deadline: Instant,
        cx: &mut Context<Self>,
    ) {
        let wait_duration = deadline.saturating_duration_since(Instant::now());
        let task_id_for_hide = task_id.clone();
        cx.spawn(async move |handle, cx| -> anyhow::Result<()> {
            Timer::after(wait_duration).await;
            handle.update(cx, move |this, cx| {
                if !should_hide_finished(
                    this.finished_hold_until
                        .get(task_id_for_hide.as_ref())
                        .copied(),
                    Instant::now(),
                ) {
                    return;
                }

                this.finished_hold_until.remove(task_id_for_hide.as_ref());
                this.hidden_finished_ids.insert(task_id_for_hide.clone());
                this.user_cancelled_ids.remove(task_id_for_hide.as_ref());
                this.pending_exit_motions
                    .insert(task_id_for_hide.clone(), TaskCardMotionKind::Exit);
                this.apply_render_model(this.local_render_model(), cx);
            })?;
            Ok(())
        })
        .detach_logged(cx);
    }

    fn next_motion_sequence(&mut self) -> u64 {
        self.motion_sequence = self.motion_sequence.saturating_add(1);
        self.motion_sequence
    }
}

fn visible_task_models(
    render_model: &TasksPageRenderModel,
) -> HashMap<Arc<str>, TaskCardViewModel> {
    let mut models =
        HashMap::with_capacity(render_model.active.len() + render_model.finished.len());
    for model in render_model
        .active
        .iter()
        .chain(render_model.finished.iter())
    {
        models.insert(model.id.clone(), model.clone());
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_model(task_id: &str, status: &str) -> TaskCardViewModel {
        TaskCardViewModel {
            id: Arc::from(task_id),
            title: Arc::from("Task"),
            detail: None,
            stage: TaskStage::DOWNLOADING,
            status: Arc::from(status),
            worker_total: None,
            worker_active: None,
            speed_text: None,
            eta_text: None,
            message: None,
            percent_basis_points: Some(5_000),
            started_at_unix: 1,
            last_update_unix: 1,
            can_pause: false,
            can_cancel: false,
            can_remove: true,
            done: 1,
            total: Some(2),
            percent: Some(50.0),
            speed_bytes_per_sec: 0.0,
            downloaded_segments: None,
            thread_segments: Vec::new(),
            task_type: task_manager::TaskType::Operation,
            children: Vec::new(),
        }
    }

    #[test]
    fn stale_terminal_task_deadline_has_no_remaining_hold_time() {
        let now = Instant::now();
        let deadline = hold_deadline_from_update(now, 12, 10, "completed", false).unwrap();

        assert_eq!(deadline.saturating_duration_since(now), Duration::ZERO);
    }

    #[test]
    fn terminal_hold_elapsed_uses_snapshot_update_time() {
        assert!(!terminal_hold_elapsed(11, 10, "completed", false));
        assert!(terminal_hold_elapsed(12, 10, "completed", false));
    }

    #[test]
    fn error_task_remains_visible_for_error_dialog() {
        assert_eq!(terminal_hold_duration_ms("error", false), None);
        assert!(!terminal_hold_elapsed(60, 10, "error", false));
    }

    #[test]
    fn stale_hidden_state_is_cleared_when_task_returns_active() {
        let task_id: Arc<str> = Arc::from("task-1");
        let mut finished_hold_until = HashMap::from([(task_id.clone(), Instant::now())]);
        let mut hidden_finished_ids = HashSet::from([task_id.clone()]);
        let mut user_cancelled_ids = HashSet::from([task_id.clone()]);
        let mut pending_exit_motions = HashMap::from([(task_id.clone(), TaskCardMotionKind::Exit)]);
        let visible_models = HashMap::from([(task_id.clone(), test_model("task-1", "running"))]);

        prune_terminal_visibility_state(
            &visible_models,
            &mut finished_hold_until,
            &mut hidden_finished_ids,
            &mut user_cancelled_ids,
            &mut pending_exit_motions,
        );

        assert!(finished_hold_until.is_empty());
        assert!(hidden_finished_ids.is_empty());
        assert!(user_cancelled_ids.is_empty());
        assert!(pending_exit_motions.is_empty());
    }

    #[test]
    fn unknown_non_terminal_status_remains_visible_as_active() {
        for status in [
            "ready",
            "queued",
            "initializing",
            "starting",
            "future-active-state",
        ] {
            assert!(
                !task_manager::is_terminal_status(status),
                "{status} must remain visible"
            );
        }
    }
}
