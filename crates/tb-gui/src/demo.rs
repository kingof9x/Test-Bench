//! `--demo`: made-up data and a simulated session, without touching the store or any program.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use anyhow::{Result, bail};
use chrono::{TimeDelta, Utc};
use tb_collect::checks::{Check, Level};
use tb_collect::tree::ProcessUse;
use tb_core::compare::CompareInput;
use tb_core::stats::summarize;
use tb_core::{
    Frame, FrameLog, FrameSource, HwFingerprint, Id, LaunchSpec, Marker, Metric, Os, Protocol,
    RunData, RunMeta, RunStatus, Sample, Session, SessionSource, SessionStatus, Slot, Variant,
    Workload, demo, new_id,
};
use tb_runner::session::{Command, Event, PlannedRun, SessionRequest};
use tb_store::SessionEntry;

use crate::backend::{Backend, FileDialog, Machine};
use crate::runner::{LiveHandle, LiveMsg, Wake};

type Stored = (Session, Vec<RunData>);

/// Repeatable noise, 0 to 1.
struct Noise(u64);

impl Noise {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }
}

pub struct DemoBackend {
    workloads: Mutex<Vec<Workload>>,
    sessions: Arc<Mutex<Vec<Stored>>>,
    /// 1.0 is real time.
    speed: f64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A finished session holding the given runs.
pub fn session_of(workload: &Workload, sides: &[&CompareInput], days_ago: i64) -> Stored {
    let started_at = Utc::now() - TimeDelta::days(days_ago);
    let mut runs: Vec<RunData> = sides.iter().flat_map(|side| side.runs.clone()).collect();
    let id = new_id();
    for run in &mut runs {
        run.meta.id = new_id();
        run.meta.session_id = id.clone();
        run.run.started_at =
            (started_at + TimeDelta::minutes(i64::from(run.meta.order) * 3)).into();
    }
    runs.sort_by_key(|run| run.meta.order);
    let variant = |i: usize| {
        sides
            .get(i)
            .and_then(|side| side.runs.first())
            .map(|run| run.meta.variant_id.clone())
    };
    let linux = runs
        .first()
        .and_then(|run| run.run.env.os.as_deref())
        .is_some_and(|os| os.contains("Linux"));
    let session = Session {
        id,
        workload_id: workload.id.clone(),
        workload_name: workload.name.clone(),
        workload: workload.clone(),
        variant_a: variant(0).unwrap_or_default(),
        variant_b: variant(1),
        protocol: Protocol::default(),
        started_at,
        finished_at: Some(started_at + TimeDelta::minutes(38)),
        status: SessionStatus::Complete,
        machine: "demo-pc".into(),
        os: if linux { Os::Linux } else { Os::Windows },
        fingerprint: demo::fingerprint(),
        source: SessionSource::Local,
        notes: String::new(),
    };
    (session, runs)
}

/// The same runs with every duration and rate changed by a factor.
fn scaled(input: &CompareInput, variant: &Variant, factor: f64) -> CompareInput {
    let mut out = input.clone();
    out.label = variant.name.clone();
    for run in &mut out.runs {
        run.meta.variant_id = variant.id.clone();
        run.meta.variant_name = variant.name.clone();
        for (metric, value) in &mut run.meta.metrics.0 {
            match metric {
                Metric::WallClock | Metric::CpuTime => *value *= factor,
                Metric::Throughput | Metric::AvgFps => *value /= factor,
                _ => {}
            }
        }
    }
    out
}

impl DemoBackend {
    pub fn new(speed: f64) -> Self {
        let (game, native, proton) = demo::game();
        let (mut app, old, new) = demo::app();
        let mut sessions = vec![
            session_of(&game, &[&native, &proton], 1),
            session_of(&app, &[&old, &new], 2),
            session_of(&game, &[&native], 5),
            session_of(&game, &[&proton], 6),
        ];
        sessions[2].0.source = SessionSource::Imported;

        let mut other = session_of(&app, &[&old, &new], 9);
        other.0.machine = "other-pc".into();
        other.0.fingerprint =
            HwFingerprint::new("AMD Ryzen 7 5800X", "1002:73bf", 32 << 30, "Other board");
        sessions.push(other);

        // Earlier versions, for the progress view.
        for (i, (version, factor)) in [("4.2.0", 1.16), ("4.1.0", 1.21), ("4.0.0", 1.34)]
            .into_iter()
            .enumerate()
        {
            let mut variant = app.variants[0].clone();
            variant.id = format!("demo-old-{i}");
            variant.name = version.into();
            variant.software_version = Some(version.into());
            app.variants.push(variant.clone());
            sessions.push(session_of(
                &app,
                &[&scaled(&old, &variant, factor)],
                20 + 15 * i as i64,
            ));
        }
        app.variants.truncate(2);
        Self {
            workloads: Mutex::new(vec![game, app]),
            sessions: Arc::new(Mutex::new(sessions)),
            speed,
        }
    }

    /// A library with nothing in it, as on first start.
    pub fn empty(speed: f64) -> Self {
        Self {
            workloads: Mutex::default(),
            sessions: Arc::default(),
            speed,
        }
    }
}

impl Backend for DemoBackend {
    fn machine(&self) -> Result<Machine> {
        Ok(Machine {
            name: "demo-pc".into(),
            platform: "Demo mode (made-up data)".into(),
            logical_cpus: Some(32),
            fingerprint: Some(demo::fingerprint()),
        })
    }

    fn can_run(&self, _: &LaunchSpec) -> bool {
        true
    }

    fn workloads(&self) -> Result<Vec<Workload>> {
        let mut all = lock(&self.workloads).clone();
        all.sort_by_key(|w| w.name.to_lowercase());
        Ok(all)
    }

    fn save_workload(&self, workload: &Workload) -> Result<()> {
        let mut all = lock(&self.workloads);
        all.retain(|w| w.id != workload.id);
        all.push(workload.clone());
        Ok(())
    }

    fn delete_workload(&self, id: &str) -> Result<()> {
        lock(&self.workloads).retain(|w| w.id != id);
        Ok(())
    }

    fn sessions(&self) -> Result<Vec<SessionEntry>> {
        let mut all: Vec<_> = lock(&self.sessions)
            .iter()
            .map(|(session, runs)| SessionEntry {
                session: session.clone(),
                runs: runs.iter().map(|run| run.meta.clone()).collect(),
            })
            .collect();
        all.sort_by_key(|entry| std::cmp::Reverse(entry.session.started_at));
        Ok(all)
    }

    fn session_data(&self, id: &str) -> Result<Vec<RunData>> {
        match lock(&self.sessions).iter().find(|(s, _)| s.id == id) {
            Some((_, runs)) => Ok(runs.clone()),
            None => bail!("there is no session {id}"),
        }
    }

    fn delete_session(&self, id: &str) -> Result<()> {
        lock(&self.sessions).retain(|(s, _)| s.id != id);
        Ok(())
    }

    fn preflight(&self, _: &Workload, _: &[Variant]) -> Result<Vec<Check>> {
        let check = |level, detail: &str, fix: Option<&str>| Check {
            name: String::new(),
            level,
            detail: detail.into(),
            fix: fix.map(Into::into),
        };
        Ok(vec![
            check(Level::Ok, "AC power, High performance plan", None),
            check(
                Level::Ok,
                "Same resolution and refresh in A and B (2560×1440 @ 165)",
                None,
            ),
            check(
                Level::Warn,
                "VRR is on: frametimes follow the game, not the display",
                Some("Turn it off if you want to compare fixed refresh rates."),
            ),
            check(Level::Ok, "CPU 44 °C, GPU 41 °C: idle", None),
        ])
    }

    fn start(&self, request: &SessionRequest, wake: Wake) -> Result<LiveHandle> {
        let (events, receiver) = mpsc::channel();
        let (commands, inbox) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (request, stopped) = (request.clone(), stop.clone());
        let (sessions, speed) = (self.sessions.clone(), self.speed);
        std::thread::spawn(move || {
            let send = |event| {
                let _ = events.send(LiveMsg::Event(Box::new(event)));
                wake();
            };
            let stored = simulate(&request, speed, &inbox, &stopped, &send);
            let problem = stored.is_none().then(|| "Stopped by force.".to_owned());
            if let Some((session, runs)) = stored {
                lock(&sessions).push((session.clone(), runs));
                send(Event::SessionFinished {
                    session: Box::new(session),
                });
            }
            let _ = events.send(LiveMsg::Ended { problem });
            wake();
        });
        Ok(LiveHandle {
            events: receiver,
            commands,
            force_stop: Box::new(move || stop.store(true, Ordering::Relaxed)),
        })
    }

    fn export_bundle(&self, _: &[Id], _: &Path) -> Result<()> {
        bail!("Demo mode has nothing real to export.")
    }

    fn import_bundle(&self, _: &Path) -> Result<Vec<Session>> {
        bail!("Demo mode does not import files.")
    }

    fn choose_file(&self, _: FileDialog) -> Option<PathBuf> {
        None
    }

    fn open_path(&self, path: &Path) -> Result<()> {
        crate::backend::open_with_system(path)
    }

    fn log_dir(&self) -> Result<PathBuf> {
        bail!("Demo mode writes no log.")
    }

    fn report_dir(&self) -> Result<PathBuf> {
        Ok(std::env::temp_dir().join("testing-bench-demo"))
    }

    fn write_diagnostics(&self, _: &Path) -> Result<()> {
        bail!("Demo mode has nothing to diagnose.")
    }
}

/// Warmups first, then A B B A A B B A...
pub fn plan(request: &SessionRequest) -> Vec<PlannedRun> {
    let variant = |slot| {
        let id = match slot {
            Slot::A => Some(&request.variant_a),
            Slot::B => request.variant_b.as_ref(),
        };
        id.and_then(|id| request.workload.variant(id))
    };
    let mut slots = Vec::new();
    for pair in 0..request.protocol.warmup_runs + request.protocol.measured_runs {
        let warmup = pair < request.protocol.warmup_runs;
        let turned = !warmup && (pair - request.protocol.warmup_runs) % 2 == 1;
        let order = if turned {
            [Slot::B, Slot::A]
        } else {
            [Slot::A, Slot::B]
        };
        slots.extend(order.map(|slot| (slot, warmup)));
    }
    slots
        .into_iter()
        .filter_map(|(slot, warmup)| Some((slot, warmup, variant(slot)?)))
        .enumerate()
        .map(|(order, (slot, warmup, v))| PlannedRun {
            order: order as u32,
            slot,
            warmup,
            variant_id: v.id.clone(),
            variant_name: v.name.clone(),
        })
        .collect()
}

/// None if it was stopped by force.
fn simulate(
    request: &SessionRequest,
    speed: f64,
    inbox: &mpsc::Receiver<Command>,
    stopped: &AtomicBool,
    send: &dyn Fn(Event),
) -> Option<Stored> {
    const RUN_S: f64 = 12.0;
    const COOLDOWN_S: f64 = 3.0;
    const TICK_S: f64 = 0.1;
    let workload = &request.workload;
    let plan = plan(request);
    let mut session = Session {
        id: new_id(),
        workload_id: workload.id.clone(),
        workload_name: workload.name.clone(),
        workload: workload.clone(),
        variant_a: request.variant_a.clone(),
        variant_b: request.variant_b.clone(),
        protocol: request.protocol.clone(),
        started_at: Utc::now(),
        finished_at: None,
        status: SessionStatus::Running,
        machine: "demo-pc".into(),
        os: Os::current(),
        fingerprint: demo::fingerprint(),
        source: SessionSource::Local,
        notes: String::new(),
    };
    send(Event::SessionStarted {
        session: Box::new(session.clone()),
        plan: plan.clone(),
    });
    send(Event::Note {
        text: "This is a simulation: nothing is being launched.".into(),
    });
    let pause = || std::thread::sleep(Duration::from_secs_f64(TICK_S / speed));
    let mut rng = Noise(88_172_645_463_325_252);
    let mut runs = Vec::new();
    let mut aborted = false;
    let total = plan.len();

    'session: for planned in plan {
        if planned.order > 0 {
            for i in 0..=(COOLDOWN_S / TICK_S) as u32 {
                let elapsed_s = f64::from(i) * TICK_S;
                send(Event::Cooldown {
                    elapsed_s,
                    target_s: COOLDOWN_S,
                    cpu_celsius: Some(68.0 - elapsed_s * 7.0),
                    target_celsius: Some(47.0),
                });
                pause();
                if stopped.load(Ordering::Relaxed) {
                    return None;
                }
                if inbox.try_iter().any(|c| c == Command::Abort) {
                    aborted = true;
                    break 'session;
                }
            }
        }
        send(Event::RunStarted {
            planned: planned.clone(),
            total,
        });
        let b = planned.slot == Slot::B;
        let (base_ms, jitter, hitch) = if b {
            (9.4, 2.4, 0.012)
        } else {
            (8.6, 1.6, 0.004)
        };
        let run_s = RUN_S * if b { 1.0 } else { 0.95 } * (1.0 + rng.unit() * 0.01);
        let mut frame_t = 1.5;
        let (mut frames, mut samples) = (Vec::new(), Vec::new());
        let mut markers: Vec<Marker> = Vec::new();
        for i in 1..=(run_s / TICK_S) as u32 {
            let t = f64::from(i) * TICK_S;
            let ramp = (t / 3.0).min(1.0);
            let cpu_pct = (if b { 58.0 } else { 49.0 }) * ramp + rng.unit() * 6.0;
            let mut new = Vec::new();
            while workload.capture_frames && frame_t < t {
                let spike = if rng.unit() < hitch {
                    8.0 + rng.unit() * 18.0
                } else {
                    0.0
                };
                let ms = base_ms + (rng.unit() - 0.5) * jitter + spike;
                frame_t += ms / 1000.0;
                new.push(Frame { t: frame_t, ms });
            }
            frames.extend_from_slice(&new);
            let gib = f64::from(1 << 30);
            let sample = Sample {
                at_us: (t * 1e6) as u64,
                cpu_user_us: (t * cpu_pct * 0.27e6) as u64,
                cpu_system_us: (t * cpu_pct * 0.05e6) as u64,
                processes: 3,
                resident_bytes: (10.0 * ramp * gib) as u64,
                io_read_bytes: (ramp * 2.0e9) as u64,
                gpu_pct: Some(94.0 * ramp),
                gpu_memory_bytes: Some((8.9 * ramp * gib) as u64),
                gpu_watts: Some(120.0 + 167.0 * ramp),
                gpu_celsius: Some(50.0 + 18.0 * ramp),
                cpu_celsius: Some(48.0 + 23.0 * ramp),
                own_cpu_us: Some((t * 0.19e6) as u64),
                ..Sample::default()
            };
            samples.push(sample.clone());
            let process = |pid, name: &str, cpu_pct, resident: f64| ProcessUse {
                pid,
                name: name.into(),
                cpu_pct,
                resident_bytes: resident as u64,
            };
            send(Event::Tick {
                sample: Box::new(sample),
                cpu_pct,
                processes: vec![
                    process(4120, "demo.exe", cpu_pct * 0.95, 9.8 * ramp * gib),
                    process(4188, "helper.exe", cpu_pct * 0.04, 3.8e7),
                    process(4032, "launcher.exe", 0.4, 2.1e8),
                ],
                frames: new,
            });
            if i == 60 {
                let marker = Marker {
                    t,
                    label: "bench start".into(),
                };
                markers.push(marker.clone());
                send(Event::Marker { marker });
            }
            pause();
            if stopped.load(Ordering::Relaxed) {
                return None;
            }
            for command in inbox.try_iter() {
                match command {
                    Command::Marker { label } => {
                        let marker = Marker { t, label };
                        markers.push(marker.clone());
                        send(Event::Marker { marker });
                    }
                    Command::Abort => aborted = true,
                }
            }
            if aborted {
                break;
            }
        }
        let data = record(
            workload, &session, &planned, samples, frames, markers, aborted,
        );
        send(Event::RunFinished {
            run: Box::new(data.meta.clone()),
        });
        runs.push(data);
        if aborted {
            break;
        }
    }
    session.finished_at = Some(Utc::now());
    session.status = if aborted {
        SessionStatus::Aborted
    } else {
        SessionStatus::Complete
    };
    Some((session, runs))
}

fn record(
    workload: &Workload,
    session: &Session,
    planned: &PlannedRun,
    samples: Vec<Sample>,
    frames: Vec<Frame>,
    markers: Vec<Marker>,
    aborted: bool,
) -> RunData {
    let mut run = demo::blank_run(samples.last().map_or(0.0, Sample::at));
    run.started_at = std::time::SystemTime::now();
    run.samples = samples;
    run.env.logical_cpus = Some(32);
    let frames = (!frames.is_empty()).then(|| FrameLog {
        source: FrameSource::PresentMon,
        source_version: None,
        app: "demo.exe".into(),
        present_mode: None,
        frames,
    });
    // There is no output to read a throughput from, so one is made up and nothing is missing.
    let (mut metrics, _) = summarize(workload, &run, frames.as_ref(), &markers, "");
    if workload.throughput.is_some() {
        metrics.set(
            Metric::Throughput,
            12_000.0 / run.wall_time.as_secs_f64().max(0.1),
        );
    }
    RunData {
        meta: RunMeta {
            id: new_id(),
            session_id: session.id.clone(),
            variant_id: planned.variant_id.clone(),
            variant_name: planned.variant_name.clone(),
            slot: planned.slot,
            order: planned.order,
            warmup: planned.warmup,
            status: if aborted {
                RunStatus::Aborted
            } else {
                RunStatus::Ok
            },
            markers,
            metrics,
            warnings: Vec::new(),
            output_tail: String::new(),
        },
        run,
        frames,
    }
}
