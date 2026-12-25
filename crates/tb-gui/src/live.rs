//! What is known about the session that is running, built up from its events.

use std::time::Instant;

use tb_collect::checks::Check;
use tb_collect::tree::ProcessUse;
use tb_core::stats::{self, FrameStats};
use tb_core::{Frame, Marker, RunMeta, RunStatus, Sample, Session, SessionStatus};
use tb_runner::session::{Command, Event, PlannedRun, SessionRequest};

use crate::runner::{LiveHandle, LiveMsg};

/// One reading, reduced to what the graphs need.
#[derive(Debug, Clone, Copy)]
pub struct Point {
    pub t: f64,
    pub cpu_pct: f64,
    pub memory: f64,
}

/// The run being measured.
pub struct Current {
    pub planned: PlannedRun,
    pub points: Vec<Point>,
    pub sample: Sample,
    pub cpu_pct: f64,
    /// TestIng-bench's own share of the machine since the previous reading.
    pub own_cpu_pct: Option<f64>,
    pub processes: Vec<ProcessUse>,
    pub frames: Vec<Frame>,
    pub frame_stats: Option<FrameStats>,
    stats_at: f64,
    pub markers: Vec<Marker>,
}

#[derive(Debug, Clone, Copy)]
pub struct Cooldown {
    pub elapsed_s: f64,
    pub target_s: f64,
    pub cpu_celsius: Option<f64>,
    pub target_celsius: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Finished,
    Aborted,
    Problem(String),
}

pub struct Live {
    handle: LiveHandle,
    pub request: SessionRequest,
    /// Logical CPUs, to put our own CPU time on the same scale as the program's.
    cpus: Option<usize>,
    pub session: Option<Session>,
    pub plan: Vec<PlannedRun>,
    pub done: Vec<RunMeta>,
    pub current: Option<Current>,
    pub cooldown: Option<Cooldown>,
    pub notes: Vec<String>,
    pub checks: Vec<Check>,
    pub outcome: Option<Outcome>,
    pub aborting: Option<Instant>,
    /// Show the whole run instead of the last frames.
    pub whole_run: bool,
}

impl Live {
    pub fn new(request: SessionRequest, handle: LiveHandle, cpus: Option<usize>) -> Self {
        Self {
            handle,
            request,
            cpus,
            session: None,
            plan: Vec::new(),
            done: Vec::new(),
            current: None,
            cooldown: None,
            notes: Vec::new(),
            checks: Vec::new(),
            outcome: None,
            aborting: None,
            whole_run: false,
        }
    }

    pub fn running(&self) -> bool {
        self.outcome.is_none()
    }

    /// Takes in everything that arrived. True if the session ended just now.
    pub fn poll(&mut self) -> bool {
        let was_running = self.running();
        loop {
            match self.handle.events.try_recv() {
                Ok(LiveMsg::Event(event)) => self.apply(*event),
                Ok(LiveMsg::Ended { problem }) => {
                    self.current = None;
                    self.cooldown = None;
                    match problem {
                        Some(problem) => self.outcome = Some(Outcome::Problem(problem)),
                        None if self.outcome.is_none() => self.outcome = Some(Outcome::Finished),
                        None => {}
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if self.outcome.is_none() {
                        self.outcome = Some(Outcome::Problem(
                            "The connection to the measuring program was lost.".into(),
                        ));
                    }
                    break;
                }
            }
        }
        was_running && !self.running()
    }

    pub fn apply(&mut self, event: Event) {
        match event {
            Event::SessionStarted { session, plan } => {
                self.session = Some(*session);
                self.plan = plan;
            }
            Event::Preflight { checks } => self.checks = checks,
            Event::RunStarted { planned, .. } => {
                self.cooldown = None;
                self.current = Some(Current {
                    planned,
                    points: Vec::new(),
                    sample: Sample::default(),
                    cpu_pct: 0.0,
                    own_cpu_pct: None,
                    processes: Vec::new(),
                    frames: Vec::new(),
                    frame_stats: None,
                    stats_at: 0.0,
                    markers: Vec::new(),
                });
            }
            Event::Tick {
                sample,
                cpu_pct,
                processes,
                frames,
            } => {
                let Some(run) = &mut self.current else { return };
                let (t, elapsed) = (sample.at(), sample.at() - run.sample.at());
                if let (Some(now), Some(before), Some(cpus)) =
                    (sample.own_cpu_us, run.sample.own_cpu_us, self.cpus)
                    && elapsed > 0.0
                {
                    let used = now.saturating_sub(before) as f64 / 1e6;
                    run.own_cpu_pct = Some(used / elapsed / cpus as f64 * 100.0);
                }
                run.points.push(Point {
                    t,
                    cpu_pct,
                    memory: sample.resident_bytes as f64,
                });
                run.sample = *sample;
                run.cpu_pct = cpu_pct;
                run.processes = processes;
                run.frames.extend(frames);
                // Sorting every frame of a long run is not free, so once a second is enough.
                if !run.frames.is_empty() && (run.frame_stats.is_none() || t - run.stats_at >= 1.0)
                {
                    let ms: Vec<f64> = run.frames.iter().map(|f| f.ms).collect();
                    run.frame_stats = stats::frame_stats(&ms);
                    run.stats_at = t;
                }
            }
            Event::Marker { marker } => {
                if let Some(run) = &mut self.current {
                    run.markers.push(marker);
                }
            }
            Event::RunFinished { run } => {
                self.current = None;
                self.done.push(*run);
            }
            Event::Cooldown {
                elapsed_s,
                target_s,
                cpu_celsius,
                target_celsius,
            } => {
                self.cooldown = Some(Cooldown {
                    elapsed_s,
                    target_s,
                    cpu_celsius,
                    target_celsius,
                });
            }
            Event::Note { text } => {
                if self.notes.last() != Some(&text) {
                    self.notes.push(text);
                }
            }
            Event::SessionFinished { session } => {
                self.current = None;
                self.cooldown = None;
                self.outcome = Some(match &session.status {
                    SessionStatus::Aborted => Outcome::Aborted,
                    SessionStatus::Failed(why) => Outcome::Problem(why.clone()),
                    _ => Outcome::Finished,
                });
                self.session = Some(*session);
            }
        }
    }

    pub fn drop_marker(&mut self) {
        let number = self.current.as_ref().map_or(0, |run| run.markers.len()) + 1;
        self.send(Command::Marker {
            label: format!("marker {number}"),
        });
    }

    pub fn abort(&mut self) {
        self.aborting = Some(Instant::now());
        self.send(Command::Abort);
    }

    pub fn force_stop(&self) {
        (self.handle.force_stop)();
    }

    fn send(&self, command: Command) {
        if self.handle.commands.send(command).is_err() {
            tracing::warn!("the session no longer takes commands");
        }
    }

    /// How long this run will probably take, from earlier runs of the same variant.
    pub fn expected_s(&self) -> Option<f64> {
        if let tb_core::StopCondition::Duration { seconds } = self.request.workload.stop {
            return Some(seconds);
        }
        let id = &self.current.as_ref()?.planned.variant_id;
        let times: Vec<f64> = self
            .done
            .iter()
            .filter(|run| run.variant_id == *id && run.status == RunStatus::Ok)
            .filter_map(|run| run.metrics.get(tb_core::Metric::WallClock))
            .collect();
        (!times.is_empty()).then(|| stats::median(&times))
    }
}

/// How to drop a marker while the tested program has the focus.
pub const MARKER_KEYS: &str = if cfg!(windows) {
    "Ctrl+Alt+M"
} else {
    "a key bound to \"testing-bench mark\""
};
