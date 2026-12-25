//! What a session reports while it runs. The CLI prints these as JSON lines for the GUI.

use serde::{Deserialize, Serialize};
use tb_collect::{checks::Check, tree::ProcessUse};
use tb_core::{Frame, Marker, Protocol, RunMeta, Sample, Session, Slot, Workload};

/// What to run. `variant_b: None` repeats a single variant. Variants are ids.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRequest {
    pub workload: Workload,
    pub variant_a: String,
    pub variant_b: Option<String>,
    pub protocol: Protocol,
}

/// One planned launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedRun {
    pub order: u32,
    pub slot: Slot,
    pub warmup: bool,
    pub variant_id: String,
    pub variant_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    SessionStarted {
        session: Box<Session>,
        plan: Vec<PlannedRun>,
    },
    Preflight {
        checks: Vec<Check>,
    },
    RunStarted {
        planned: PlannedRun,
        total: usize,
    },
    /// About ten times a second during a run. `frames` holds only the new ones.
    Tick {
        sample: Box<Sample>,
        cpu_pct: f64,
        processes: Vec<ProcessUse>,
        frames: Vec<Frame>,
    },
    Marker {
        marker: Marker,
    },
    RunFinished {
        run: Box<RunMeta>,
    },
    Cooldown {
        elapsed_s: f64,
        target_s: f64,
        cpu_celsius: Option<f64>,
        target_celsius: Option<f64>,
    },
    /// Plain-language notes and problems.
    Note {
        text: String,
    },
    SessionFinished {
        session: Box<Session>,
    },
}

/// Sent to a running session, one JSON object per line on its standard input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    Marker { label: String },
    Abort,
}
