//! What is being tested, how it is run, and what was recorded.
//!
//! Times called `t` are seconds since the run's program was launched.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub type Id = String;

pub fn new_id() -> Id {
    uuid::Uuid::new_v4().simple().to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadKind {
    Game,
    #[default]
    App,
}

/// The thing being tested. Its variants are the different ways to run it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workload {
    pub id: Id,
    pub name: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub kind: WorkloadKind,
    #[serde(default)]
    pub stop: StopCondition,
    /// Ignore this many seconds at the start of every run when computing results.
    #[serde(default)]
    pub discard_first_s: f64,
    /// Only use the part of each run between these two markers (1-based).
    #[serde(default)]
    pub trim: Option<MarkerTrim>,
    #[serde(default)]
    pub capture_frames: bool,
    /// Read a throughput number out of the program's own output.
    #[serde(default)]
    pub throughput: Option<ThroughputRule>,
    /// Key presses / clicks to replay, for reaching a benchmark scene.
    #[serde(default)]
    pub input_script: Vec<InputStep>,
    #[serde(default)]
    pub variants: Vec<Variant>,
    pub created_at: DateTime<Utc>,
}

impl Workload {
    pub fn new(name: impl Into<String>, kind: WorkloadKind) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            note: String::new(),
            kind,
            stop: StopCondition::default(),
            discard_first_s: 0.0,
            trim: None,
            capture_frames: kind == WorkloadKind::Game,
            throughput: None,
            input_script: Vec::new(),
            variants: Vec::new(),
            created_at: Utc::now(),
        }
    }

    /// Find a variant by id or (case-insensitive) name.
    pub fn variant(&self, key: &str) -> Option<&Variant> {
        self.variants.iter().find(|v| v.id == key).or_else(|| self.variants.iter().find(|v| v.name.eq_ignore_ascii_case(key)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum StopCondition {
    /// Until the whole process tree has exited, or `max_s` passes.
    ProcessExit { max_s: Option<f64> },
    /// Stop (and close the program) after this many seconds.
    Duration { seconds: f64 },
}

impl Default for StopCondition {
    fn default() -> Self {
        Self::ProcessExit { max_s: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkerTrim {
    pub from: usize,
    pub to: usize,
}

/// `pattern` is a regular expression whose first capture group is a number.
/// The last match in the program's output is used.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThroughputRule {
    pub pattern: String,
    pub unit: String,
    #[serde(default = "yes")]
    pub higher_is_better: bool,
}

fn yes() -> bool {
    true
}

/// One scripted input action, `at_s` seconds after launch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputStep {
    pub at_s: f64,
    pub action: InputAction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputAction {
    /// Key names: "enter", "esc", "space", "up", "f5", "a", "ctrl+shift+p" ...
    Key {
        key: String,
        #[serde(default)]
        hold_ms: u32,
    },
    Text {
        text: String,
    },
    /// Screen position in pixels.
    Click {
        x: i32,
        y: i32,
    },
    /// Drop a marker, so a scripted scene can also be trimmed automatically.
    Marker {
        label: String,
    },
}

/// One way of running a workload. Holds everything needed to repeat it exactly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Variant {
    pub id: Id,
    pub name: String,
    pub launch: LaunchSpec,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// CPU affinity bit mask; None = all cores.
    #[serde(default)]
    pub affinity: Option<u64>,
    #[serde(default)]
    pub priority: Priority,
    /// Version of the tested software. Used to order the progress-over-time view.
    #[serde(default)]
    pub software_version: Option<String>,
}

impl Variant {
    pub fn new(name: impl Into<String>, launch: LaunchSpec) -> Self {
        Self { id: new_id(), name: name.into(), launch, env: BTreeMap::new(), affinity: None, priority: Priority::Normal, software_version: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LaunchSpec {
    Exe {
        path: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
    },
    /// Launch through the Steam client. On Linux Steam picks the Proton version.
    Steam {
        app_id: u32,
        /// The game's process name. Steam starts the game itself, so this is how it is found.
        process_name: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// Proton outside Steam, through umu-run.
    Umu {
        exe: String,
        #[serde(default)]
        args: Vec<String>,
        /// PROTONPATH: a folder, or a name such as "GE-Proton".
        #[serde(default)]
        proton_path: Option<String>,
        #[serde(default)]
        prefix: Option<String>,
        /// umu GAMEID, for example "umu-1091370".
        #[serde(default)]
        game_id: Option<String>,
    },
    Wine {
        exe: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        prefix: Option<String>,
        /// Path to the wine binary; None = `wine` from PATH.
        #[serde(default)]
        wine_bin: Option<String>,
    },
    /// Measure a program that is already running (or is about to be started by hand).
    Attach { process_name: String },
    /// Any shell command line.
    Command {
        line: String,
        #[serde(default)]
        cwd: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Windows,
    Linux,
}

impl Os {
    pub const fn current() -> Self {
        if cfg!(windows) { Self::Windows } else { Self::Linux }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::Linux => "Linux",
        }
    }
}

impl LaunchSpec {
    pub fn runs_on(&self, os: Os) -> bool {
        match self {
            Self::Umu { .. } | Self::Wine { .. } => os == Os::Linux,
            _ => true,
        }
    }

    /// Short text for tables, for example "Steam app 1091370".
    pub fn describe(&self) -> String {
        fn join(first: &str, args: &[String]) -> String {
            let mut s = first.to_string();
            for a in args {
                s.push(' ');
                s.push_str(a);
            }
            s
        }
        match self {
            Self::Exe { path, args, .. } => join(path, args),
            Self::Steam { app_id, .. } => format!("Steam app {app_id}"),
            Self::Umu { exe, proton_path, .. } => {
                format!("umu-run · {} · {exe}", proton_path.as_deref().unwrap_or("default Proton"))
            }
            Self::Wine { exe, args, .. } => format!("wine · {}", join(exe, args)),
            Self::Attach { process_name } => format!("attach to {process_name}"),
            Self::Command { line, .. } => line.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Protocol {
    pub measured_runs: u32,
    pub warmup_runs: u32,
    pub cooldown: Cooldown,
    pub sample_hz: f64,
}

impl Default for Protocol {
    fn default() -> Self {
        Self { measured_runs: 5, warmup_runs: 1, cooldown: Cooldown::default(), sample_hz: 10.0 }
    }
}

/// Wait between runs: until `seconds` pass, or earlier once the CPU is back
/// within `temp_margin_c` of its idle start.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Cooldown {
    pub seconds: f64,
    pub temp_margin_c: Option<f64>,
    /// With a temperature target: keep waiting past `seconds`, up to this long.
    #[serde(default)]
    pub max_seconds: Option<f64>,
}

impl Default for Cooldown {
    fn default() -> Self {
        Self { seconds: 60.0, temp_margin_c: Some(3.0), max_seconds: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Slot {
    A,
    B,
}

/// One sitting: a comparison of two variants, or repeated runs of one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: Id,
    pub workload_id: Id,
    pub workload_name: String,
    /// The workload as it was when the session ran.
    pub workload: Workload,
    pub variant_a: Id,
    pub variant_b: Option<Id>,
    pub protocol: Protocol,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub status: SessionStatus,
    pub machine: String,
    pub os: Os,
    pub fingerprint: HwFingerprint,
    #[serde(default)]
    pub source: SessionSource,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionSource {
    #[default]
    Local,
    Imported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Running,
    Complete,
    Aborted,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Ok,
    Aborted,
    Failed(String),
}

/// One launch of one variant. The bulky streams are kept separately in [`RunData`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: Id,
    pub session_id: Id,
    pub variant_id: Id,
    pub variant_name: String,
    pub slot: Slot,
    /// Position in the session, counting warmups, from 0.
    pub order: u32,
    pub warmup: bool,
    pub started_at: DateTime<Utc>,
    pub duration_s: f64,
    pub exit_code: Option<i32>,
    pub status: RunStatus,
    pub markers: Vec<Marker>,
    pub env: EnvSnapshot,
    pub summary: Summary,
    /// Things that went wrong or were unavailable, in plain language.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Last part of the program's own output.
    #[serde(default)]
    pub output_tail: String,
}

impl Run {
    /// Counts towards results: measured, and finished properly.
    pub fn usable(&self) -> bool {
        !self.warmup && self.status == RunStatus::Ok
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunData {
    pub run: Run,
    pub samples: Vec<Sample>,
    pub frames: Option<FrameLog>,
}

/// Metric values for one run. A missing metric was not measured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Summary(pub BTreeMap<crate::Metric, f64>);

impl Summary {
    pub fn get(&self, m: crate::Metric) -> Option<f64> {
        self.0.get(&m).copied()
    }
    pub fn set(&mut self, m: crate::Metric, v: f64) {
        if v.is_finite() {
            self.0.insert(m, v);
        }
    }
    pub fn set_opt(&mut self, m: crate::Metric, v: Option<f64>) {
        if let Some(v) = v {
            self.set(m, v);
        }
    }
}

/// One reading of the whole process tree. `*_s` and byte counters are running totals.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Sample {
    pub t: f64,
    /// Share of the whole machine, 0-100.
    pub cpu_pct: f64,
    pub cpu_user_s: f64,
    pub cpu_sys_s: f64,
    /// Working set (Windows) / RSS (Linux).
    pub mem_bytes: u64,
    /// Private bytes (Windows) / PSS (Linux).
    pub mem_private_bytes: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub processes: u32,
    pub ctx_switches: Option<u64>,
    pub page_faults: Option<u64>,
    pub gpu_pct: Option<f64>,
    pub gpu_mem_bytes: Option<u64>,
    pub gpu_power_w: Option<f64>,
    pub gpu_temp_c: Option<f64>,
    pub cpu_power_w: Option<f64>,
    pub cpu_temp_c: Option<f64>,
    /// TestIng-bench's own CPU use, share of the whole machine.
    pub self_cpu_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub t: f64,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameSource {
    PresentMon,
    MangoHud,
}

impl FrameSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::PresentMon => "PresentMon",
            Self::MangoHud => "MangoHud",
        }
    }
}

/// Frame times from any capture tool, in one shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameLog {
    pub source: FrameSource,
    pub source_version: Option<String>,
    /// Program whose frames these are.
    pub app: String,
    pub present_mode: Option<String>,
    pub frames: Vec<Frame>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    /// When the frame was presented, seconds since launch.
    pub t: f64,
    /// Time since the previous frame.
    pub ms: f64,
}

/// Everything about the machine that could explain a difference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EnvSnapshot {
    pub os: String,
    pub kernel: String,
    pub cpu: String,
    pub gpu: String,
    pub gpu_driver: String,
    pub ram_bytes: u64,
    /// Proton / Wine / native API description.
    pub runtime: String,
    pub dxvk: Option<String>,
    pub vkd3d: Option<String>,
    pub frame_source: Option<String>,
    /// Windows power plan or Linux governor.
    pub power_profile: String,
    pub on_battery: Option<bool>,
    pub resolution: String,
    pub refresh_hz: Option<f64>,
    pub vrr: Option<bool>,
    pub compositor: String,
    /// Busiest other programs just before the run, for example "chrome 12%".
    pub background: Vec<String>,
    /// The variant's launch recipe and environment variables.
    pub launch: String,
    pub launch_env: BTreeMap<String, String>,
    pub tool_version: String,
}

/// Identifies the physical machine. Equal on both sides of a dual-boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HwFingerprint {
    pub cpu: String,
    pub gpu: String,
    pub ram_gb: u32,
    pub board: String,
    pub hash: String,
}

impl HwFingerprint {
    /// Names are normalised, because Windows and Linux spell the same part differently.
    /// The GPU should be a PCI id such as "1002:15bf", which both systems agree on.
    pub fn new(cpu: &str, gpu: &str, ram_bytes: u64, board: &str) -> Self {
        let norm =
            |s: &str| s.to_lowercase().replace("(r)", "").replace("(tm)", "").split(|c: char| !c.is_ascii_alphanumeric()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        // Each OS (and an integrated GPU) reserves a different slice of RAM,
        // so round up to the next size memory is actually sold in.
        const SIZES: [u32; 18] = [2, 4, 8, 12, 16, 24, 32, 40, 48, 64, 80, 96, 128, 192, 256, 384, 512, 1024];
        let gib = ram_bytes as f64 / (1u64 << 30) as f64;
        let ram_gb = SIZES.into_iter().find(|s| gib <= f64::from(*s)).unwrap_or(gib.ceil() as u32);
        let text = format!("{}|{}|{}|{}", norm(cpu), norm(gpu), ram_gb, norm(board));
        let hash = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        Self { cpu: cpu.trim().into(), gpu: gpu.trim().into(), ram_gb, board: board.trim().into(), hash }
    }

    /// "7a3c…e1"
    pub fn short(&self) -> String {
        if self.hash.len() < 8 {
            return "unknown".into();
        }
        format!("{}…{}", &self.hash[..4], &self.hash[self.hash.len() - 2..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_across_operating_systems() {
        let gb = 1u64 << 30;
        let win = HwFingerprint::new("AMD Ryzen 9 7940HS w/ Radeon 780M Graphics     ", "1002:15BF", 60 * gb - 5, "Example BOARD01");
        let lin = HwFingerprint::new("AMD Ryzen(TM) 9 7940HS w/ Radeon 780M Graphics", "1002:15bf", 59 * gb, "Example  BOARD01");
        assert_eq!(win.hash, lin.hash);
        assert_ne!(win.hash, HwFingerprint::new("AMD Ryzen 7", "1002:15bf", 59 * gb, "Example BOARD01").hash);
        assert_eq!(win.short().chars().count(), 7);
    }

    #[test]
    fn wine_variants_only_run_on_linux() {
        let w = LaunchSpec::Wine { exe: "a.exe".into(), args: vec![], prefix: None, wine_bin: None };
        assert!(!w.runs_on(Os::Windows) && w.runs_on(Os::Linux));
    }

    #[test]
    fn workload_json_round_trips() {
        let mut w = Workload::new("Demo", WorkloadKind::App);
        w.variants.push(Variant::new("v1", LaunchSpec::Command { line: "echo hi".into(), cwd: None }));
        let back: Workload = serde_json::from_str(&serde_json::to_string(&w).unwrap()).unwrap();
        assert_eq!(w, back);
        assert!(back.variant("V1").is_some());
    }
}
