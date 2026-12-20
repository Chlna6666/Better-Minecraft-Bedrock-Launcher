//! Native GPUI workloads. Run the gallery with cargo run -p gpui-stress --release.
//! cargo bench -p gpui-stress -- --output=run.json drives the same window automatically.
//! Pass --scenario=combined --seconds=300 to stress all workloads in one viewport.
//! See --help for filters and comparison options. No launcher data or network is required.

mod metrics;
mod pages;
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
  --seconds=60           Measure each scene for this many seconds after warmup
  --warmup-seconds=3     Discard this many seconds before measuring
  --frames=N             Use a fixed sample count instead of a duration
  --warmup=40            Warmup count for --frames (UI draws, or presents in animation/3d)
  --load=1               Workload multiplier, 1, 2 or 4
  --backend=auto         auto, nova-dx11, nova-dx12, nova-vulkan, nova-opengl, nova-metal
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
        for arg in std::env::args().skip(1) {
            let (key, value) = arg.split_once('=').unwrap_or((&arg, ""));
            match key {
                "--auto" | "--bench" if value.is_empty() => config.auto = true,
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
                "--backend" => {
                    config.backend = value.parse().map_err(|e| anyhow::anyhow!("{e}"))?
                }
                "--scenario" if value == "all" => config.page = None,
                "--scenario" => {
                    config.page = Some(
                        Page::ALL
                            .into_iter()
                            .find(|p| p.key() == value)
                            .with_context(|| format!("unknown scenario {value}"))?,
                    )
                }
                "--output" if !value.is_empty() => config.output = Some(PathBuf::from(value)),
                "--baseline" if !value.is_empty() => baseline = Some(PathBuf::from(value)),
                _ => bail!("unknown or incomplete option {arg}\n{HELP}"),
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

struct Lab {
    config: Config,
    page: Option<Page>,
    workload: Workload,
    run: Option<Run>,
    report: Report,
    sequence: bool,
    repeat: bool,
    scheduled: bool,
    error: Option<String>,
    exit: Rc<Cell<bool>>,
    last_progress: Instant,
}

impl Lab {
    fn start(&mut self, page: Option<Page>, sequence: bool, cx: &mut Context<Self>) {
        self.page = page;
        self.sequence = sequence;
        self.run = None;
        self.error = None;
        self.workload = Workload::default();
        if let Some(page) = page {
            self.report.pages.retain(|r| r.page != page);
            match Workload::new(page, self.config.load) {
                Ok(workload) => {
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
        window.on_next_frame(move |window, cx| {
            let _ = this.update(cx, |lab, cx| {
                lab.scheduled = false;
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
        }
        if !run.complete(self.config.timing) {
            // Compositor-only pages sample on the owner. Rebuild the HUD at most 5 times/s.
            if !page.presentation_only() || run.hud_due() {
                let first_sample = warming && !run.warming_up();
                if run.step != previous || first_sample {
                    self.workload.advance(
                        page,
                        run.step,
                        self.config.load,
                        first_sample,
                        window,
                    )?;
                }
                cx.notify();
            }
            return Ok(());
        }
        let run = self.run.take().expect("running page");
        let result = run.finish(page, &self.config, &self.workload);
        self.report.push(result, &self.config);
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

fn main() -> Result<()> {
    if std::env::args().any(|arg| arg == "--help" || arg == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    let config = Config::parse()?;
    let auto = config.auto;
    let exit = Rc::new(Cell::new(false));
    let success = exit.clone();
    let completed = exit.clone();
    let options = RendererOptions {
        backend: config.backend,
        present_mode: PresentModePreference::AutoVsync,
        fallback: RendererFallback::Disabled,
        frame_metrics: true,
        ..Default::default()
    };
    gpui_platform::application_with_renderer_options(options).run(move |cx: &mut App| {
        cx.on_window_closed(move |cx| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(1180.), px(780.)), cx);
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
                        repeat: false,
                        scheduled: false,
                        report: Report::default(),
                        error: None,
                        last_progress: Instant::now(),
                    };
                    let all = auto && lab.config.page.is_none();
                    lab.start(
                        lab.config.page.or_else(|| all.then_some(Page::ALL[0])),
                        all,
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
