//! Frame-timing capture. PresentMon on Windows, MangoHud on Linux.
//!
//! In both tools a frame time is the time between two presents, as in most benchmarking tools.
//! Frames that were presented but never reached the screen count too: they cost the same work.

use std::{path::PathBuf, time::Instant};

use anyhow::Result;
use tb_core::{Frame, FrameLog};

mod mangohud;
mod presentmon;
#[cfg(windows)]
mod windows;

pub use mangohud::{merge_mangohud_config, steam_launch_options};
pub use presentmon::find_presentmon;

/// A capture in progress. Order of calls: `launched`, then `poll` repeatedly, then `finish`.
/// Dropping it without `finish` stops capturing and throws the frames away.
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
///
/// When the program gets a `MANGOHUD_CONFIG` of its own, combine it with the one in `env` using
/// [`merge_mangohud_config`] instead of replacing either.
pub fn start(request: &CaptureRequest) -> Result<Started> {
    #[cfg(windows)]
    return windows::start(request);
    #[cfg(target_os = "linux")]
    return mangohud::start(request);
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = request;
        anyhow::bail!("Frame times can only be captured on Windows and Linux.")
    }
}

/// Whether the capture tool is installed, for example "PresentMon 2.6.1 (C:\...)". Whether it is
/// allowed to capture only shows when it is started.
pub fn check() -> Result<String> {
    #[cfg(windows)]
    return windows::check();
    #[cfg(target_os = "linux")]
    return mangohud::check();
    #[cfg(not(any(windows, target_os = "linux")))]
    anyhow::bail!("Frame times can only be captured on Windows and Linux.")
}
