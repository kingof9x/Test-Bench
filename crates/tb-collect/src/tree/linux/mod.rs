mod cgroup;
mod proc;

use std::{
    collections::HashSet,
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

/// Reading PSS makes the kernel walk the memory map of every process, so it is done once a second,
/// plus whenever RSS has grown by a tenth so that a peak is not missed.
const PSS_INTERVAL_US: u64 = 1_000_000;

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
        // SAFETY: takes two integers and returns a new descriptor or -1. The child has not been
        // waited for, so its PID cannot have been reused.
        let fd = check(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32)?;
        Ok(ProcessTree {
            started,
            pid,
            // SAFETY: a new descriptor that nothing else owns.
            exited: unsafe { OwnedFd::from_raw_fd(fd) },
            group,
            earlier,
            status: None,
            retired: Counters::default(),
            highest: Counters::default(),
            last_pss: None,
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
    /// When PSS was last read, and RSS at that time.
    last_pss: Option<(u64, u64)>,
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
        let mut poll = libc::pollfd {
            fd: self.exited.as_raw_fd(),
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

        sample.cpu_user_us = self.highest.user_us;
        sample.cpu_system_us = self.highest.system_us;
        sample.io_read_bytes = self.highest.read;
        sample.io_write_bytes = self.highest.written;
        sample.disk_read_bytes = Some(self.highest.disk_read);
        sample.disk_write_bytes = Some(self.highest.disk_written);

        if self.pss_is_due(sample) {
            sample.pss_bytes = members
                .iter()
                .filter_map(|(pid, _)| proc::pss_bytes(*pid))
                .reduce(|a, b| a + b);
            self.last_pss = Some((sample.at_us, sample.resident_bytes));
        }
        Ok(())
    }

    /// The program is still being loaded at time zero, so nothing is read then.
    fn pss_is_due(&self, sample: &Sample) -> bool {
        sample.at_us > 0
            && self.last_pss.is_none_or(|(at_us, resident)| {
                sample.at_us >= at_us + PSS_INTERVAL_US
                    || sample.resident_bytes > resident + resident / 10
            })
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
