//! Native GPUI workloads. Run the gallery with cargo run -p gpui-stress --release.
//! cargo bench -p gpui-stress -- --output=run.json drives the same window automatically.
//! Pass --scenario=combined --seconds=300 to stress all workloads in one viewport.
//! See --help for filters and comparison options. No launcher data or network is required.

mod local_blur;
mod local_updates;
mod metrics;
mod motion_blur;
mod pages;
mod retained;
mod siblings;
mod ui;
mod world;

use anyhow::{Context as _, Result, bail, ensure};
use gpui::{
    App, Bounds, Context, FrameClock, PresentModePreference, RendererBackend, RendererFallback,
    RendererOptions, Timer, Window, WindowBounds, WindowOptions, prelude::*, px, size,
};
use metrics::{Report, Run};
use pages::{Page, Workload};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    fs,
    io::{BufWriter, Write},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

const HELP: &str = "\
cargo run -p gpui-stress --release -- [options]
cargo bench -p gpui-stress -- [options]

  --auto                 Measure consecutive pages, print results and exit
  --scenario=NAME        text, reflow, elements, list, full-list, animation, render, images,
                         3d, mixed, memory, combined (all workloads at once), all (sequential)
                         retained-text, retained-elements, local-matrix, local-workspace, local-terminal, local-siblings, local-blur, blur-motion
  --local-mutation=TYPE   same-width, width, color, geometry, animation, mixed
  --local-targets=N       1, 4 or 16 real rows per logical packet
  --local-pattern=TYPE    cluster or spread (four panels)
  --local-context=TYPE    stable, scroll, width or mixed (inner-panel resize, not OS)
  --local-rate=N          Logical packets / s (0 = frame-driven; default). Queue never drops.
  --local-burst=N         Paced packets per arrival batch (1..=32)
  --local-labels=TYPE    repeated (reuse) or novel (deterministic new prices)
  --local-columns=TYPE    stable or reflow-stress; local-terminal defaults to stable
  --local-geometry-check=on|off  Probe actual column/header/scroll geometry; not for timing
  --local-seed=N          Deterministic synthetic seed (default 82)
  --siblings-notify=MODE    entity (default) or regional for committed row owners
  --siblings-operation=TYPE   patch, replace, remove-insert, reorder, bounds or mixed
  --siblings-parent-update=none|paint|resize|width-sweep
  --siblings-text=default|wrap  Additional width-dependent text/overflow fixture
                         Optional simultaneous parent paint or width changes
  --siblings-count=N       1, 4 or 16 real children of one parent; reorder uses disjoint pairs
  --siblings-rows=N        Attached native sibling rows (1024..100000); default is 1024 x --load
  --siblings-pattern=TYPE cluster or spread
  --verify-local         Compare local/animated blur Scene with a forced draw; not a perf run
  --retained-reference   Force complete redraw only for additional retained and local workloads
  --retained-dirty-hud   Also notify the HUD root on every retained-scenario update
  --blur-sigma=N         local-blur only: 0..=32, one decimal
  --blur-coverage=TYPE   small, panel, titlebar or full
  --blur-kind=TYPE       backdrop or filter
  --blur-damage=TYPE     inside or outside (outside not valid for full)
  --motion-panes=N        blur-motion only: 1 or 4 panes
  --motion-stacking=TYPE  disjoint or overlap
  --motion-where=TYPE     back, front, panes, back-front, all, top-glass, bottom-glass
  --motion-size=TYPE      compact (218×150) or standard (332×218)
  --motion-sigma=N        Gaussian sigma 0.1..=32.0, default 12
  --memory-cycle         Same window: full list, blur, recovery, resize, and reuse
                         Records renderer/device snapshots; use timed auto mode
  --restore-probe       Windows only: minimize, restore, then request native activation
  --viewport=WxH          Fixed native logical size, default 1180x780
  --seconds=60           Measure each scene for this many seconds after warmup
  --warmup-seconds=3     Discard this many seconds before measuring
  --frames=N             Use a fixed sample count instead of a duration
  --warmup=40            Warmup count for --frames (UI draws, or presents in animation/3d)
  --load=1               Workload multiplier, 1, 2 or 4
  --backend=auto         auto, nova-dx11, nova-dx12, nova-vulkan, nova-opengl, nova-metal
  --fifo                 Explicit native FIFO; default keeps the original auto VSync policy
  --output=PATH          Write JSON with raw samples and summaries
  --baseline=PATH        Compare matching runs, fail for a p95 regression over 10%
  --strict               Fail if a page exceeds its frame budget
  --help                 Print these options

VSync follows the window's display. Frame counts do not impose a rate limit.
Incomplete measurements always fail automated runs. Submitted FPS measures the native
present path, not physical scanout. Owner and backend timings are host wall times.
Memory uses sampled process counters and GPU resource estimates. These can overlap on UMA.";

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Unit {
    Seconds,
    Frames,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Timing {
    unit: Unit,
    warmup: usize,
    samples: usize,
}

impl Timing {
    fn seconds(seconds: usize) -> Self {
        Self {
            unit: Unit::Seconds,
            warmup: 3,
            samples: seconds,
        }
    }

    fn measure(self, frames: usize, elapsed: Duration) -> f64 {
        match self.unit {
            Unit::Seconds => elapsed.as_secs_f64(),
            Unit::Frames => frames as f64,
        }
    }
}

struct Config {
    auto: bool,
    strict: bool,
    fifo: bool,
    memory_cycle: bool,
    restore_probe: bool,
    retained_reference: bool,
    retained_dirty_hud: bool,
    local: local_updates::Options,
    local_columns_selected: bool,
    siblings: siblings::Options,
    viewport: [u16; 2],
    blur: local_blur::Options,
    motion: motion_blur::Options,
    verify_local: bool,
    verify_local_every: usize,
    page: Option<Page>,
    timing: Timing,
    load: usize,
    backend: RendererBackend,
    output: Option<PathBuf>,
    baseline: Option<Report>,
}

impl Config {
    fn parse() -> Result<Self> {
        let mut config = Self {
            auto: false,
            strict: false,
            fifo: false,
            memory_cycle: false,
            restore_probe: false,
            retained_reference: false,
            retained_dirty_hud: false,
            local: Default::default(),
            local_columns_selected: false,
            siblings: Default::default(),
            viewport: [1180, 780],
            blur: Default::default(),
            motion: Default::default(),
            verify_local: false,
            verify_local_every: 1,
            page: None,
            timing: Timing::seconds(60),
            load: 1,
            backend: RendererBackend::Auto,
            output: None,
            baseline: None,
        };
        let mut baseline = None;
        let mut frames = None;
        let mut warmup = None;
        let mut timed = false;
        let mut local_changed = false;
        let mut siblings_changed = false;
        let mut blur_changed = false;
        let mut motion_changed = false;
        for arg in std::env::args().skip(1) {
            let (key, value) = arg.split_once('=').unwrap_or((&arg, ""));
            match key {
                "--auto" | "--bench" if value.is_empty() => config.auto = true,
                "--fifo" if value.is_empty() => config.fifo = true,
                "--memory-cycle" if value.is_empty() => config.memory_cycle = true,
                "--restore-probe" if value.is_empty() => config.restore_probe = true,
                "--retained-reference" if value.is_empty() => config.retained_reference = true,
                "--retained-dirty-hud" if value.is_empty() => config.retained_dirty_hud = true,
                "--verify-local" if value.is_empty() => config.verify_local = true,
                "--verify-local-every" => {
                    config.verify_local_every = value.parse()?;
                    anyhow::ensure!(config.verify_local_every > 0, "verification cadence must be nonzero");
                    config.verify_local = true;
                }
                "--strict" if value.is_empty() => {
                    config.strict = true;
                    config.auto = true;
                }
                "--frames" => frames = Some(value.parse()?),
                "--warmup" => warmup = Some(value.parse()?),
                "--seconds" => {
                    config.timing.samples = value.parse()?;
                    timed = true;
                }
                "--warmup-seconds" => {
                    config.timing.warmup = value.parse()?;
                    timed = true;
                }
                "--load" => config.load = value.parse()?,
                "--viewport" => {
                    let (width, height) = value.split_once('x').context("viewport must be WxH")?;
                    config.viewport = [width.parse()?, height.parse()?];
                    ensure!((920..=2400).contains(&config.viewport[0]) && (600..=1400).contains(&config.viewport[1]),
                        "viewport must be within 920x600..2400x1400");
                },
                "--backend" => {
                    config.backend = value.parse().map_err(|e| anyhow::anyhow!("{e}"))?
                }
                "--scenario" if value == "all" => config.page = None,
                "--scenario" => {
                    config.page = Some(
                        Page::available()
                            .find(|p| p.key() == value)
                            .with_context(|| format!("unknown scenario {value}"))?,
                    )
                }
                "--output" if !value.is_empty() => config.output = Some(PathBuf::from(value)),
                "--baseline" if !value.is_empty() => baseline = Some(PathBuf::from(value)),
                _ => {
                    if config.local.parse(key, value)? {
                        local_changed = true;
                        config.local_columns_selected |= key == "--local-columns";
                    } else if config.siblings.parse(key, value)? {
                        siblings_changed = true;
                    } else if config.blur.parse(key, value)? {
                        blur_changed = true;
                    } else if config.motion.parse(key, value)? {
                        motion_changed = true;
                    } else {
                        bail!("unknown or incomplete option {arg}\n{HELP}");
                    }
                },
            }
        }
        if frames.is_some() || warmup.is_some() {
            ensure!(
                !timed,
                "choose either --seconds/--warmup-seconds or --frames/--warmup"
            );
            let samples = frames.unwrap_or(240);
            let warmup = warmup.unwrap_or(40);
            ensure!(
                (2..=100_000).contains(&samples),
                "--frames must be 2..=100000"
            );
            ensure!(warmup <= 100_000, "--warmup cannot exceed 100000");
            config.timing = Timing {
                unit: Unit::Frames,
                warmup,
                samples,
            };
        } else {
            ensure!(
                (1..=3600).contains(&config.timing.samples),
                "--seconds must be 1..=3600"
            );
            ensure!(
                config.timing.warmup <= 3600,
                "--warmup-seconds cannot exceed 3600"
            );
        }
        ensure!(matches!(config.load, 1 | 2 | 4), "--load must be 1, 2 or 4");
        ensure!(
            config.backend == RendererBackend::Auto
                || RendererBackend::available_backends().contains(&config.backend),
            "native backend unavailable in this build, choose from {:?}",
            RendererBackend::available_backends()
        );
        if config.memory_cycle {
            ensure!(
                config.auto && config.page.is_none() && config.timing.unit == Unit::Seconds
                    && config.timing.samples >= 3 && config.timing.warmup >= 1
                    && !config.verify_local && !config.retained_reference && !config.retained_dirty_hud
                    && baseline.is_none(),
                "--memory-cycle requires --auto, no single scenario or baseline, warmup >= 1s and duration >= 3s"
            );
        }
        if config.restore_probe {
            ensure!(
                cfg!(windows) && config.auto && config.fifo && config.page.is_some()
                    && config.timing.unit == Unit::Seconds && config.timing.samples >= 9
                    && config.timing.warmup <= 2
                    && !config.memory_cycle && !config.verify_local && baseline.is_none(),
                "--restore-probe requires Windows, --auto --fifo, one scenario, warmup <= 2s and duration >= 9s"
            );
        }
        if local_changed {
            ensure!(config.page.is_some_and(Page::local), "local options require --scenario=local-matrix, local-workspace or local-terminal");
        }
        if blur_changed {
            ensure!(config.page == Some(Page::LocalBlur), "blur options require --scenario=local-blur");
            ensure!(config.blur.coverage != local_blur::Coverage::Full
                || config.blur.damage != local_blur::Damage::Outside,
                "the outside damage control cannot be used on full coverage");
        }
        if motion_changed {
            ensure!(config.memory_cycle || config.page == Some(Page::BlurMotion), "motion options require --scenario=blur-motion or --memory-cycle");
        }
        if siblings_changed {
            ensure!(config.page == Some(Page::LocalSiblings), "siblings options require --scenario=local-siblings");
        }
        if config.verify_local {
            ensure!(config.page.is_some_and(|page| page.local() || matches!(page, Page::BlurMotion | Page::LocalSiblings)),
                "scene verification requires a local update scenario or blur-motion");
            ensure!(config.auto && config.timing.unit == Unit::Frames && config.local.rate == 0
                && !config.retained_reference && config.timing.warmup > 0 && config.timing.samples >= 2
                && !config.retained_dirty_hud && baseline.is_none(),
                "--verify-local requires --auto, frame-driven sampling, a positive frame warmup, and no reference/baseline/HUD modifiers");
        }
        if config.local.burst > 1 {
            ensure!(config.local.rate > 0, "--local-burst > 1 requires a positive --local-rate");
        }
        if let Some(path) = baseline {
            if let Some(output) = &config.output
                && output.exists()
            {
                ensure!(
                    output.canonicalize()? != path.canonicalize()?,
                    "use separate baseline and output files"
                );
            }
            config.baseline = Some(
                serde_json::from_slice(&fs::read(&path)?)
                    .with_context(|| format!("invalid baseline {}", path.display()))?,
            );
            config.auto = true;
        }
        Ok(config)
    }
}

// Move real existing workloads through the same native surface. Keep two
// transitions at identical size so releasing a blur chain isn't confused
// with the backend's normal swapchain/attachment resize retirement.
const MEMORY_CYCLE: [(Page, bool); 8] = [
    (Page::FullList, false),
    (Page::BlurMotion, false),
    (Page::FullList, false),
    (Page::BlurMotion, false),
    (Page::BlurMotion, true),
    (Page::FullList, true),
    (Page::FullList, false),
    (Page::BlurMotion, false),
];

struct Lab {
    config: Config,
    page: Option<Page>,
    workload: Workload,
    run: Option<Run>,
    report: Report,
    sequence: bool,
    memory_cycle_stage: usize,
    repeat: bool,
    scheduled: bool,
    error: Option<String>,
    exit: Rc<Cell<bool>>,
    last_progress: Instant,
    local_oracle_draw: bool,
    local_oracle: Option<gpui::RetainedSceneOracle>,
    oracle_hud: Option<Box<Run>>,
}

impl Lab {
    fn start(&mut self, page: Option<Page>, sequence: bool, cx: &mut Context<Self>) {
        self.page = page;
        self.sequence = sequence;
        self.run = None;
        self.error = None;
        self.workload = Workload::default();
        self.local_oracle_draw = false;
        self.local_oracle = self.config.verify_local.then(Default::default);
        // The extra reference draw must see exactly the HUD the retained root
        // saw, even after observe() has advanced the live counters.
        self.oracle_hud = self.config.verify_local.then(|| Box::new(Run::new(&self.config)));
        if let Some(page) = page {
            if !self.config.memory_cycle {
                self.report.pages.retain(|r| r.page != page);
            }
            if !self.config.local_columns_selected {
                self.config.local.columns = if page == Page::LocalTerminal {
                    local_updates::Options::stable_workspace().columns
                } else {
                    local_updates::Options::default().columns
                };
            }
            match Workload::new(page, self.config.load) {
                Ok(mut workload) => {
                    workload.mount_retained(page, self.config.load, self.config.local, self.config.siblings, self.config.blur, self.config.motion, cx);
                    self.workload = workload;
                    self.run = Some(Run::new(&self.config));
                    self.last_progress = Instant::now();
                }
                Err(err) => self.fail(format!("{err:#}"), cx),
            }
        }
        cx.notify();
    }

    fn fail(&mut self, error: String, cx: &mut Context<Self>) {
        eprintln!("{error}");
        self.error = Some(error);
        self.run = None;
        if self.config.auto {
            cx.quit();
        }
        cx.notify();
    }

    fn schedule(&mut self, window: &Window, cx: &Context<Self>) {
        if self.scheduled || self.run.is_none() {
            return;
        }
        self.scheduled = true;
        let this = cx.weak_entity();
        let verify = self.config.verify_local;
        window.on_next_frame(move |window, cx| {
            // The full reference draw must not happen while Lab's root entity is borrowed.
            let result = if verify {
                this.update(cx, |lab, _| {
                    if std::mem::take(&mut lab.local_oracle_draw) { lab.local_oracle.take() } else { None }
                }).ok().flatten().map(|mut oracle| {
                    let result = oracle.verify(window, cx);
                    (oracle, result)
                })
            } else {
                None
            };
            let _ = this.update(cx, |lab, cx| {
                lab.scheduled = false;
                if let Some((oracle, outcome)) = result {
                    lab.local_oracle = Some(oracle);
                    match outcome {
                        Ok(changed) => {
                            if let Some(local) = &mut lab.workload.local {
                                local.note_scene(changed);
                            } else if let Some(siblings) = &mut lab.workload.siblings {
                                siblings.note_scene(changed);
                            } else {
                                lab.workload.motion.as_mut().expect("animated blur oracle").note_scene(changed);
                            }
                        },
                        Err(err) => { lab.fail(format!("{err:#}"), cx); return; }
                    }
                }
                if let Err(err) = lab.advance(window, cx) {
                    lab.fail(format!("{err:#}"), cx);
                }
                lab.schedule(window, cx);
            });
        });
    }

    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        let (Some(page), Some(run)) = (self.page, &mut self.run) else {
            return Ok(());
        };
        let previous = run.step;
        let warming = run.warming_up();
        run.observe(
            page,
            &self.config,
            &self.workload,
            window,
            window.refresh_interval(cx),
        )?;
        if run.step != previous {
            self.last_progress = Instant::now();
            if let Some(siblings) = &mut self.workload.siblings {
                siblings.measure_finished_frame(cx, window.retained_layout_node_count());
            }
            if self.config.local.geometry_check
                && let Some(local) = &mut self.workload.local {
                local.note_geometry(cx)?;
            }
        }
        if self.config.memory_cycle && warming && !run.warming_up() {
            self.report.memory_cycle.push(metrics::MemoryCyclePoint {
                stage: self.memory_cycle_stage,
                page,
                point: "after-warmup".into(),
                snapshot: cx.gpui_memory_snapshot(),
            });
        }
        if !run.complete(self.config.timing) {
            // A new retained pane in an existing window can have just one
            // initial Draw. Bootstrap its model clock during warmup only;
            // measured updates still drive themselves as in the single page.
            if self.config.memory_cycle && run.step == 0 && run.warming_up() {
                window.refresh();
            }
            // Compositor-only pages sample on the owner. Rebuild the HUD at most 5 times/s.
            if !page.presentation_only() || run.hud_due() {
                let first_sample = warming && !run.warming_up();
                if let Some(local) = &mut self.workload.local {
                    if first_sample { local.start_measurement(); }
                    if run.step != previous || first_sample || self.config.local.rate != 0 {
                        if local.advance(cx) {
                            self.local_oracle_draw = self.config.verify_local && run.step % self.config.verify_local_every == 0;
                            if self.config.retained_reference { window.refresh(); }
                        }
                    }
                } else if let Some(siblings) = &mut self.workload.siblings {
                    if first_sample { siblings.start_measurement(cx, window.retained_layout_node_count()); }
                    if run.step != previous || first_sample {
                        siblings.advance(window, cx);
                        self.local_oracle_draw = self.config.verify_local && run.step % self.config.verify_local_every == 0;
                        if self.config.retained_reference { window.refresh(); }
                    }
                } else if let Some(motion) = &mut self.workload.motion {
                    if run.step != previous || first_sample {
                        motion.advance(first_sample, cx);
                        self.local_oracle_draw = self.config.verify_local && run.step % self.config.verify_local_every == 0;
                        if self.config.retained_reference { window.refresh(); }
                    }
                } else if run.step != previous || first_sample {
                    self.workload.advance(
                        page,
                        run.step,
                        self.config.load,
                        first_sample,
                        window,
                        cx,
                    )?;
                    if self.config.retained_reference && page.retained() {
                        window.refresh();
                    }
                }
                // The model entity already requested a frame. Notifying
                // the lab root as well would instead test a local mutation
                // combined with a complete HUD refresh.
                if (!page.retained() && !page.blur()) || !self.config.auto || self.config.retained_dirty_hud {
                    cx.notify();
                }
            }
            return Ok(());
        }
        let run = self.run.take().expect("running page");
        let result = run.finish(page, &self.config, &self.workload);
        self.report.push(result, &self.config);
        if self.config.memory_cycle {
            self.report.memory_cycle.push(metrics::MemoryCyclePoint {
                stage: self.memory_cycle_stage,
                page,
                point: "steady".into(),
                snapshot: cx.gpui_memory_snapshot(),
            });
            let next = self.memory_cycle_stage + 1;
            if let Some(&(next_page, expanded)) = MEMORY_CYCLE.get(next) {
                if MEMORY_CYCLE[self.memory_cycle_stage].1 != expanded {
                    let [width, height] = self.config.viewport;
                    let [dx, dy] = if expanded { [144, 96] } else { [0, 0] };
                    window.resize(size(px(f32::from((width + dx).min(2400))),
                        px(f32::from((height + dy).min(1400)))));
                }
                self.memory_cycle_stage = next;
                self.start(Some(next_page), false, cx);
                return Ok(());
            }
        }
        if self.sequence
            && let Some(next) = page.next()
        {
            self.start(Some(next), true, cx);
            return Ok(());
        }
        if let Some(path) = &self.config.output {
            let mut output = BufWriter::new(
                fs::File::create(path)
                    .with_context(|| format!("cannot write {}", path.display()))?,
            );
            serde_json::to_writer(&mut output, &self.report)?;
            output.flush()?;
            eprintln!("Saved {}", path.display());
        }
        if self.config.auto {
            self.exit.set(self.report.passed(self.config.strict));
            cx.quit();
        } else if self.sequence {
            self.start(None, false, cx);
        } else {
            if self.repeat {
                self.run = Some(Run::new(&self.config));
            }
            cx.notify();
        }
        Ok(())
    }
}

// The opt-in probe acts on the benchmark's own native window. The platform may
// deny foreground activation, so report the observed state without pretending
// that a visible, inactive window has become active.
fn probe_window_lifecycle<T: 'static>(window: &mut Window, cx: &mut Context<T>) {
    window.spawn(cx, async move |cx| {
        let mut probe = |phase, action: fn(&Window)| {
            cx.update(|window, _| {
                let q = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_micros();
                println!(
                    "restore_probe,{phase},{q},{},{}",
                    window.is_window_active(),
                    window.is_minimized()
                );
                action(window);
            })
        };
        Timer::after(Duration::from_millis(3000)).await;
        if probe("minimize", Window::minimize_window).is_err() { return; }
        Timer::after(Duration::from_millis(900)).await;
        if probe("restore", Window::restore_window).is_err() { return; }
        Timer::after(Duration::from_millis(1500)).await;
        if probe("activate", Window::activate_window).is_err() { return; }
        Timer::after(Duration::from_millis(1200)).await;
        let _ = probe("after_activation", |_| {});
    }).detach();
}

fn main() -> Result<()> {
    if std::env::args().any(|arg| arg == "--help" || arg == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    let config = Config::parse()?;
    let auto = config.auto;
    let [width, height] = config.viewport;
    let exit = Rc::new(Cell::new(false));
    let success = exit.clone();
    let completed = exit.clone();
    let options = RendererOptions {
        backend: config.backend,
        present_mode: if config.fifo { PresentModePreference::Fifo } else { PresentModePreference::AutoVsync },
        fallback: RendererFallback::Disabled,
        frame_metrics: true,
        ..Default::default()
    };
    gpui_platform::application_with_renderer_options(options).run(move |cx: &mut App| {
        cx.on_window_closed(move |cx| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(f32::from(width)), px(f32::from(height))), cx);
        let result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(920.), px(600.))),
                frame_clock: FrameClock::System,
                ..Default::default()
            },
            move |window, cx| {
                window.set_title("GPUI  ·  性能实验室");
                cx.new(move |cx| {
                    let mut lab = Lab {
                        config,
                        exit: completed,
                        page: None,
                        run: None,
                        workload: Workload::default(),
                        sequence: false,
                        memory_cycle_stage: 0,
                        repeat: false,
                        scheduled: false,
                        report: Report::default(),
                        error: None,
                        last_progress: Instant::now(),
                        local_oracle_draw: false,
                        local_oracle: None,
                        oracle_hud: None,
                    };
                    if lab.config.restore_probe {
                        probe_window_lifecycle(window, cx);
                    }
                    let all = auto && lab.config.page.is_none();
                    lab.start(
                        if lab.config.memory_cycle { Some(MEMORY_CYCLE[0].0) }
                        else { lab.config.page.or_else(|| all.then_some(Page::ALL[0])) },
                        all && !lab.config.memory_cycle,
                        cx,
                    );
                    cx.spawn(async move |weak, cx| {
                        loop {
                            Timer::after(Duration::from_secs(2)).await;
                            if weak
                                .update(cx, |lab, cx| {
                                    if lab.run.is_some()
                                        && lab.last_progress.elapsed() > Duration::from_secs(20)
                                    {
                                        lab.fail("no new samples for 20 seconds".into(), cx);
                                    }
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    })
                    .detach();
                    lab
                })
            },
        );
        if let Err(err) = result {
            eprintln!("failed to open stress window: {err:#}");
            cx.quit();
        } else {
            if !auto {
                success.set(true);
            }
            cx.activate(true);
        }
    });
    ensure!(exit.get(), "stress test did not complete successfully");
    Ok(())
}
