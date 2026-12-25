//! `compare` and `session`: run a session and show how it goes.

use std::{
    io::{self, BufRead, IsTerminal, Write},
    path::PathBuf,
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tb_collect::{checks::Level, platform::PlatformInfo};
use tb_core::{
    LaunchSpec, Protocol, RunData, Session, SessionStatus, ThroughputRule, Variant, Workload,
    WorkloadKind,
};
use tb_runner::{
    engine::{Control, Engine, Sink},
    hotkey,
    session::{Command, Event, SessionRequest},
};
use tb_store::Store;

use crate::{VERSION, library, results, share};

static CONTROL: Control = Control::new();

/// A marker counts from when it was asked for, so this only delays how soon it shows.
const MARKER_POLL: Duration = Duration::from_millis(100);

#[derive(clap::Args)]
pub struct CompareArgs {
    /// A workload from the library
    #[arg(required_unless_present = "cmd_a")]
    workload: Option<String>,
    /// First variant. Defaults to the workload's first
    #[arg(short, long, requires = "workload")]
    a: Option<String>,
    /// Second variant. Defaults to the workload's second
    #[arg(short, long, requires = "workload")]
    b: Option<String>,
    /// Compare two command lines without adding them to the library
    #[arg(
        long,
        value_name = "LINE",
        requires = "cmd_b",
        conflicts_with = "workload"
    )]
    cmd_a: Option<String>,
    #[arg(long, value_name = "LINE", requires = "cmd_a")]
    cmd_b: Option<String>,
    /// Find a throughput number in the output of --cmd-a and --cmd-b with this regular expression
    #[arg(long, value_name = "REGEX", requires = "cmd_a")]
    throughput: Option<String>,
    /// Only run variant A, repeatedly
    #[arg(long, conflicts_with = "b")]
    single: bool,
    #[command(flatten)]
    protocol: ProtocolArgs,
    /// Save the HTML report here as well
    #[arg(long, value_name = "FILE")]
    report: Option<PathBuf>,
}

#[derive(clap::Args)]
struct ProtocolArgs {
    /// Measured runs per variant
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..=100))]
    runs: u32,
    /// Discarded warmup runs per variant
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(0..=20))]
    warmup: u32,
    /// Seconds to cool down between runs. Ends early once the CPU is near its idle temperature
    #[arg(long, value_name = "S", default_value_t = 60.0)]
    cooldown: f64,
    /// How close to the idle temperature counts as cooled down, in °C
    #[arg(long, value_name = "C", default_value_t = 3.0)]
    cooldown_margin: f64,
    /// Keep waiting for that temperature up to this many seconds
    #[arg(long, value_name = "S")]
    cooldown_max: Option<f64>,
    /// Readings per second
    #[arg(long, value_name = "HZ", default_value_t = 10.0)]
    rate: f64,
}

impl ProtocolArgs {
    fn protocol(&self) -> Protocol {
        Protocol {
            measured_runs: self.runs,
            warmup_runs: self.warmup,
            cooldown: tb_core::Cooldown {
                seconds: self.cooldown.max(0.0),
                temp_margin_c: Some(self.cooldown_margin),
                max_seconds: self.cooldown_max,
            },
            sample_hz: self.rate,
        }
    }
}

#[derive(clap::Args)]
pub struct SessionArgs {
    /// JSON file describing the session
    #[arg(long, value_name = "FILE")]
    request: PathBuf,
    /// Print events as JSON lines, and read commands from standard input
    #[arg(long)]
    json: bool,
}

pub fn compare(store: &Store, args: CompareArgs) -> Result<i32> {
    let protocol = args.protocol.protocol();
    let request = if let (Some(cmd_a), Some(cmd_b)) = (args.cmd_a, args.cmd_b) {
        let mut workload = Workload::new("Quick comparison", WorkloadKind::App);
        workload.throughput = args.throughput.map(|pattern| ThroughputRule {
            pattern,
            unit: String::new(),
            higher_is_better: true,
        });
        let variant =
            |line: String| Variant::new(line.clone(), LaunchSpec::Command { line, cwd: None });
        let (a, b) = (variant(cmd_a), variant(cmd_b));
        let ids = (a.id.clone(), b.id.clone());
        workload.variants = vec![a, b];
        SessionRequest {
            workload,
            variant_a: ids.0,
            variant_b: Some(ids.1),
            protocol,
        }
    } else {
        let workload = library::find(store, args.workload.as_deref().unwrap_or_default())?;
        let nth = |n: usize| {
            workload.variants.get(n).with_context(|| {
                format!("\"{}\" needs {} variant(s) for this", workload.name, n + 1)
            })
        };
        let a = args
            .a
            .as_deref()
            .map_or_else(|| nth(0), |key| library::pick(&workload, key))?;
        let b = if args.single {
            None
        } else {
            Some(
                args.b
                    .as_deref()
                    .map_or_else(|| nth(1), |key| library::pick(&workload, key))?,
            )
        };
        if b.is_some_and(|b| b.id == a.id) {
            bail!("A and B are the same variant. Use --single to repeat one variant");
        }
        let (variant_a, variant_b) = (a.id.clone(), b.map(|b| b.id.clone()));
        SessionRequest {
            workload,
            variant_a,
            variant_b,
            protocol,
        }
    };

    ctrlc::set_handler(|| CONTROL.abort())?;
    let progress = Mutex::new(Progress::default());
    let session = execute(store, &request, &|event| {
        progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .show(&event);
    })?;
    println!();
    results::print(store, &session.id)?;
    if let Some(file) = args.report {
        results::write_report(store, &session.id, None, &file)?;
        println!("Report: {}", file.display());
    }
    finish(&session)
}

fn finish(session: &Session) -> Result<i32> {
    match &session.status {
        SessionStatus::Failed(reason) => bail!("the session stopped early: {reason}"),
        SessionStatus::Aborted => Ok(130),
        _ => Ok(0),
    }
}

pub fn session(store: &Store, args: &SessionArgs) -> Result<i32> {
    let text = std::fs::read_to_string(&args.request)
        .with_context(|| format!("could not read {}", args.request.display()))?;
    let request: SessionRequest = serde_json::from_str(&text).context("not a session request")?;
    ctrlc::set_handler(|| CONTROL.abort())?;
    if !args.json {
        let progress = Mutex::new(Progress::default());
        let session = execute(store, &request, &|event| {
            progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .show(&event);
        })?;
        return finish(&session);
    }
    std::thread::spawn(read_commands);
    let session = execute(store, &request, &|event| {
        let mut line = serde_json::to_string(&event).expect("events are plain data");
        line.push('\n');
        // If the window is gone there is nobody to watch or stop the session.
        if io::stdout().lock().write_all(line.as_bytes()).is_err() {
            tracing::warn!("nobody is listening any more, stopping");
            CONTROL.abort();
        }
        let _ = io::stdout().flush();
    })?;
    // The reason is in the SessionFinished event.
    Ok(i32::from(matches!(
        session.status,
        SessionStatus::Failed(_)
    )))
}

fn read_commands() {
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str(&line) {
            Ok(Command::Abort) => CONTROL.abort(),
            Ok(Command::Marker { label }) => CONTROL.marker(label),
            Err(error) => tracing::warn!(%error, line, "ignored an unknown command"),
        }
    }
    // The window that started us has closed or crashed.
    tracing::info!("the command channel closed, stopping");
    CONTROL.abort();
}

struct StoreSink<'a>(&'a Store);

impl Sink for StoreSink<'_> {
    fn save_session(&self, session: &Session) -> Result<()> {
        self.0
            .save_session(session)
            .map_err(anyhow::Error::from_boxed)
    }
    fn save_run(&self, data: &RunData) -> Result<()> {
        self.0
            .save_run_data(data)
            .map_err(anyhow::Error::from_boxed)
    }
}

fn execute(store: &Store, request: &SessionRequest, emit: &dyn Fn(Event)) -> Result<Session> {
    let latest = |id: &str| store.latest_env(id).ok().flatten();
    let previous_env = [Some(&request.variant_a), request.variant_b.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|id| latest(id))
        .collect();
    let engine = Engine {
        info: PlatformInfo::detect(),
        work_dir: tb_store::files::data_dir()
            .map_err(anyhow::Error::from_boxed)?
            .join("work"),
        tool_version: VERSION.into(),
        sink: &StoreSink(store),
        control: &CONTROL,
        emit,
        previous_env,
    };
    listen_for_markers(emit);
    engine.run(request)
}

/// Markers can be dropped while the tested program has the focus: with the hotkey, or with
/// `testing-bench mark`.
fn listen_for_markers(emit: &dyn Fn(Event)) {
    match hotkey::listen(hotkey::DEFAULT, || CONTROL.marker("")) {
        Ok(()) => tracing::info!(keys = hotkey::DEFAULT, "marker hotkey ready"),
        Err(error) if cfg!(windows) => emit(Event::Note {
            text: format!("{error:#}"),
        }),
        Err(error) => tracing::info!("{error:#}"),
    }
    match share::marker_folder() {
        Ok(folder) => {
            std::thread::spawn(move || {
                loop {
                    hotkey::collect_requests(&folder, &CONTROL);
                    std::thread::sleep(MARKER_POLL);
                }
            });
        }
        Err(error) => tracing::warn!("markers from the command line are off: {error:#}"),
    }
}

/// Progress for people, on standard error.
#[derive(Default)]
struct Progress {
    live: bool,
    total: usize,
}

impl Progress {
    /// Text that the next live update overwrites, only on a real terminal.
    fn live(&mut self, text: &str) {
        if io::stderr().is_terminal() {
            eprint!("\r\x1b[K{text}");
            let _ = io::stderr().flush();
            self.live = true;
        }
    }

    fn line(&mut self, text: &str) {
        if std::mem::take(&mut self.live) {
            eprint!("\r\x1b[K");
        }
        eprintln!("{text}");
    }

    fn show(&mut self, event: &Event) {
        match event {
            Event::SessionStarted { session, plan } => {
                self.line(&format!(
                    "{}: {} runs. Press Ctrl+C to stop.",
                    session.workload_name,
                    plan.len()
                ));
            }
            Event::Preflight { checks } => {
                for check in checks.iter().filter(|check| check.level != Level::Ok) {
                    self.line(&format!("  Check: {}: {}", check.name, check.detail));
                }
            }
            Event::RunStarted { planned, total } => {
                self.total = *total;
                self.live(&format!(
                    "Run {}/{total} {}",
                    planned.order + 1,
                    planned.variant_name
                ));
            }
            Event::Tick {
                sample,
                cpu_pct,
                frames,
                ..
            } => {
                let fps = frames
                    .last()
                    .map(|frame| format!("  {:.0} FPS", 1000.0 / frame.ms))
                    .unwrap_or_default();
                self.live(&format!(
                    "  {:.1} s  CPU {cpu_pct:.0}%  memory {}{fps}",
                    sample.at(),
                    tb_core::format_bytes(sample.resident_bytes as f64),
                ));
            }
            Event::Marker { marker } => {
                self.line(&format!("  Marker at {:.1} s: {}", marker.t, marker.label));
            }
            Event::RunFinished { run } => {
                let kind = if run.warmup { "warmup" } else { "measured" };
                let headline = [
                    tb_core::Metric::AvgFps,
                    tb_core::Metric::WallClock,
                    tb_core::Metric::Throughput,
                    tb_core::Metric::CpuTime,
                    tb_core::Metric::MemPeak,
                ]
                .into_iter()
                .filter_map(|m| Some(format!("{} {}", m.label(), m.format(run.metrics.get(m)?))))
                .collect::<Vec<_>>()
                .join(", ");
                let state = match &run.status {
                    tb_core::RunStatus::Ok => String::new(),
                    tb_core::RunStatus::Aborted => "  STOPPED".into(),
                    tb_core::RunStatus::Failed(reason) => format!("  FAILED: {reason}"),
                };
                self.line(&format!(
                    "Run {:>2}/{} {:?} {} ({kind}): {headline}{state}",
                    run.order + 1,
                    self.total,
                    run.slot,
                    run.variant_name
                ));
                for warning in &run.warnings {
                    self.line(&format!("  Note: {warning}"));
                }
            }
            Event::Cooldown {
                elapsed_s,
                target_s,
                cpu_celsius,
                target_celsius,
            } => {
                let temperature = match (cpu_celsius, target_celsius) {
                    (Some(now), Some(target)) => {
                        format!(", CPU {now:.0} °C, waiting for {target:.0}")
                    }
                    _ => String::new(),
                };
                self.live(&format!(
                    "  Cooling down {elapsed_s:.0}/{target_s:.0} s{temperature}"
                ));
            }
            Event::Note { text } => self.line(&format!("  Note: {text}")),
            Event::SessionFinished { .. } => self.line("Done."),
        }
    }
}
