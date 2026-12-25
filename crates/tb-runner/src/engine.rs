//! Runs a whole session: every planned launch, with sampling, cooldowns and markers.

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, anyhow, bail};
use tb_collect::{
    Collector, env,
    platform::PlatformInfo,
    preflight,
    sensors::Sensors,
    tree::{self, Launcher, OwnCpuMeter, ProcessTree, ProcessUse},
};
use tb_core::{
    Cooldown, EnvSnapshot, LaunchSpec, Marker, Os, Run, RunData, RunMeta, RunStatus, Sample,
    Session, SessionSource, SessionStatus, StopCondition, Variant, Workload, new_id, stats,
};
use tb_frames::{CaptureRequest, FrameCapture};
use tracing::{debug, info, warn};

use crate::{
    input::{self, Player},
    launch::{self, Recipe, Scheduling},
    plan::plan,
    session::{Event, PlannedRun, SessionRequest},
};

/// Exit is noticed within this time once the launched program is gone but helpers remain.
const TREE_POLL: Duration = Duration::from_millis(5);
const FIRST_READING: Duration = Duration::from_millis(10);
/// Longest wait before looking at abort requests and markers again.
const RESPONSE: Duration = Duration::from_millis(50);
const TICK: Duration = Duration::from_millis(95);
const PROCESS_TABLE: Duration = Duration::from_millis(500);
const STOP_GRACE: Duration = Duration::from_secs(5);
const STEAM_START: Duration = Duration::from_secs(240);
const ATTACH_WAIT: Duration = Duration::from_secs(300);
/// How much of the program's output is searched for a throughput number, and how much is kept.
const OUTPUT_SEARCHED: u64 = 1 << 20;
const OUTPUT_KEPT: usize = 4000;
/// Raw capture files and program output are kept for this many sessions.
const KEPT_SESSIONS: usize = 10;

/// Where finished work goes.
pub trait Sink {
    fn save_session(&self, session: &Session) -> Result<()>;
    fn save_run(&self, data: &RunData) -> Result<()>;
}

/// Thread-safe remote control for a running session.
#[derive(Default)]
pub struct Control {
    abort: AtomicBool,
    markers: Mutex<Vec<(Instant, String)>>,
}

impl Control {
    pub const fn new() -> Self {
        Self {
            abort: AtomicBool::new(false),
            markers: Mutex::new(Vec::new()),
        }
    }
    /// Stop the current run and end the session. Finished runs are kept.
    pub fn abort(&self) {
        self.abort.store(true, Ordering::SeqCst);
    }
    pub fn aborted(&self) -> bool {
        self.abort.load(Ordering::SeqCst)
    }
    /// Drop a marker at this moment in the current run.
    pub fn marker(&self, label: impl Into<String>) {
        self.marker_at(Instant::now(), label);
    }
    pub fn marker_at(&self, at: Instant, label: impl Into<String>) {
        self.markers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((at, label.into()));
    }
    pub(crate) fn take_markers(&self) -> Vec<(Instant, String)> {
        std::mem::take(&mut *self.markers.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

pub struct Engine<'a> {
    pub info: PlatformInfo,
    /// Raw files of each run go in a folder below this one.
    pub work_dir: PathBuf,
    pub tool_version: String,
    pub sink: &'a dyn Sink,
    pub control: &'a Control,
    pub emit: &'a dyn Fn(Event),
    /// Latest stored snapshots of the two variants, for the pre-flight checks.
    pub previous_env: Vec<EnvSnapshot>,
}

/// Why the sampling loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Exited,
    /// The workload's own duration was reached.
    Duration,
    TimeLimit,
    Aborted,
}

struct Recording {
    end: End,
    wall_time: Duration,
    program_time: Duration,
    samples: Vec<Sample>,
    markers: Vec<Marker>,
}

impl Engine<'_> {
    pub fn run(&self, request: &SessionRequest) -> Result<Session> {
        let workload = &request.workload;
        let find = |id: &str| {
            workload
                .variant(id)
                .with_context(|| format!("the workload has no variant \"{id}\""))
        };
        let a = find(&request.variant_a)?;
        let b = request.variant_b.as_deref().map(find).transpose()?;
        if !(1.0..=100.0).contains(&request.protocol.sample_hz) {
            bail!("the sample rate must be between 1 and 100 a second");
        }
        if request.protocol.measured_runs == 0 {
            bail!("at least one measured run is needed");
        }

        input::check(&workload.input_script)?;

        let plan = plan(&request.protocol, a, b);
        let mut session = Session {
            id: new_id(),
            workload_id: workload.id.clone(),
            workload_name: workload.name.clone(),
            workload: workload.clone(),
            variant_a: a.id.clone(),
            variant_b: b.map(|b| b.id.clone()),
            protocol: request.protocol.clone(),
            started_at: chrono::Utc::now(),
            finished_at: None,
            status: SessionStatus::Running,
            machine: self
                .info
                .hostname
                .clone()
                .unwrap_or_else(|| "this machine".into()),
            os: Os::current(),
            fingerprint: self.info.fingerprint.clone(),
            source: SessionSource::Local,
            notes: String::new(),
        };
        info!(session = session.id, workload = workload.name, ?request.protocol, "session starting");
        debug!(workload = ?workload, "workload");
        self.sink.save_session(&session)?;
        (self.emit)(Event::SessionStarted {
            session: Box::new(session.clone()),
            plan: plan.clone(),
        });

        let folder = self.work_dir.join(&session.id[..12]);
        prune(&self.work_dir);
        let outcome = self.runs(&session, workload, &plan, &folder);

        session.finished_at = Some(chrono::Utc::now());
        session.status = match &outcome {
            _ if self.control.aborted() => SessionStatus::Aborted,
            Ok(()) => SessionStatus::Complete,
            Err(error) => SessionStatus::Failed(format!("{error:#}")),
        };
        match &outcome {
            Ok(()) => info!(status = ?session.status, "session finished"),
            Err(error) => tracing::error!("session failed: {error:#}"),
        }
        self.sink.save_session(&session)?;
        (self.emit)(Event::SessionFinished {
            session: Box::new(session.clone()),
        });
        Ok(session)
    }

    fn runs(
        &self,
        session: &Session,
        workload: &Workload,
        plan: &[PlannedRun],
        folder: &Path,
    ) -> Result<()> {
        let variant = |planned: &PlannedRun| {
            workload
                .variant(&planned.variant_id)
                .expect("the plan only uses variants found above")
        };
        let mut variants: Vec<&Variant> = plan.iter().map(variant).collect();
        variants.sort_by(|x, y| x.id.cmp(&y.id));
        variants.dedup_by(|x, y| x.id == y.id);
        let checks = preflight::preflight(workload, &variants, &self.previous_env);
        for check in &checks {
            info!(level = ?check.level, "pre-flight: {}: {}", check.name, check.detail);
        }
        (self.emit)(Event::Preflight { checks });

        let (mut sensors, notes) = Sensors::open();
        notes.into_iter().for_each(|text| self.note(text));
        let idle = idle_temperature(&mut sensors);
        info!(?idle, "idle CPU temperature");

        let mut launcher = None;
        let mut failures = [0, 0];
        for planned in plan {
            if planned.order > 0 {
                self.cool_down(session.protocol.cooldown, idle, &mut sensors);
            }
            if self.control.aborted() {
                return Ok(());
            }
            info!(?planned, "run starting");
            (self.emit)(Event::RunStarted {
                planned: planned.clone(),
                total: plan.len(),
            });
            let files = folder.join(format!("{:02}-{:?}", planned.order, planned.slot));
            let data = self
                .one_run(
                    session,
                    workload,
                    variant(planned),
                    planned,
                    &files,
                    &mut launcher,
                    &mut sensors,
                )
                .with_context(|| format!("could not run \"{}\"", planned.variant_name))?;
            info!(
                status = ?data.meta.status,
                wall_s = data.run.wall_time.as_secs_f64(),
                samples = data.run.samples.len(),
                frames = data.frames.as_ref().map(|f| f.frames.len()),
                exit_code = data.run.exit_code,
                "run finished"
            );
            for warning in &data.meta.warnings {
                warn!("{warning}");
            }
            self.sink
                .save_run(&data)
                .context("could not save the run")?;
            let failure = match &data.meta.status {
                RunStatus::Failed(reason) => Some(reason.clone()),
                _ => None,
            };
            (self.emit)(Event::RunFinished {
                run: Box::new(data.meta),
            });

            let count = &mut failures[planned.slot as usize];
            *count = if failure.is_some() { *count + 1 } else { 0 };
            if let Some(reason) = failure.filter(|_| *count >= 2) {
                bail!(
                    "\"{}\" failed twice in a row: {reason}",
                    planned.variant_name
                );
            }
        }
        Ok(())
    }

    fn note(&self, text: impl Into<String>) {
        let text = text.into();
        info!("note: {text}");
        (self.emit)(Event::Note { text });
    }

    #[allow(clippy::too_many_arguments)]
    fn one_run(
        &self,
        session: &Session,
        workload: &Workload,
        variant: &Variant,
        planned: &PlannedRun,
        files: &Path,
        launcher: &mut Option<Launcher>,
        sensors: &mut Sensors,
    ) -> Result<RunData> {
        fs::create_dir_all(files)
            .with_context(|| format!("could not create {}", files.display()))?;
        let mut warnings = Vec::new();
        let mut env = env::snapshot(&self.info, variant);
        env.tool_version = Some(self.tool_version.clone());

        let mut capture: Option<Box<dyn FrameCapture>> = None;
        let mut extra_env = Vec::new();
        if workload.capture_frames {
            match tb_frames::start(&CaptureRequest {
                work_dir: files.to_path_buf(),
            }) {
                Ok(started) => {
                    info!(source = started.source, "frame capture started");
                    env.frame_source = Some(started.source);
                    extra_env = started.env;
                    capture = Some(started.capture);
                }
                Err(error) => {
                    let text = format!("Frame timing is not being recorded: {error:#}");
                    self.note(&text);
                    warnings.push(text);
                }
            }
        }
        let player = match workload.input_script.as_slice() {
            [] => None,
            script => {
                Some(Player::new(script, files).context("could not prepare the scripted input")?)
            }
        };
        self.control.take_markers();

        let output_file = files.join("output.txt");
        let started_at = SystemTime::now();
        let own_cpu = OwnCpuMeter::start()?;
        let (mut tree, command) =
            self.start_tree(variant, planned, &extra_env, &output_file, launcher)?;
        // A program that was already running is measured from now, not from when it was opened.
        let attached_late = matches!(variant.launch, LaunchSpec::Attach { .. });
        let origin = if attached_late {
            Instant::now()
        } else {
            tree.started()
        };
        // Frames and samples share one zero point.
        if let Some(capture) = &mut capture {
            capture.launched_at(origin);
        }

        let shared = input::Shared::default();
        let (recording, input_problems) = thread::scope(|scope| {
            let playing =
                player.map(|player| scope.spawn(|| player.play(origin, self.control, &shared)));
            let recording = self.record(
                &mut tree,
                origin,
                attached_late,
                workload,
                session.protocol.sample_hz,
                &own_cpu,
                sensors,
                &mut capture,
                &shared.pids,
            );
            shared.done.store(true, Ordering::Relaxed);
            let problems = playing.map(|thread| thread.join().unwrap_or_default());
            (recording, problems.unwrap_or_default())
        });
        warnings.extend(input_problems);
        // Whatever happened, don't leave the program running, unless it was the user who opened it.
        let ended_by_us = !matches!(&recording, Ok(r) if r.end == End::Exited);
        let mut stop_problem = None;
        if ended_by_us && !attached_late {
            stop_problem = tree.stop(STOP_GRACE).err();
        }
        let recording = recording?;
        if let Some(error) = stop_problem {
            warnings.push(format!(
                "The program could not be stopped completely: {error}"
            ));
        }
        let own_cpu_time = own_cpu.elapsed()?;
        let source = tree.source();
        let exit = tree.finish()?;

        let frames = match capture.map(FrameCapture::finish) {
            None => None,
            Some(Ok(log)) => {
                info!(
                    app = log.app,
                    frames = log.frames.len(),
                    "frame capture finished"
                );
                Some(log)
            }
            Some(Err(error)) => {
                let text = format!("No frame timing for this run: {error:#}");
                self.note(&text);
                warnings.push(text);
                None
            }
        };

        let (output_tail, output) = read_output(&output_file);
        let known_exit = !matches!(
            variant.launch,
            LaunchSpec::Attach { .. } | LaunchSpec::Steam { .. }
        );
        let status = match recording.end {
            End::Aborted => RunStatus::Aborted,
            End::TimeLimit => RunStatus::Failed(format!(
                "it was still running at the time limit of {:.0} s",
                recording.wall_time.as_secs_f64()
            )),
            End::Exited if matches!(workload.stop, StopCondition::Duration { .. }) => {
                RunStatus::Failed(format!(
                    "it exited after {:.1} s, before the set duration was over",
                    recording.wall_time.as_secs_f64()
                ))
            }
            End::Exited if known_exit && exit.code != 0 && !workload.any_exit_code => {
                RunStatus::Failed(format!("it ended with exit code {}", exit_code(exit.code)))
            }
            End::Exited | End::Duration => RunStatus::Ok,
        };

        let run = Run {
            started_at,
            command,
            wall_time: recording.wall_time,
            program_time: recording.program_time,
            exit_code: exit.code,
            source,
            sample_hz: session.protocol.sample_hz.round() as u32,
            samples: recording.samples,
            os_peak_bytes: exit.os_peak_bytes,
            left_running: exit.left_running,
            own_cpu_time,
            env,
        };
        let (metrics, more) =
            stats::summarize(workload, &run, frames.as_ref(), &recording.markers, &output);
        warnings.extend(more);
        let meta = RunMeta {
            id: new_id(),
            session_id: session.id.clone(),
            variant_id: variant.id.clone(),
            variant_name: variant.name.clone(),
            slot: planned.slot,
            order: planned.order,
            warmup: planned.warmup,
            status,
            markers: recording.markers,
            metrics,
            warnings,
            output_tail,
        };
        Ok(RunData { meta, run, frames })
    }

    fn start_tree(
        &self,
        variant: &Variant,
        planned: &PlannedRun,
        extra_env: &[(String, String)],
        output: &Path,
        launcher: &mut Option<Launcher>,
    ) -> Result<(ProcessTree, Vec<String>)> {
        match launch::recipe(variant, extra_env)? {
            Recipe::Launch(mut command) => {
                let file = File::create(output)
                    .with_context(|| format!("could not create {}", output.display()))?;
                command
                    .stdin(std::process::Stdio::null())
                    .stdout(file.try_clone()?)
                    .stderr(file);
                let launcher = match launcher {
                    Some(launcher) => launcher,
                    None => {
                        let new = Launcher::new()?;
                        if let Some(reason) = new.limitation() {
                            self.note(format!(
                                "No cgroup is available, so totals come from /proc and very \
                                 short-lived helpers can be missed. {reason}"
                            ));
                        }
                        launcher.insert(new)
                    }
                };
                info!(?command, order = planned.order, "launching");
                let scheduling = Scheduling::before(variant);
                let tree = launcher.launch(&mut command);
                let mut tree = match tree {
                    Ok(tree) => tree,
                    Err(error) => {
                        scheduling.after(variant, None);
                        let program = command.get_program().to_string_lossy().into_owned();
                        return Err(anyhow!(error).context(format!("could not start {program}")));
                    }
                };
                let root = tree.pids().ok().and_then(|pids| pids.first().copied());
                scheduling.after(variant, root);
                let words = std::iter::once(command.get_program()).chain(command.get_args());
                let words = words
                    .map(|word| word.to_string_lossy().into_owned())
                    .collect();
                Ok((tree, words))
            }
            Recipe::Attach {
                process_name,
                trigger,
            } => {
                let words = vec![variant.launch.describe()];
                let Some(mut trigger) = trigger else {
                    self.note(format!("Waiting for {process_name} to be running..."));
                    let tree = tree::attach(&process_name, ATTACH_WAIT, &self.control.abort);
                    let tree =
                        tree.with_context(|| format!("could not attach to {process_name}"))?;
                    return Ok((tree, words));
                };
                let running = tree::find_processes(&process_name);
                if !running.is_empty() {
                    bail!(
                        "{process_name} is already running. Close it first, so that Steam can start it fresh"
                    );
                }
                info!(?trigger, "asking Steam to start the game");
                trigger.stdin(std::process::Stdio::null());
                trigger
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                trigger.spawn().context("could not start Steam")?;
                let tree = tree::attach(&process_name, STEAM_START, &self.control.abort)
                    .with_context(|| {
                        format!(
                            "Steam was asked to start the game, but no process called \
                             {process_name} appeared. Check the process name in the variant"
                        )
                    })?;
                Ok((tree, words))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &self,
        tree: &mut ProcessTree,
        origin: Instant,
        attached_late: bool,
        workload: &Workload,
        sample_hz: f64,
        own_cpu: &OwnCpuMeter,
        sensors: &mut Sensors,
        capture: &mut Option<Box<dyn FrameCapture>>,
        shared_pids: &Mutex<Vec<u32>>,
    ) -> Result<Recording> {
        let interval = Duration::from_secs_f64(1.0 / sample_hz);
        let limit = match workload.stop {
            StopCondition::Duration { seconds } => Some((seconds, End::Duration)),
            StopCondition::ProcessExit { max_s } => max_s.map(|s| (s, End::TimeLimit)),
        }
        .map(|(seconds, end)| (Duration::from_secs_f64(seconds.max(0.1)), end));

        let base = if attached_late {
            let mut sample = Sample::default();
            tree.collect(&mut sample)?;
            Some(sample)
        } else {
            None
        };
        let cpus = self.info.logical_cpus.unwrap_or(1).max(1);
        let mut samples = vec![Sample::default()];
        let mut markers = Vec::new();
        let mut due = FIRST_READING.min(interval);
        let mut next_tick = Duration::ZERO;
        let mut next_table = Duration::ZERO;
        let mut table: Vec<ProcessUse> = Vec::new();
        let mut frames = Vec::new();
        let mut program_time = None;

        let (end, wall_time) = loop {
            let now = origin.elapsed();
            if self.control.aborted() {
                break (End::Aborted, now);
            }
            if let Some((_, end)) = limit.filter(|(at, _)| now >= *at) {
                break (end, now);
            }
            let until_limit = limit.map_or(RESPONSE, |(at, _)| at - now);
            let pause = due.saturating_sub(now).min(until_limit).min(RESPONSE);
            if program_time.is_some() {
                if tree.is_empty()? {
                    break (End::Exited, origin.elapsed());
                }
                thread::sleep(pause.min(TREE_POLL));
            } else if tree.wait(pause)? {
                let now = origin.elapsed();
                program_time = Some(now);
                if tree.is_empty()? {
                    break (End::Exited, now);
                }
            }

            for (at, label) in self.control.take_markers() {
                let label = if label.is_empty() {
                    format!("marker {}", markers.len() + 1)
                } else {
                    label
                };
                let marker = Marker {
                    t: at.saturating_duration_since(origin).as_secs_f64(),
                    label,
                };
                info!(?marker, "marker");
                markers.push(marker.clone());
                (self.emit)(Event::Marker { marker });
            }

            let now = origin.elapsed();
            if now < due {
                continue;
            }
            let mut sample = take_sample(tree, now, base.as_ref(), own_cpu)?;
            let pids = tree.pids().unwrap_or_default();
            sensors.read(&pids, &mut sample);
            shared_pids
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone_from(&pids);
            if let Some(capture) = capture {
                frames.extend(capture.poll(&pids));
            }
            if now >= next_table {
                next_table = now + PROCESS_TABLE;
                table = tree.processes(cpus).unwrap_or_default();
            }
            samples.push(sample);
            if now >= next_tick {
                next_tick = now + TICK;
                let sample = samples.last().expect("just pushed").clone();
                (self.emit)(Event::Tick {
                    cpu_pct: recent_cpu_pct(&samples, cpus),
                    sample: Box::new(sample),
                    processes: table.clone(),
                    frames: std::mem::take(&mut frames),
                });
            }
            // Skip the ticks we were too late for rather than bunching them up.
            while due <= origin.elapsed() {
                due += interval;
            }
        };
        samples.push(take_sample(tree, wall_time, base.as_ref(), own_cpu)?);
        if let Some(capture) = capture {
            capture.poll(&tree.pids().unwrap_or_default());
        }
        Ok(Recording {
            end,
            wall_time,
            program_time: program_time.unwrap_or(wall_time),
            samples,
            markers,
        })
    }

    /// Waits until `seconds` have passed or the CPU is back near its idle temperature, whichever
    /// comes first. With `max_seconds`, the time alone is not enough: it waits for the temperature
    /// up to that long.
    fn cool_down(&self, cooldown: Cooldown, idle: Option<f64>, sensors: &mut Sensors) {
        let target = cooldown
            .temp_margin_c
            .zip(idle)
            .map(|(margin, idle)| idle + margin);
        let longest = match (cooldown.max_seconds, target) {
            (Some(max), Some(_)) => max.max(cooldown.seconds),
            _ => cooldown.seconds,
        };
        if longest <= 0.0 {
            return;
        }
        let start = Instant::now();
        let mut near_idle = 0;
        loop {
            let elapsed = start.elapsed().as_secs_f64();
            let now = sensors.cpu_celsius();
            // Two readings in a row, so that one odd value does not end the wait.
            near_idle = match (now, target) {
                (Some(now), Some(target)) if now <= target => near_idle + 1,
                _ => 0,
            };
            (self.emit)(Event::Cooldown {
                elapsed_s: elapsed,
                target_s: longest,
                cpu_celsius: now,
                target_celsius: target,
            });
            if near_idle >= 2 || elapsed >= longest || self.control.aborted() {
                info!(elapsed, ?now, ?target, "cooldown over");
                return;
            }
            let wait = Duration::from_secs_f64((longest - elapsed).clamp(0.0, 1.0));
            let until = Instant::now() + wait;
            while Instant::now() < until && !self.control.aborted() {
                thread::sleep(RESPONSE.min(until.saturating_duration_since(Instant::now())));
            }
        }
    }
}

fn idle_temperature(sensors: &mut Sensors) -> Option<f64> {
    let mut readings = Vec::new();
    for _ in 0..5 {
        readings.push(sensors.cpu_celsius()?);
        thread::sleep(Duration::from_millis(200));
    }
    Some(stats::median(&readings))
}

fn take_sample(
    tree: &mut ProcessTree,
    at: Duration,
    base: Option<&Sample>,
    own_cpu: &OwnCpuMeter,
) -> Result<Sample> {
    let mut s = Sample {
        at_us: at.as_micros() as u64,
        ..Sample::default()
    };
    tree.collect(&mut s)?;
    s.own_cpu_us = Some(own_cpu.elapsed()?.as_micros() as u64);
    // What the program did before it was attached to doesn't count.
    let Some(base) = base else {
        return Ok(s);
    };
    s.cpu_user_us = s.cpu_user_us.saturating_sub(base.cpu_user_us);
    s.cpu_system_us = s.cpu_system_us.saturating_sub(base.cpu_system_us);
    s.io_read_bytes = s.io_read_bytes.saturating_sub(base.io_read_bytes);
    s.io_write_bytes = s.io_write_bytes.saturating_sub(base.io_write_bytes);
    let less = |now: &mut Option<u64>, base: Option<u64>| {
        *now = now.zip(base).map(|(now, base)| now.saturating_sub(base));
    };
    less(&mut s.disk_read_bytes, base.disk_read_bytes);
    less(&mut s.disk_write_bytes, base.disk_write_bytes);
    less(&mut s.context_switches, base.context_switches);
    less(&mut s.page_faults, base.page_faults);
    Ok(s)
}

/// CPU use over the last half second or so; two neighbouring samples would be mostly rounding.
fn recent_cpu_pct(samples: &[Sample], cpus: usize) -> f64 {
    let Some(last) = samples.last() else {
        return 0.0;
    };
    let from = samples
        .iter()
        .rev()
        .find(|s| s.at_us + 500_000 <= last.at_us)
        .or(samples.first())
        .expect("not empty");
    let span = last.at_us.saturating_sub(from.at_us);
    if span == 0 {
        return 0.0;
    }
    last.cpu_us().saturating_sub(from.cpu_us()) as f64 / span as f64 / cpus as f64 * 100.0
}

/// The end of the output: a short part to keep, and a longer one to search.
fn read_output(file: &Path) -> (String, String) {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = File::open(file)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(OUTPUT_SEARCHED)))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let text = String::from_utf8_lossy(&read().unwrap_or_default()).into_owned();
    let mut from = text.len().saturating_sub(OUTPUT_KEPT);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    (text[from..].to_string(), text)
}

/// Windows crash codes are only recognisable in hex.
fn exit_code(code: i32) -> String {
    if code < 0 {
        format!("0x{:08X}", code as u32)
    } else {
        code.to_string()
    }
}

/// Removes the raw files of all but the latest sessions.
fn prune(work_dir: &Path) {
    let Ok(entries) = fs::read_dir(work_dir) else {
        return;
    };
    let mut folders: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    folders.sort();
    let extra = folders.len().saturating_sub(KEPT_SESSIONS - 1);
    for (_, folder) in folders.into_iter().take(extra) {
        if let Err(error) = fs::remove_dir_all(&folder) {
            warn!(%error, folder = %folder.display(), "could not remove old raw files");
        }
    }
}
