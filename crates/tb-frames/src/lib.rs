//! Frame-timing capture. PresentMon on Windows, MangoHud on Linux.

use std::{path::PathBuf, time::Instant};

use anyhow::Result;
use tb_core::{Frame, FrameLog};

/// A capture in progress. Order of calls: `launched`, then `poll` repeatedly, then `finish`.
pub trait FrameCapture: Send {
    /// Call the moment the program has been started; frame times count from here.
    fn launched(&mut self);
    /// The same, when the program was started a little while ago.
    fn launched_at(&mut self, _started: Instant) {
        self.launched();
    }
    /// Newly arrived frames of the measured program, for the live graph. `pids` is the current
    /// process tree. Must return quickly and never fail; `finish` reports problems.
    fn poll(&mut self, pids: &[u32]) -> Vec<Frame>;
    /// Stops capturing. Returns the frames of the process in the tree that presented the most.
    fn finish(self: Box<Self>) -> Result<FrameLog>;
}

#[derive(Debug, Clone)]
pub struct CaptureRequest {
    /// Existing, writable folder for this run's raw capture files.
    pub work_dir: PathBuf,
}

/// A started capture and the environment variables the measured program must be launched with.
pub struct Started {
    pub capture: Box<dyn FrameCapture>,
    pub env: Vec<(String, String)>,
    /// For example "PresentMon 2.6.1".
    pub source: String,
}

/// Call before launching the program. The error says in plain language what is missing.
pub fn start(_request: &CaptureRequest) -> Result<Started> {
    anyhow::bail!("frame capture is not built in yet")
}

pub fn find_presentmon() -> Option<PathBuf> {
    None
}

/// Combines the MANGOHUD_CONFIG a program should have with the one from [`start`]. The last
/// setting wins in MangoHud.
pub fn merge_mangohud_config(theirs: &str, ours: &str) -> String {
    format!("{theirs},{ours}")
}
