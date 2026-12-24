//! Launches a program and measures it together with every process it starts.
//!
//! On Linux the tree lives in its own cgroup when systemd lets us make one, and is followed through
//! `/proc` otherwise. On Windows it lives in a Job Object.

use std::{
    io,
    process::Command,
    time::{Duration, Instant},
};

use tb_core::{Sample, TreeSource};

use crate::Collector;

#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod imp;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod imp;

/// Prepares process-tree tracking. On Linux this moves the current process into a systemd scope of
/// its own and makes it the parent of orphaned descendants, so a process that uses this must not
/// have other child processes.
pub struct Launcher(imp::Launcher);

impl Launcher {
    pub fn new() -> io::Result<Self> {
        imp::Launcher::new().map(Self)
    }

    /// Why the less exact method is in use, if it is.
    pub fn limitation(&self) -> Option<&str> {
        self.0.limitation()
    }

    pub fn launch(&mut self, command: &mut Command) -> io::Result<ProcessTree> {
        self.0.launch(command).map(ProcessTree)
    }
}

/// A launched program and all its descendants. Dropping this does not stop them.
pub struct ProcessTree(imp::ProcessTree);

/// How a launched program ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    /// On Linux, 128 plus the signal number when a signal ended the program.
    pub code: i32,
    /// See `Run::os_peak_bytes`.
    pub os_peak_bytes: Option<u64>,
    /// Processes of the tree that are still running.
    pub left_running: u32,
}

impl ProcessTree {
    pub fn source(&self) -> TreeSource {
        self.0.source()
    }

    /// The moment the program was set running.
    pub fn started(&self) -> Instant {
        self.0.started()
    }

    /// Waits up to `timeout`. Returns whether the launched program has exited.
    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        self.0.wait(timeout)
    }

    /// Whether every process in the tree has exited.
    pub fn is_empty(&mut self) -> io::Result<bool> {
        self.0.is_empty()
    }

    /// Call this once the launched program has exited, after the last `collect`.
    pub fn finish(self) -> io::Result<Exit> {
        self.0.finish()
    }
}

impl Collector for ProcessTree {
    fn collect(&mut self, sample: &mut Sample) -> io::Result<()> {
        self.0.collect(sample)
    }
}

/// Measures the CPU time this process uses from now on, not counting its children.
pub struct OwnCpuMeter(imp::OwnCpuMeter);

impl OwnCpuMeter {
    pub fn start() -> io::Result<Self> {
        imp::OwnCpuMeter::start().map(Self)
    }

    pub fn elapsed(&self) -> io::Result<Duration> {
        self.0.elapsed()
    }
}

/// CPU time this process has used so far, not counting its children. On Windows this moves in
/// steps of 15.6 ms; `OwnCpuMeter` is finer.
pub fn own_cpu_time() -> io::Result<Duration> {
    imp::own_cpu_time()
}
