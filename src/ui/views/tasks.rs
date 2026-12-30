use crate::tasks::TaskStage;
use crate::tasks::task_manager::{self, TaskSnapshot};
use gpui::{Context, RenderFingerprint, SharedString, Subscription, Timer};
use std::collections::HashMap;
use std::collections::HashSet;
use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

mod data;
#[cfg(test)]
mod disclosure_tests;
mod render;
pub(crate) use render::preview_task_details;

pub use render::render_overlay;

const MAX_RENDER_ACTIVE_TASKS: usize = 12;
const MAX_FINISHED_TASKS_IN_LIST: usize = 120;
const MAX_RENDER_FINISHED_TASKS: usize = 20;
const DISABLE_TASKS_PAGE_LAYOUT_NOTIFY: bool = false;
// 动画时长与 render/card.rs 的弹簧窗口对齐（spring_smooth ≈ 640ms 稳定，
// spring_snappy ≈ 600ms 稳定），清理定时器不能早于弹簧收敛。
const TASK_CARD_ENTER_ANIMATION_MS: u64 = 640;
const TASK_CARD_EXIT_ANIMATION_MS: u64 = 600;

pub struct TasksPageView {
    _subscriptions: Vec<Subscription>,
    confirm_dialog: Option<TaskConfirmDialog>,
    details_task: Option<Arc<str>>,
    expanded_workflows: HashSet<Arc<str>>,
    task_snapshots: HashMap<Arc<str>, Arc<TaskSnapshot>>,
    dismissed_completed: HashMap<Arc<str>, u64>,
    render_model: TasksPageRenderModel,
    filter: TaskFilter,
    card_motions: HashMap<Arc<str>, TaskCardMotionState>,
    pending_exit_motions: HashMap<Arc<str>, TaskCardMotionKind>,
    transition_cards: HashMap<Arc<str>, TaskTransitionCard>,
    motion_sequence: u64,
    active: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum TaskFilter {
    #[default]
    All,
    Running,
    Paused,
    Completed,
    Cancelled,
}

impl TaskFilter {
    const OPTIONS: [Self; 5] = [
        Self::All,
        Self::Running,
        Self::Paused,
        Self::Completed,
        Self::Cancelled,
    ];

    fn includes(self, status: &str) -> bool {
        match self {
            Self::All => true,
            Self::Running => !is_terminal_task_status(status) && status != "paused",
            Self::Paused => status == "paused",
            Self::Completed => status == "completed",
            Self::Cancelled => status == "cancelled",
        }
    }
}

#[derive(Clone)]
pub(super) enum TaskConfirmAction {
    CancelTask,
    RemoveTask,
    ClearCompleted(Vec<(Arc<str>, u64)>),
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
    filtered_empty: bool,
    pub(super) signature: u64,
    pub(super) active: Vec<TaskCardViewModel>,
    pub(super) finished: Vec<TaskCardViewModel>,
}

impl TasksPageRenderModel {
    fn loading() -> Self {
        Self {
            loading: true,
            filtered_empty: false,
            signature: 0,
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
    crate::ui::state::i18n::global_i18n()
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
    filtered_empty: bool,
    active: &[TaskCardViewModel],
    finished: &[TaskCardViewModel],
) -> u64 {
    let mut hasher = RenderFingerprint::new();
    filtered_empty.hash(&mut hasher);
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

fn build_render_model_from_snapshots(
    snapshots: impl IntoIterator<Item = Arc<TaskSnapshot>>,
    filter: TaskFilter,
) -> TasksPageRenderModel {
    let snapshots: Vec<Arc<TaskSnapshot>> = snapshots.into_iter().collect();
    let snapshot_lists = task_manager::render_snapshots_from(
        snapshots
            .iter()
            .filter(|snapshot| filter.includes(snapshot.status.as_ref()))
            .cloned(),
        MAX_RENDER_ACTIVE_TASKS,
        MAX_FINISHED_TASKS_IN_LIST,
        MAX_RENDER_FINISHED_TASKS,
    );

    let mut has_visible_root = false;
    let mut by_parent: HashMap<Arc<str>, Vec<&Arc<TaskSnapshot>>> = HashMap::new();
    for snapshot in &snapshots {
        if snapshot.visibility == task_manager::TaskVisibility::Visible {
            if let Some(parent_id) = snapshot.parent_id.as_ref() {
                by_parent
                    .entry(parent_id.clone())
                    .or_default()
                    .push(snapshot);
            } else {
                has_visible_root = true;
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
        // A multi-file runtime package reports actual bytes across all files, not
        // the percentage of whichever sibling last updated.
        let transfer_bytes = by_parent.get(&snapshot.id).and_then(|children| {
            if snapshot.stage != TaskStage::DOWNLOADING_PROTON_GDK || children.is_empty() {
                return None;
            }
            children.iter().try_fold((0u64, 0u64), |(done, total), child| {
                let size = child.total.filter(|n| *n > 0)?;
                Some((done.checked_add(child.done.min(size))?, total.checked_add(size)?))
            })
        });
        if let Some((done, total)) = transfer_bytes {
            let percent = 100.0 * done as f64 / total as f64;
            model.done = done;
            model.total = Some(total);
            model.percent = Some(percent);
            model.percent_basis_points = Some((percent * 100.0).round() as u16);
        } else if let Some(child) = mirrored {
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
    // Show All must reveal a real row. Hidden, dismissed and child tasks don't count.
    let filtered_empty =
        filter != TaskFilter::All && has_visible_root && active.is_empty() && finished.is_empty();
    let signature = compute_render_model_signature(filtered_empty, &active, &finished);

    TasksPageRenderModel {
        loading: false,
        filtered_empty,
        signature,
        active,
        finished,
    }
}

fn is_terminal_task_status(status: &str) -> bool {
    matches!(status, "completed" | "cancelled" | "error")
}

fn is_clearable_completion(snapshot: &TaskSnapshot) -> bool {
    snapshot.visibility == task_manager::TaskVisibility::Visible
        && snapshot.parent_id.is_none()
        && snapshot.status.as_ref() == "completed"
}

impl TasksPageView {
    pub(super) fn local_render_model(&self) -> TasksPageRenderModel {
        build_render_model_from_snapshots(
            self.task_snapshots
                .values()
                .filter(|snapshot| {
                    self.dismissed_completed.get(snapshot.id.as_ref()) != Some(&snapshot.sequence)
                })
                .cloned(),
            self.filter,
        )
    }

    pub(super) fn refresh_task_snapshots(&mut self) {
        self.task_snapshots = task_manager::snapshot_arcs_map();
        self.expanded_workflows.retain(|id| self.task_snapshots.contains_key(id));
        self.dismissed_completed.retain(|id, sequence| {
            self.task_snapshots.get(id).is_some_and(|snapshot| {
                is_clearable_completion(snapshot) && snapshot.sequence == *sequence
            })
        });
    }

    pub(super) fn apply_task_snapshot(&mut self, snapshot: Arc<TaskSnapshot>) -> bool {
        if snapshot.visibility == task_manager::TaskVisibility::Hidden {
            return self.remove_task_snapshot(snapshot.id.as_ref());
        }

        let current = self.task_snapshots.get(snapshot.id.as_ref());
        if current.is_some_and(|current| current.sequence > snapshot.sequence) {
            return false;
        }

        let dismissal_expired = self
            .dismissed_completed
            .get(snapshot.id.as_ref())
            .is_some_and(|sequence| *sequence != snapshot.sequence);
        if dismissal_expired {
            self.dismissed_completed.remove(snapshot.id.as_ref());
        }
        let affects_render_model = dismissal_expired
            || snapshot.parent_id.is_some()
            || current.is_none_or(|current| {
                self.filter.includes(current.status.as_ref())
                    != self.filter.includes(snapshot.status.as_ref())
                    || is_terminal_task_status(current.status.as_ref())
                        != is_terminal_task_status(snapshot.status.as_ref())
                    || self.render_model_contains_task(&snapshot.id)
            });
        self.task_snapshots.insert(snapshot.id.clone(), snapshot);
        affects_render_model
    }

    pub(super) fn remove_task_snapshot(&mut self, task_id: &str) -> bool {
        self.dismissed_completed.remove(task_id);
        let removed = self.task_snapshots.remove(task_id).is_some();
        // Removing the last filtered-out task also changes the empty view's action.
        removed && (self.render_model.filtered_empty || self.render_model_contains_task(task_id))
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
        if self.render_model.signature == next_render_model.signature {
            return;
        }

        let previous_models = visible_task_models(&self.render_model);
        let next_models = visible_task_models(&next_render_model);
        let next_visible_ids: HashSet<_> = next_models.keys().cloned().collect();

        for (task_id, next_model) in &next_models {
            if is_terminal_task_status(next_model.status.as_ref()) {
                // Expose the terminal state and retry immediately; no pulse or cleanup timer.
                self.card_motions.remove(task_id.as_ref());
            } else if !previous_models.contains_key(task_id.as_ref()) {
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

            if self.pending_exit_motions.contains_key(task_id.as_ref()) {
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

    pub(super) fn select_filter(&mut self, filter: TaskFilter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            self.card_motions.clear();
            self.transition_cards.clear();
            self.pending_exit_motions.clear();
            self.render_model = self.local_render_model();
            self.notify_task_layout(cx);
        }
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

    pub(super) fn schedule_exit_motion(&mut self, task_id: Arc<str>) {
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

    #[::core::prelude::v1::test]
    fn status_filters_keep_history_and_errors_distinct() {
        assert!(TaskFilter::All.includes("error"));
        assert!(!TaskFilter::Completed.includes("error"));
        assert!(TaskFilter::Completed.includes("completed"));
        assert!(TaskFilter::Cancelled.includes("cancelled"));
        assert!(TaskFilter::Paused.includes("paused"));
        assert!(TaskFilter::Running.includes("queued"));
        assert!(TaskFilter::Running.includes("pausing"));
        assert!(!TaskFilter::Running.includes("paused"));
        assert!(!TaskFilter::Running.includes("completed"));
    }

    #[::core::prelude::v1::test]
    fn filtered_empty_requires_a_row_that_show_all_can_reveal() {
        let mut task = TaskSnapshot {
            id: "task".into(),
            title: "test".into(),
            detail: None,
            stage: TaskStage::RUNNING,
            total: None,
            done: 0,
            speed_bytes_per_sec: 0.,
            eta: "unknown".into(),
            percent: None,
            status: "running".into(),
            cancel_requested: false,
            message: None,
            supports_pause: true,
            visualization: None,
            started_at_unix: 1,
            last_update_unix: 1,
            sequence: 1,
            visibility: task_manager::TaskVisibility::Visible,
            parent_id: None,
            task_type: task_manager::TaskType::Operation,
            generic_title: false,
        };
        // The tiny finished archive must not make a large pending archive appear 100%.
        let mut parent = task.clone();
        parent.id = "bundle".into();
        parent.stage = TaskStage::DOWNLOADING_PROTON_GDK;
        parent.task_type = task_manager::TaskType::Workflow;
        let mut small = task.clone();
        small.id = "small".into();
        small.parent_id = Some(parent.id.clone());
        small.status = "completed".into();
        small.done = 10;
        small.total = Some(10);
        let mut large = small.clone();
        large.id = "large".into();
        large.status = "running".into();
        large.done = 20;
        large.total = Some(90);
        let grouped = build_render_model_from_snapshots(
            [parent, small, large].map(Arc::new), TaskFilter::All,
        );
        assert_eq!(grouped.active.len(), 1);
        assert_eq!(grouped.active[0].children.len(), 2);
        assert_eq!(grouped.active[0].percent, Some(30.0));
        let empty = build_render_model_from_snapshots([], TaskFilter::Paused);
        let model = |task: &TaskSnapshot, filter| {
            build_render_model_from_snapshots([Arc::new(task.clone())], filter)
        };
        let filtered = model(&task, TaskFilter::Paused);
        assert!(!empty.filtered_empty);
        assert!(filtered.filtered_empty);
        assert_ne!(filtered.signature, empty.signature);
        assert_eq!(model(&task, TaskFilter::All).active.len(), 1);

        task.parent_id = Some("workflow".into());
        assert!(!model(&task, TaskFilter::Paused).filtered_empty);
        task.parent_id = None;
        task.visibility = task_manager::TaskVisibility::Hidden;
        assert!(!model(&task, TaskFilter::Paused).filtered_empty);
        task.visibility = task_manager::TaskVisibility::Visible;
        task.status = "paused".into();
        assert!(!model(&task, TaskFilter::Paused).filtered_empty);
        assert!(model(&task, TaskFilter::Running).filtered_empty);
    }

    #[::core::prelude::v1::test]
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
