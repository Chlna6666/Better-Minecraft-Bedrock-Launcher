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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<usize>,
    pub spread: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    wrap_probe: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    regional_notify: bool,
}

fn disabled(enabled: &bool) -> bool { !enabled }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ParentUpdate {
    #[default]
    None,
    Paint,
    Resize,
    WidthSweep,
}

impl ParentUpdate {
    fn is_none(&self) -> bool { *self == Self::None }
}

impl Default for Options {
    fn default() -> Self {
        Self { operation: Operation::Patch, parent_update: ParentUpdate::None, count: 1, rows: None, spread: false, wrap_probe: false, regional_notify: false }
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
                "width-sweep" => ParentUpdate::WidthSweep,
                _ => anyhow::bail!("siblings parent update must be none, paint, resize or width-sweep"),
            },
            "--siblings-notify" => self.regional_notify = match value {
                "entity" => false,
                "regional" => true,
                _ => anyhow::bail!("siblings notify must be entity or regional"),
            },
            "--siblings-text" => self.wrap_probe = match value {
                "default" => false,
                "wrap" => true,
                _ => anyhow::bail!("siblings text must be default or wrap"),
            },
            "--siblings-count" => {
                self.count = value.parse()?;
                anyhow::ensure!(matches!(self.count, 1 | 4 | 16), "siblings count must be 1, 4 or 16");
            }
            "--siblings-rows" => {
                let rows = value.parse()?;
                anyhow::ensure!((1024..=100_000).contains(&rows), "siblings rows must be 1024..=100000");
                self.rows = Some(rows);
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
    wrap_probe: bool,
}

impl Row {
    fn mount(model: Model, counter: &Counter, wrap_probe: bool, cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self { model, counter: counter.clone(), wrap_probe })
    }
}

impl Render for Row {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        record(&self.counter, |c| c.rebuilt += 1);
        let Model { serial, ticks, tall } = self.model;
        let row = div().flex_none()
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
                .child(div().w(px(72.)).child(format!("{:05}", ticks % 100_000)));
        // Keep the legacy load intact. This extra fixture winds several
        // words into a narrow flex cell and deliberately overflows fixed rows.
        let inner = if self.wrap_probe {
            row.child(div().flex_1().min_w_0().child("Wrapped letter groups change height at tiny widths"))
        } else { row.child("GPUI   ·   native sibling row") };
        CountedDiv { inner, counter: self.counter.clone() }
    }
}

pub(crate) struct Parent {
    rows: Vec<Entity<Row>>,
    rebuilds: usize,
    parent_update: ParentUpdate,
    parent_odd: bool,
    probe_width: f32,
}

impl Render for Parent {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.rebuilds += 1;
        // A single ordered child list; no virtualization, placeholders or offscreen filtering.
        let root = div().flex().flex_col().w_full().children(self.rows.iter().cloned());
        if self.parent_update.is_none() { return root; }
        // This absolute overlay follows the rows in paint order. It does
        // not participate in sizing any row or in ordinary child indices.
        let ratio = match self.parent_update {
            ParentUpdate::Resize if self.parent_odd => 0.96,
            ParentUpdate::WidthSweep => self.probe_width,
            _ => 1.0,
        };
        let root = if ratio == 1.0 { root } else { root.w(gpui::relative(ratio)) };
        root.relative().child(div().absolute().left(px(0.)).top(px(0.)).bottom(px(0.)).w(px(2.))
            .bg(rgb(if self.parent_odd { 0x78baf7 } else { 0x566793 })))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Report {
    pub expected_rows: usize,
    pub mounted_min: usize,
    pub mounted_max: usize,
    pub native_nodes_at_measure_start: Option<usize>,
    pub native_nodes_min: Option<usize>,
    pub native_nodes_max: Option<usize>,
    pub scene_checks: usize,
    pub scene_transitions: usize,
    pub callbacks: Counts,
    pub warmup_callbacks: Counts,
    pub parent_rebuilt: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    region_deliveries: Option<[usize; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    region_dispatch_us: Option<[u64; 2]>,
    pub mutation_digest: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width_first_measured_step: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width_end_measured_step: Option<usize>,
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
    region_deliveries: [usize; 2],
    region_dispatch_ns: [u64; 2],
    step: usize,
    serial: usize,
    counters: Operations,
    digest: u64,
    min: usize,
    max: usize,
    scene_checks: usize,
    scene_transitions: usize,
    native_nodes_at_measure_start: Option<usize>,
    native_nodes_min: Option<usize>,
    native_nodes_max: Option<usize>,
}

impl Workspace {
    pub(crate) fn new(options: Options, load: usize, cx: &mut App) -> Self {
        let total = options.rows.unwrap_or(1024 * load);
        let counter = Counter::default();
        let rows = (0..total)
            .map(|serial| Row::mount(Model { serial, ..Model::default() }, &counter, options.wrap_probe, cx))
            .collect();
        Self {
            options, total, counter,
            parent: cx.new(|_| Parent { rows, rebuilds: 0, parent_update: options.parent_update, parent_odd: false, probe_width: 1.0 }),
            counter_start: Counts::default(), cut: None,
            detached: Vec::with_capacity(options.count),
            parent_start: 0, parent_sample: 0, region_deliveries: [0; 2], region_dispatch_ns: [0; 2], step: 0, serial: total,
            counters: Operations::default(), digest: 0, min: total, max: total,
            scene_checks: 0, scene_transitions: 0,
            native_nodes_at_measure_start: None,
            native_nodes_min: None,
            native_nodes_max: None,
        }
    }

    pub(crate) fn render(&self) -> Entity<Parent> {
        self.parent.clone()
    }

    pub(crate) fn start_measurement(&mut self, cx: &App, native_nodes: Option<usize>) {
        self.native_nodes_at_measure_start = native_nodes;
        self.native_nodes_min = native_nodes;
        self.native_nodes_max = native_nodes;
        self.cut = Some(self.step);
        self.counter_start = self.counter.get();
        self.region_deliveries = [0; 2];
        self.region_dispatch_ns = [0; 2];
        self.parent_start = self.parent.read(cx).rebuilds;
        let current = self.parent.read(cx).rows.len();
        self.min = current;
        self.max = current;
    }

    pub(crate) fn note_scene(&mut self, changed: bool) {
        self.scene_checks += 1;
        self.scene_transitions += usize::from(changed);
    }

    pub(crate) fn measure_finished_frame(&mut self, cx: &App, native_nodes: Option<usize>) {
        if self.cut.is_some() && let Some(nodes) = native_nodes {
            self.native_nodes_min = Some(self.native_nodes_min.map_or(nodes, |old| old.min(nodes)));
            self.native_nodes_max = Some(self.native_nodes_max.map_or(nodes, |old| old.max(nodes)));
        }
        self.parent_sample = self.parent.read(cx).rebuilds;
    }

    pub(crate) fn advance(&mut self, window: &mut Window, cx: &mut App) {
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
                    let regional = if self.options.regional_notify {
                        let start = std::time::Instant::now();
                        let sent = window.benchmark_notify_view_region(cx.entity_id(), cx);
                        let ns = start.elapsed().as_nanos() as u64;
                        self.region_dispatch_ns[0] = self.region_dispatch_ns[0].saturating_add(ns);
                        self.region_dispatch_ns[1] = self.region_dispatch_ns[1].max(ns);
                        self.region_deliveries[usize::from(!sent)] += 1;
                        sent
                    } else {
                        false
                    };
                    if !regional { cx.notify(); }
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
                            parent.rows[index] = Row::mount(model, &self.counter, self.options.wrap_probe, cx);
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
            let probe_min = if self.options.wrap_probe { 0.28 } else { 0.15 };
            self.parent.update(cx, |parent, cx| {
                parent.parent_odd = !parent.parent_odd;
                if parent.parent_update == ParentUpdate::WidthSweep {
                    // First edit children at the native width, then alternate a
                    // small slack-only change with a real below-minimum reflow.
                    parent.probe_width = match (step / 4) % 6 {
                        2 | 4 => 0.96,
                        3 => probe_min,
                        _ => 1.0,
                    };
                }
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
            native_nodes_at_measure_start: self.native_nodes_at_measure_start,
            native_nodes_min: self.native_nodes_min,
            native_nodes_max: self.native_nodes_max,
            scene_checks: self.scene_checks,
            scene_transitions: self.scene_transitions,
            callbacks: self.counter.get().since(self.counter_start),
            warmup_callbacks: self.counter_start,
            parent_rebuilt: self.parent_sample.saturating_sub(self.parent_start),
            region_deliveries: self.options.regional_notify.then_some(self.region_deliveries),
            region_dispatch_us: self.options.regional_notify.then(|| self.region_dispatch_ns.map(|ns| ns / 1_000)),
            mutation_digest: self.digest,
            width_first_measured_step: if self.options.parent_update == ParentUpdate::WidthSweep { self.cut } else { None },
            width_end_measured_step: (self.options.parent_update == ParentUpdate::WidthSweep).then_some(self.step),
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
            && self.counter_start.requested_layout >= self.total
            && self.counter_start.painted >= self.total
            && self.native_nodes_min.is_some_and(|nodes| nodes >= attached_min)
            && self.min >= attached_min && self.max == self.total
            && self.counter.get().changed > self.counter_start.changed
    }
}
