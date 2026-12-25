mod attached;
mod cgroup;
mod proc;

use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    mem,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::{CommandExt, ExitStatusExt},
    },
    process::{Command, ExitStatus},
    time::{Duration, Instant},
};

use libc::pid_t;
use tb_core::{Sample, TreeSource};

use self::{
    cgroup::{RunGroup, Scope},
    proc::{Counters, Stat},
};
use super::meter::{Reading, UseMeter};
pub(super) use attached::{AttachedTree, candidates};

/// Reading PSS makes the kernel walk the memory map of every process, so it is done once a second,
/// plus whenever RSS has grown by a tenth so that a peak is not missed.
const PSS_INTERVAL_US: u64 = 1_000_000;
/// Context switches take one file per thread, and games have a hundred or more.
const SWITCHES_INTERVAL_US: u64 = 500_000;

pub(super) struct Launcher {
    scope: Result<Scope, String>,
}

impl Launcher {
    pub fn new() -> io::Result<Self> {
        let scope = Scope::enter().map_err(|error| error.to_string());
        // Orphans become our children instead of init's, so they stay in the tree and their I/O
        // can still be read when they exit.
        // SAFETY: this option takes one integer argument and touches no memory.
        check(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) })?;
        Ok(Self { scope })
    }

    pub fn limitation(&self) -> Option<&str> {
        self.scope.as_ref().err().map(String::as_str)
    }

    pub fn launch(&mut self, command: &mut Command) -> io::Result<ProcessTree> {
        let group = match &mut self.scope {
            Ok(scope) => Some(scope.new_run()?),
            Err(_) => None,
        };
        if let Some(group) = &group {
            let mut procs = group.open_procs()?;
            // SAFETY: runs between fork and exec, and makes one `write` call on an open file.
            // "0" means the calling process.
            unsafe { command.pre_exec(move || procs.write_all(b"0")) };
        }
        let earlier = proc::all()?
            .into_iter()
            .filter(|(_, stat)| stat.parent == own_pid())
            .map(|(pid, _)| pid)
            .collect();
        let started = Instant::now();
        let pid = command.spawn()?.id() as pid_t;
        // The child has not been waited for, so its PID cannot have been reused.
        let exited = pidfd_open(pid)?;
        Ok(ProcessTree {
            started,
            pid,
            exited,
            group,
            earlier,
            status: None,
            retired: Counters::default(),
            highest: Counters::default(),
            pss: PssTimer::default(),
            switches: SwitchTimer::default(),
        })
    }
}

pub(super) struct ProcessTree {
    started: Instant,
    pid: pid_t,
    /// A pidfd: readable once the launched program has exited.
    exited: OwnedFd,
    group: Option<RunGroup>,
    /// Children we already had, left running by an earlier run. They are not part of this one.
    earlier: HashSet<pid_t>,
    /// Set once the launched program has been waited for.
    status: Option<ExitStatus>,
    /// Totals of our own children that have exited, each with the descendants it waited for.
    retired: Counters,
    /// A process that vanishes while it is being read is missing from that reading, until its
    /// parent's totals include it. Keeping the highest value stops the totals from dipping.
    highest: Counters,
    pss: PssTimer,
    switches: SwitchTimer,
}

impl ProcessTree {
    pub fn source(&self) -> TreeSource {
        match self.group {
            Some(_) => TreeSource::Cgroup,
            None => TreeSource::Proc,
        }
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        poll_exit(&self.exited, timeout)
    }

    /// An orphan becomes our child, so the tree is empty once we have no children left.
    pub fn is_empty(&mut self) -> io::Result<bool> {
        let any_left = self.reap()?;
        Ok(!any_left || (!self.earlier.is_empty() && self.members()?.is_empty()))
    }

    pub fn collect(&mut self, sample: &mut Sample) -> io::Result<()> {
        self.reap()?;
        let members = self.members()?;

        let mut total = self.retired;
        for (pid, stat) in &members {
            if let Some((counters, io_denied)) = proc::counters(*pid) {
                total += counters;
                sample.unreadable += u32::from(io_denied);
            }
            if !stat.is_dead() {
                sample.processes += 1;
                sample.resident_bytes += stat.resident_bytes;
            }
        }
        if let Some(group) = &self.group {
            (total.user_us, total.system_us) = group.cpu_us()?;
        }
        self.highest = self.highest.max(total);

        self.highest.fill(sample);
        let alive = members.iter().filter(|(_, stat)| !stat.is_dead());
        let pids: Vec<pid_t> = alive.map(|(pid, _)| *pid).collect();
        self.pss.fill(sample, &pids);
        self.switches.fill(sample, &pids);
        Ok(())
    }

    /// The live processes.
    fn running(&mut self) -> io::Result<Vec<(pid_t, Stat)>> {
        self.reap()?;
        let mut members = self.members()?;
        members.retain(|(_, stat)| !stat.is_dead());
        Ok(members)
    }

    pub fn pids(&mut self) -> io::Result<Vec<u32>> {
        let running = self.running()?.into_iter();
        Ok(running.map(|(pid, _)| pid as u32).collect())
    }

    pub fn readings(&mut self, _: &UseMeter) -> io::Result<Vec<Reading>> {
        let running = self.running()?.into_iter();
        Ok(running.filter_map(|(pid, _)| proc::reading(pid)).collect())
    }

    pub fn ask_to_close(&mut self) -> io::Result<usize> {
        self.signal(libc::SIGTERM)
    }

    pub fn kill(&mut self) -> io::Result<()> {
        if let Some(group) = &self.group {
            match group.kill() {
                Ok(()) => return Ok(()),
                Err(error) => tracing::debug!(%error, "cgroup.kill failed, using signals"),
            }
        }
        self.signal(libc::SIGKILL).map(drop)
    }

    fn signal(&mut self, number: i32) -> io::Result<usize> {
        let running = self.running()?.into_iter();
        signal(running.map(|(pid, stat)| (pid, stat.start_ticks)), number)
    }

    pub fn finish(mut self) -> io::Result<super::Exit> {
        while self.status.is_none() {
            self.wait(Duration::from_secs(1))?;
            self.reap()?;
        }
        let status = self.status.expect("the loop above ends once it is set");
        let left = self.members()?;
        Ok(super::Exit {
            code: status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
            os_peak_bytes: self.group.as_ref().and_then(RunGroup::memory_peak),
            left_running: left.iter().filter(|(_, stat)| !stat.is_dead()).count() as u32,
        })
    }

    /// Takes the final totals of every child of ours that has exited, then lets it go.
    /// Returns whether any children are left.
    fn reap(&mut self) -> io::Result<bool> {
        loop {
            // SAFETY: all zeroes is a valid `siginfo_t`.
            let mut info: libc::siginfo_t = unsafe { mem::zeroed() };
            let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            // SAFETY: `info` is writable. WNOWAIT leaves the child readable in /proc.
            match check(unsafe { libc::waitid(libc::P_ALL, 0, &mut info, flags) }) {
                Ok(_) => {}
                Err(error) if error.raw_os_error() == Some(libc::ECHILD) => return Ok(false),
                Err(error) => return Err(error),
            }
            // SAFETY: `waitid` filled `info` in, or left the PID zero when no child has exited.
            let pid = unsafe { info.si_pid() };
            if pid == 0 {
                return Ok(true);
            }
            if !self.earlier.remove(&pid)
                && let Some((counters, _)) = proc::counters(pid)
            {
                self.retired += counters;
            }
            let mut status = 0;
            // SAFETY: `status` is writable, and `pid` is an exited child of ours.
            check(unsafe { libc::waitpid(pid, &mut status, 0) })?;
            if pid == self.pid {
                self.status = Some(ExitStatus::from_raw(status));
            }
        }
    }

    /// Every process in the tree, parents before children. When a process exits, its totals move
    /// to its parent, so reading in the other order could count them twice.
    fn members(&self) -> io::Result<Vec<(pid_t, Stat)>> {
        Ok(match &self.group {
            Some(group) => {
                let pids = group.pids()?.into_iter();
                proc::parents_first(
                    pids.filter_map(|pid| Some((pid, proc::stat(pid)?)))
                        .collect(),
                )
            }
            None => {
                let mut all = proc::all()?;
                all.retain(|pid, _| !self.earlier.contains(pid));
                proc::descendants(all, own_pid())
            }
        })
    }
}

/// Decides when to read PSS.
#[derive(Default)]
struct PssTimer {
    /// When it was last read, and RSS at that time.
    last: Option<(u64, u64)>,
}

impl PssTimer {
    fn fill(&mut self, sample: &mut Sample, pids: &[pid_t]) {
        // The program is still being loaded at time zero, so nothing is read then.
        let due = sample.at_us > 0
            && self.last.is_none_or(|(at_us, resident)| {
                sample.at_us >= at_us + PSS_INTERVAL_US
                    || sample.resident_bytes > resident + resident / 10
            });
        if due {
            let each = pids.iter().filter_map(|pid| proc::pss_bytes(*pid));
            sample.pss_bytes = each.reduce(|a, b| a + b);
            self.last = Some((sample.at_us, sample.resident_bytes));
        }
    }
}

/// Reads context switches now and then. What a thread does after the last reading before it exits
/// is missing.
#[derive(Default)]
struct SwitchTimer {
    last_at: Option<u64>,
    total: LastSeen,
}

impl SwitchTimer {
    fn fill(&mut self, sample: &mut Sample, pids: &[pid_t]) {
        // Without any process left this is the last reading.
        let due = pids.is_empty()
            || self
                .last_at
                .is_none_or(|at| sample.at_us >= at + SWITCHES_INTERVAL_US);
        if due {
            let threads = pids.iter().flat_map(|pid| proc::context_switches(*pid));
            sample.context_switches = Some(self.total.update(threads.collect()));
            self.last_at = Some(sample.at_us);
        }
    }
}

/// Adds up counters of threads that come and go, keeping the last value of those that are gone.
#[derive(Default)]
struct LastSeen {
    alive: HashMap<pid_t, u64>,
    gone: u64,
}

impl LastSeen {
    fn update(&mut self, now: HashMap<pid_t, u64>) -> u64 {
        for (id, count) in &self.alive {
            // A lower count means that a new thread got the ID of an old one.
            if now.get(id).is_none_or(|new| new < count) {
                self.gone += count;
            }
        }
        self.alive = now;
        self.gone + self.alive.values().sum::<u64>()
    }
}

/// A descriptor that becomes readable once the process has exited.
fn pidfd_open(pid: pid_t) -> io::Result<OwnedFd> {
    // SAFETY: takes two integers and returns a new descriptor or -1.
    let fd = check(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32)?;
    // SAFETY: a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Waits up to `timeout` for the process behind a pidfd to exit.
fn poll_exit(process: &OwnedFd, timeout: Duration) -> io::Result<bool> {
    let mut poll = libc::pollfd {
        fd: process.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let timeout = libc::timespec {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_nsec: timeout.subsec_nanos().into(),
    };
    // SAFETY: one valid `pollfd`, a valid timeout, and no signal mask.
    match check(unsafe { libc::ppoll(&mut poll, 1, &timeout, std::ptr::null()) }) {
        Ok(ready) => Ok(ready > 0),
        // Ctrl+C reaches us too. The caller will wait again.
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(false),
        Err(error) => Err(error),
    }
}

/// Sends a signal to processes given by PID and start time. Returns how many got it. One that has
/// exited is no error.
fn signal(processes: impl Iterator<Item = (pid_t, u64)>, number: i32) -> io::Result<usize> {
    let send = |pid, start_ticks| {
        let process = pidfd_open(pid)?;
        // Checked after opening, so the signal cannot reach another process that got the PID.
        if proc::stat(pid).is_none_or(|stat| stat.start_ticks != start_ticks) {
            return Err(io::Error::from_raw_os_error(libc::ESRCH));
        }
        let info = std::ptr::null::<libc::siginfo_t>();
        // SAFETY: an open pidfd, a signal number, and no extra information.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                process.as_raw_fd(),
                number,
                info,
                0,
            )
        };
        check(result as i32)
    };
    let (mut sent, mut result) = (0, Ok(()));
    for (pid, start_ticks) in processes {
        match send(pid, start_ticks) {
            Ok(_) => sent += 1,
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {}
            Err(error) => {
                tracing::debug!(pid, number, %error, "could not send a signal");
                result = Err(error);
            }
        }
    }
    // If only some refuse, the rest still deserves its time to close.
    if sent > 0 && number != libc::SIGKILL {
        return Ok(sent);
    }
    result.map(|()| sent)
}

pub(super) struct OwnCpuMeter(Duration);

impl OwnCpuMeter {
    pub fn start() -> io::Result<Self> {
        own_cpu_time().map(Self)
    }

    pub fn elapsed(&self) -> io::Result<Duration> {
        Ok(own_cpu_time()?.saturating_sub(self.0))
    }
}

pub(super) fn own_cpu_time() -> io::Result<Duration> {
    // SAFETY: all zeroes is a valid `rusage`, and `getrusage` only writes to it.
    let usage = unsafe {
        let mut usage: libc::rusage = mem::zeroed();
        check(libc::getrusage(libc::RUSAGE_SELF, &mut usage))?;
        usage
    };
    let time = |t: libc::timeval| {
        Duration::new(t.tv_sec as u64, 0) + Duration::from_micros(t.tv_usec as u64)
    };
    Ok(time(usage.ru_utime) + time(usage.ru_stime))
}

fn own_pid() -> pid_t {
    std::process::id() as pid_t
}

fn check(result: i32) -> io::Result<i32> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_of_threads_that_are_gone_are_kept() {
        let mut total = LastSeen::default();
        assert_eq!(total.update(HashMap::from([(1, 10), (2, 5)])), 15);
        assert_eq!(total.update(HashMap::from([(1, 12)])), 17);
        // ID 1 was used again.
        assert_eq!(total.update(HashMap::from([(1, 3)])), 20);
        assert_eq!(total.update(HashMap::new()), 20);
    }
}
