//! A cgroup of our own for each run.
//!
//! systemd owns the cgroup tree, so we ask it for a scope the way `systemd-run --user --scope`
//! does, but for this process instead of a new one. Within that scope:
//!
//! ```text
//! testing-bench-1234.scope
//! ├── tool     TestIng-bench itself
//! ├── run-1    the first program and all its descendants
//! └── run-2    ...
//! ```
//!
//! The run's group outlives its processes, so the totals can be read after the last one exits.

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    process::{self, Command},
    thread,
    time::{Duration, Instant},
};

use libc::pid_t;

const ROOT: &str = "/sys/fs/cgroup";
const SCOPE_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Scope {
    path: PathBuf,
    runs: u32,
}

impl Scope {
    pub fn enter() -> io::Result<Self> {
        if !Path::new(ROOT).join("cgroup.controllers").exists() {
            return Err(io::Error::other("this system does not use cgroup v2"));
        }
        let unit = format!("testing-bench-{}.scope", process::id());
        start_scope(&unit)?;

        // systemd moves us in the background.
        let deadline = Instant::now() + SCOPE_TIMEOUT;
        let path = loop {
            let path = own_cgroup()?;
            if path.ends_with(&unit) {
                break path;
            }
            if Instant::now() > deadline {
                return Err(io::Error::other(
                    "systemd did not move TestIng-bench into its scope",
                ));
            }
            thread::sleep(Duration::from_millis(5));
        };

        let tool = path.join("tool");
        fs::create_dir(&tool)?;
        fs::write(tool.join("cgroup.procs"), "0")?;
        // For the peak memory reading, which is optional. CPU time needs no controller, and the
        // cpu controller stays off because it changes how the program is scheduled.
        let _ = fs::write(path.join("cgroup.subtree_control"), "+memory");
        Ok(Self { path, runs: 0 })
    }

    pub fn new_run(&mut self) -> io::Result<RunGroup> {
        self.runs += 1;
        let path = self.path.join(format!("run-{}", self.runs));
        fs::create_dir(&path)?;
        Ok(RunGroup { path })
    }
}

fn start_scope(unit: &str) -> io::Result<()> {
    let output = Command::new("busctl")
        .args(["--user", "--quiet", "call"])
        .args(["org.freedesktop.systemd1", "/org/freedesktop/systemd1"])
        .args(["org.freedesktop.systemd1.Manager", "StartTransientUnit"])
        .args(["ssa(sv)a(sa(sv))", unit, "fail"])
        .arg("3")
        .args(["PIDs", "au", "1", &process::id().to_string()])
        .args(["Delegate", "b", "true"])
        .args(["CollectMode", "s", "inactive-or-failed"])
        .arg("0")
        .output()
        .map_err(|error| io::Error::other(format!("could not run busctl: {error}")))?;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!(
        "systemd did not create a scope: {}",
        message.trim()
    )))
}

fn own_cgroup() -> io::Result<PathBuf> {
    let text = fs::read_to_string("/proc/self/cgroup")?;
    let path = text
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .ok_or_else(|| io::Error::other("this process is not in a cgroup v2 group"))?;
    Ok(Path::new(ROOT).join(path))
}

pub struct RunGroup {
    path: PathBuf,
}

impl RunGroup {
    pub fn open_procs(&self) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .open(self.path.join("cgroup.procs"))
    }

    pub fn pids(&self) -> io::Result<Vec<pid_t>> {
        let text = fs::read_to_string(self.path.join("cgroup.procs"))?;
        Ok(text.lines().filter_map(|line| line.parse().ok()).collect())
    }

    /// Ends every process in the group at once. Needs Linux 5.14.
    pub fn kill(&self) -> io::Result<()> {
        fs::write(self.path.join("cgroup.kill"), "1")
    }

    /// User and system time.
    pub fn cpu_us(&self) -> io::Result<(u64, u64)> {
        parse_cpu_stat(&fs::read_to_string(self.path.join("cpu.stat"))?)
            .ok_or_else(|| io::Error::other("cpu.stat has no CPU times"))
    }

    pub fn memory_peak(&self) -> Option<u64> {
        let text = fs::read_to_string(self.path.join("memory.peak")).ok()?;
        text.trim().parse().ok()
    }
}

impl Drop for RunGroup {
    fn drop(&mut self) {
        // Fails while processes are left in it. systemd cleans up once the last one exits.
        let _ = fs::remove_dir(&self.path);
    }
}

fn parse_cpu_stat(text: &str) -> Option<(u64, u64)> {
    let field = |name| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
    };
    Some((field("user_usec ")?, field("system_usec ")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cpu_stat() {
        let text = "usage_usec 30\nuser_usec 20\nsystem_usec 10\nnr_periods 0\n";
        assert_eq!(parse_cpu_stat(text), Some((20, 10)));
        assert_eq!(parse_cpu_stat("usage_usec 30\n"), None);
    }
}
