//! Same-parent retained lifecycle stress. Every attached row is an actual GPUI view.
use crate::retained::{CountedDiv, Counter, Counts, record};
use gpui::{App, Context, Entity, IntoElement, Render, Window, div, prelude::*, px, rgb};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Operation {
    #[default]
    Patch,
    Replace,
    RemoveInsert,
    Reorder,
    Bounds,
    Mixed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Options {
    pub operation: Operation,
    #[serde(default, skip_serializing_if = "ParentUpdate::is_none")]
    parent_update: ParentUpdate,
    pub count: usize,
    pub spread: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ParentUpdate {
    #[default]
    None,
    Paint,
    Resize,
}

impl ParentUpdate {
    fn is_none(&self) -> bool { *self == Self::None }
}

impl Default for Options {
    fn default() -> Self {
        Self { operation: Operation::Patch, parent_update: ParentUpdate::None, count: 1, spread: false }
    }
}

impl Options {
    pub(crate) fn parse(&mut self, key: &str, value: &str) -> anyhow::Result<bool> {
        match key {
            "--siblings-operation" => self.operation = match value {
                "patch" => Operation::Patch,
                "replace" => Operation::Replace,
                "remove-insert" => Operation::RemoveInsert,
                "reorder" => Operation::Reorder,
                "bounds" => Operation::Bounds,
                "mixed" => Operation::Mixed,
                _ => anyhow::bail!("unknown siblings operation {value}"),
            },
            "--siblings-parent-update" => self.parent_update = match value {
                "none" => ParentUpdate::None,
                "paint" => ParentUpdate::Paint,
                "resize" => ParentUpdate::Resize,
                _ => anyhow::bail!("siblings parent update must be none, paint or resize"),
            },
            "--siblings-count" => {
                self.count = value.parse()?;
                anyhow::ensure!(matches!(self.count, 1 | 4 | 16), "siblings count must be 1, 4 or 16");
            }
            "--siblings-pattern" => self.spread = match value {
                "cluster" => false,
                "spread" => true,
                _ => anyhow::bail!("siblings pattern must be cluster or spread"),
            },
            _ => return Ok(false),
        }
        Ok(true)
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Operations {
    patch: usize,
    replace: usize,
    remove: usize,
    insert: usize,
    reorder_pairs: usize,
    bounds: usize,
}

#[derive(Clone, Copy, Default)]
struct Model {
    serial: usize,
    ticks: usize,
    tall: bool,
}

struct Row {
    model: Model,
    counter: Counter,
}

impl Row {
    fn mount(model: Model, counter: &Counter, cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self { model, counter: counter.clone() })
    }
}

impl Render for Row {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        record(&self.counter, |c| c.rebuilt += 1);
        let Model { serial, ticks, tall } = self.model;
        CountedDiv {
            inner: div()
                .flex_none()
                .flex()
                .items_center()
                .gap_4()
                .px_2()
                .h(px(if tall { 24. } else { 18. }))
                .bg(rgb(match (serial % 2 == 0, ticks % 2 == 0) {
                    (true, true) => 0x202e42, (false, true) => 0x27384f,
                    (true, false) => 0x274f63, (false, false) => 0x3b4668,
                }))
                .child(div().w(px(80.)).child(format!("R{serial:06}")))
                .child(div().w(px(72.)).child(format!("{:05}", ticks % 100_000)))
                .child("GPUI   ·   native sibling row"),
            counter: self.counter.clone(),
        }
    }
}

pub(crate) struct Parent {
    rows: Vec<Entity<Row>>,
    rebuilds: usize,
    parent_update: ParentUpdate,
    parent_odd: bool,
}

impl Render for Parent {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.rebuilds += 1;
        // A single ordered child list; no virtualization, placeholders or offscreen filtering.
        let root = div().flex().flex_col().w_full().children(self.rows.iter().cloned());
        if self.parent_update.is_none() { return root; }
        // This absolute overlay follows the rows in paint order. It does
        // not participate in sizing any row or in ordinary child indices.
        let root = if self.parent_update == ParentUpdate::Resize && self.parent_odd {
            root.w(gpui::relative(0.96))
        } else {
            root
        };
        root.relative().child(div().absolute().left(px(0.)).top(px(0.)).bottom(px(0.)).w(px(2.))
            .bg(rgb(if self.parent_odd { 0x78baf7 } else { 0x566793 })))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Report {
    pub expected_rows: usize,
    pub mounted_min: usize,
    pub mounted_max: usize,
    pub scene_checks: usize,
    pub scene_transitions: usize,
    pub callbacks: Counts,
    pub warmup_callbacks: Counts,
    pub parent_rebuilt: usize,
    pub mutation_digest: u64,
    operations: Operations,
}

pub(crate) struct Workspace {
    options: Options,
    total: usize,
    parent: Entity<Parent>,
    counter: Counter,
    counter_start: Counts,
    cut: Option<usize>,
    detached: Vec<(usize, Entity<Row>)>,
    parent_start: usize,
    parent_sample: usize,
    step: usize,
    serial: usize,
    counters: Operations,
    digest: u64,
    min: usize,
    max: usize,
    scene_checks: usize,
    scene_transitions: usize,
}

impl Workspace {
    pub(crate) fn new(options: Options, load: usize, cx: &mut App) -> Self {
        let total = 1024 * load;
        let counter = Counter::default();
        let rows = (0..total)
            .map(|serial| Row::mount(Model { serial, ..Model::default() }, &counter, cx))
            .collect();
        Self {
            options, total, counter,
            parent: cx.new(|_| Parent { rows, rebuilds: 0, parent_update: options.parent_update, parent_odd: false }),
            counter_start: Counts::default(), cut: None,
            detached: Vec::with_capacity(options.count),
            parent_start: 0, parent_sample: 0, step: 0, serial: total,
            counters: Operations::default(), digest: 0, min: total, max: total,
            scene_checks: 0, scene_transitions: 0,
        }
    }

    pub(crate) fn render(&self) -> Entity<Parent> {
        self.parent.clone()
    }

    pub(crate) fn start_measurement(&mut self, cx: &App) {
        self.cut = Some(self.step);
        self.counter_start = self.counter.get();
        self.parent_start = self.parent.read(cx).rebuilds;
        let current = self.parent.read(cx).rows.len();
        self.min = current;
        self.max = current;
    }

    pub(crate) fn note_scene(&mut self, changed: bool) {
        self.scene_checks += 1;
        self.scene_transitions += usize::from(changed);
    }

    pub(crate) fn measure_finished_frame(&mut self, cx: &App) {
        self.parent_sample = self.parent.read(cx).rebuilds;
    }

    pub(crate) fn advance(&mut self, cx: &mut App) {
        let op = if !self.detached.is_empty() {
            Operation::RemoveInsert
        } else if self.options.operation == Operation::Mixed {
            [Operation::Patch, Operation::Replace, Operation::RemoveInsert,
                Operation::RemoveInsert, Operation::Reorder, Operation::Bounds][self.step % 6]
        } else {
            self.options.operation
        };
        // At least one visibly changing row for the full-Scene oracle. The
        // spread stream also reaches the far end of the full-size parent.
        let step = self.step;
        let n = self.options.count;
        let total = self.total;
        let first = step.wrapping_mul(3) % 7;
        let indices = (0..n).map(|i| {
            if self.options.spread { first + i * (total - 16) / n } else { first + i }
        });
        let mut tapped = 0usize;
        let mut apply_digest = |index: usize, model: Model| {
            tapped += 1;
            self.digest = self.digest.rotate_left(9).wrapping_mul(157)
                ^ index as u64 ^ (model.serial as u64).rotate_left(13)
                ^ (model.ticks as u64).rotate_left(27) ^ u64::from(model.tall);
        };
        let mut changed = [0; 6];
        if matches!(op, Operation::Patch | Operation::Bounds) {
            for index in indices {
                let row = self.parent.read(cx).rows[index].clone();
                row.update(cx, |row, cx| {
                    if op == Operation::Patch {
                        row.model.ticks += 1;
                    } else {
                        row.model.tall = !row.model.tall;
                    }
                    apply_digest(index, row.model);
                    cx.notify();
                });
            }
            changed[if op == Operation::Patch { 0 } else { 5 }] = n;
        } else {
            self.parent.update(cx, |parent, cx| {
                match op {
                    Operation::Replace => {
                        for index in indices {
                            let old = parent.rows[index].read(cx).model;
                            let model = Model { serial: self.serial, ticks: old.ticks + 1, tall: old.tall };
                            self.serial += 1;
                            parent.rows[index] = Row::mount(model, &self.counter, cx);
                            apply_digest(index, model);
                        }
                        changed[1] = n;
                    }
                    Operation::RemoveInsert if self.detached.is_empty() => {
                        for index in indices.rev() {
                            let row = parent.rows.remove(index);
                            apply_digest(index, row.read(cx).model);
                            self.detached.push((index, row));
                        }
                        changed[2] = n;
                    }
                    Operation::RemoveInsert => {
                        for (index, row) in self.detached.drain(..).rev() {
                            apply_digest(index, row.read(cx).model);
                            parent.rows.insert(index, row);
                        }
                        changed[3] = n;
                    }
                    Operation::Reorder => {
                        for index in indices {
                            // Nonadjacent swap keeps true distinct identities;
                            // paired positions never overlap each other.
                            let partner = index + 16;
                            parent.rows.swap(index, partner);
                            apply_digest(index, parent.rows[index].read(cx).model);
                            apply_digest(partner, parent.rows[partner].read(cx).model);
                        }
                        changed[4] = n;
                    }
                    _ => unreachable!(),
                }
                cx.notify();
            });
        }
        if !self.options.parent_update.is_none() {
            self.parent.update(cx, |parent, cx| {
                parent.parent_odd = !parent.parent_odd;
                cx.notify();
            });
            self.digest = self.digest.rotate_left(11) ^ (0x9e37 + (step % 2) as u64);
        }
        self.step += 1;
        let attached = self.parent.read(cx).rows.len();
        if self.cut.is_some() {
            self.min = self.min.min(attached);
            self.max = self.max.max(attached);
            self.counters.patch += changed[0];
            self.counters.replace += changed[1];
            self.counters.remove += changed[2];
            self.counters.insert += changed[3];
            self.counters.reorder_pairs += changed[4];
            self.counters.bounds += changed[5];
        }
        record(&self.counter, |c| c.changed += tapped);
    }

    pub(crate) fn report(&self) -> Report {
        Report {
            expected_rows: self.total,
            mounted_min: self.min,
            mounted_max: self.max,
            scene_checks: self.scene_checks,
            scene_transitions: self.scene_transitions,
            callbacks: self.counter.get().since(self.counter_start),
            warmup_callbacks: self.counter_start,
            parent_rebuilt: self.parent_sample.saturating_sub(self.parent_start),
            mutation_digest: self.digest,
            operations: self.counters,
        }
    }

    pub(crate) fn report_valid(&self) -> bool {
        let m = self.options;
        let attached_min = if matches!(m.operation, Operation::RemoveInsert | Operation::Mixed) {
            self.total - m.count
        } else {
            self.total
        };
        // The cold frame processed all rows, and only an explicit removal
        // may alter the number attached to the actual parent.
        self.counter_start.rebuilt >= self.total
            && self.counter_start.painted >= self.total
            && self.min >= attached_min && self.max == self.total
            && self.counter.get().changed > self.counter_start.changed
    }
}
