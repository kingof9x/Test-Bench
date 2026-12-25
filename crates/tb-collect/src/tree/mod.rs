//! Launches a program and measures it together with every process it starts.
//!
//! On Linux the tree lives in its own cgroup when systemd lets us make one, and is followed through
//! `/proc` otherwise. On Windows it lives in a Job Object.
//!
//! A program that something else starts, such as a Steam game, is found by name with `attach` and
//! followed from the outside.

mod meter;
mod names;

use std::{
    io,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use tb_core::{Sample, TreeSource};

use self::meter::UseMeter;
use crate::Collector;

/// How often to look for a program that has not started yet.
const ATTACH_POLL: Duration = Duration::from_millis(50);
const STOP_POLL: Duration = Duration::from_millis(10);
/// How long processes may take to disappear once they have been ended by force.
const FORCE_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod imp;
#[cfg(target_os = "windows")]
#[path = "windows/mod.rs"]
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
        self.0
            .launch(command)
            .map(|tree| ProcessTree::new(Tree::Launched(tree)))
    }
}

/// One live process of the tree, for the process table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessUse {
    pub pid: u32,
    pub name: String,
    /// Share of the whole machine since the previous reading, 0-100.
    pub cpu_pct: f64,
    pub resident_bytes: u64,
}

/// A program and all its descendants. Dropping this does not stop them.
///
/// For an attached program, everything counts from the moment the program itself was created, also
/// when it was running long before we attached: `started` is that moment, and CPU time, I/O and
/// page faults include what it did until then. Descendants that had already exited, or whose own
/// parent had, are not known. Neither is a process that starts and exits between two readings, and
/// what it started. Call `collect` often.
pub struct ProcessTree {
    tree: Tree,
    meter: UseMeter,
}

enum Tree {
    Launched(imp::ProcessTree),
    Attached(imp::AttachedTree),
}

/// Runs the same expression on whichever kind of tree this is.
macro_rules! either {
    ($tree:expr, $name:ident => $result:expr) => {
        match $tree {
            Tree::Launched($name) => $result,
            Tree::Attached($name) => $result,
        }
    };
}

/// How a launched program ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    /// On Linux, 128 plus the signal number when a signal ended the program. Always 0 for an
    /// attached program on Linux, which only tells the exit code to the parent.
    pub code: i32,
    /// See `Run::os_peak_bytes`.
    pub os_peak_bytes: Option<u64>,
    /// Processes of the tree that are still running.
    pub left_running: u32,
}

impl ProcessTree {
    fn new(tree: Tree) -> Self {
        Self {
            tree,
            meter: UseMeter::default(),
        }
    }

    pub fn source(&self) -> TreeSource {
        match &self.tree {
            Tree::Launched(tree) => tree.source(),
            Tree::Attached(_) => TreeSource::Attached,
        }
    }

    /// The moment the program was set running.
    pub fn started(&self) -> Instant {
        either!(&self.tree, tree => tree.started())
    }

    /// Waits up to `timeout`. Returns whether the program has exited.
    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        either!(&self.tree, tree => tree.wait(timeout))
    }

    /// Whether every process in the tree has exited.
    pub fn is_empty(&mut self) -> io::Result<bool> {
        either!(&mut self.tree, tree => tree.is_empty())
    }

    /// The live processes in the tree.
    pub fn pids(&mut self) -> io::Result<Vec<u32>> {
        either!(&mut self.tree, tree => tree.pids())
    }

    /// The live processes in the tree, busiest first. CPU shares cover the time since the previous
    /// call, or since a process started if this is the first call that includes it.
    pub fn processes(&mut self, logical_cpus: usize) -> io::Result<Vec<ProcessUse>> {
        let readings = either!(&mut self.tree, tree => tree.readings(&self.meter))?;
        Ok(self.meter.update(Instant::now(), logical_cpus, readings))
    }

    /// Ends every process in the tree. They are first asked to close, which on Windows only
    /// programs with a window can be. Whatever is left after `grace` is ended by force. Fine to
    /// call when everything has already exited.
    pub fn stop(&mut self, grace: Duration) -> io::Result<()> {
        if self.is_empty()? {
            return Ok(());
        }
        let asked = either!(&mut self.tree, tree => tree.ask_to_close()).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not ask the processes to close");
            0
        });
        tracing::info!(asked, ?grace, "stopping the process tree");
        if asked > 0 && self.empties_within(grace)? {
            return Ok(());
        }

        tracing::info!(pids = ?self.pids()?, "ending what is left by force");
        let deadline = Instant::now() + FORCE_TIMEOUT;
        loop {
            // Again each time, because a process may have started another one meanwhile.
            let killed = either!(&mut self.tree, tree => tree.kill());
            if self.empties_within(Duration::from_millis(250))? {
                return Ok(());
            }
            if let Err(error) = &killed {
                tracing::warn!(%error, "could not end a process");
            }
            if Instant::now() >= deadline {
                let left = self.pids()?.len();
                let why = match killed {
                    Err(error) => format!(": {error}"),
                    Ok(()) => String::new(),
                };
                return Err(io::Error::other(format!(
                    "{left} process(es) could not be ended{why}. Close them yourself before the \
                     next run."
                )));
            }
        }
    }

    fn empties_within(&mut self, timeout: Duration) -> io::Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.is_empty()? {
                return Ok(true);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            thread::sleep(STOP_POLL.min(left));
        }
    }

    /// Call this once the program has exited, after the last `collect`.
    pub fn finish(self) -> io::Result<Exit> {
        either!(self.tree, tree => tree.finish())
    }
}

impl Collector for ProcessTree {
    fn collect(&mut self, sample: &mut Sample) -> io::Result<()> {
        either!(&mut self.tree, tree => tree.collect(sample))
    }
}

/// The running processes with this name, not counting ourselves. Upper and lower case, a folder in
/// front and `.exe` at the end make no difference. Empty if the processes cannot be listed.
pub fn find_processes(process_name: &str) -> Vec<u32> {
    match imp::candidates(process_name) {
        Ok(found) => found.iter().map(|c| c.pid).collect(),
        Err(error) => {
            tracing::warn!(%error, "could not list the running processes");
            Vec::new()
        }
    }
}

/// Waits for a program with this name, running already or not, and follows it and its descendants.
/// See `attach_new`.
pub fn attach(
    process_name: &str,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> io::Result<ProcessTree> {
    attach_new(process_name, &[], timeout, cancelled)
}

/// Like `attach`, but passes over the processes in `ignore`: pass what `find_processes` returned
/// before starting the program to be sure of getting the new one. If several match, the one that
/// started last is taken.
///
/// The error kind is `TimedOut` if it did not appear in time, `Interrupted` if `cancelled` was set
/// and `PermissionDenied` if the OS does not let us look at it.
pub fn attach_new(
    process_name: &str,
    ignore: &[u32],
    timeout: Duration,
    cancelled: &AtomicBool,
) -> io::Result<ProcessTree> {
    if process_name.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no process name was given to attach to",
        ));
    }
    tracing::info!(process_name, ?ignore, ?timeout, "waiting for a process");
    let begin = Instant::now();
    let mut ignore = ignore.to_vec();
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                format!("stopped waiting for {process_name}"),
            ));
        }
        let mut found = imp::candidates(process_name)?;
        // Once an ignored process is gone, a new one may get its PID.
        ignore.retain(|pid| found.iter().any(|c| c.pid == *pid));
        found.retain(|c| !ignore.contains(&c.pid));
        if let Some(chosen) = names::newest(&found) {
            // `None` means it exited just now.
            if let Some(tree) = imp::AttachedTree::open(chosen.pid, chosen.start)? {
                let pid = chosen.pid;
                let age = tree.started().elapsed();
                tracing::info!(process_name, pid, ?age, matches = found.len(), "attached");
                return Ok(ProcessTree::new(Tree::Attached(tree)));
            }
        }
        let left = timeout.saturating_sub(begin.elapsed());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "no program called {process_name} started within {} s. Check the name in \
                     Task Manager or a system monitor.",
                    timeout.as_secs()
                ),
            ));
        }
        thread::sleep(ATTACH_POLL.min(left));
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
