//! Following a program that we did not start. Windows does not let us put it in a Job Object
//! reliably, so its descendants are found in process snapshots and added up by hand.

use std::{
    collections::HashMap,
    io,
    os::windows::io::OwnedHandle,
    time::{Duration, Instant},
};

use tb_core::Sample;
use windows::Win32::{
    Foundation::{E_ACCESSDENIED, ERROR_INVALID_PARAMETER},
    System::{
        SystemInformation::GetSystemTimePreciseAsFileTime,
        Threading::{
            GetExitCodeProcess, GetProcessIoCounters, IO_COUNTERS,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
            TerminateProcess,
        },
    },
};

use super::{
    Times, exited, high_resolution_timer, memory, open, post_close, raw, reading, snapshot, ticks,
    times, wait_for,
};
use crate::tree::{
    Exit,
    meter::{Reading, UseMeter},
    names::{self, Candidate},
};

/// Listing every process takes a millisecond or more, so this limits it at high sample rates.
const SCAN_INTERVAL: Duration = Duration::from_millis(40);

pub fn candidates(name: &str) -> io::Result<Vec<Candidate>> {
    let own = std::process::id();
    let found = snapshot()?.into_iter();
    Ok(found
        // 0 is the idle process and 4 the kernel.
        .filter(|entry| entry.pid > 4 && entry.pid != own && names::matches(name, &entry.name))
        .map(|entry| Candidate {
            pid: entry.pid,
            parent: entry.parent,
            start: open(entry.pid, PROCESS_QUERY_LIMITED_INFORMATION)
                .and_then(|process| times(&process))
                .map_or(0, |times| times.created),
        })
        .collect())
}

/// A process of the tree. As long as we hold the handle, Windows does not use the PID again and
/// keeps the final CPU and I/O totals.
struct Member {
    process: OwnedHandle,
    created: u64,
    alive: bool,
    times: Times,
    io: IO_COUNTERS,
    page_faults: u64,
}

impl Member {
    fn open(pid: u32) -> windows::core::Result<Self> {
        let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)?;
        let times = times(&process)?;
        let mut member = Self {
            process,
            created: times.created,
            alive: true,
            times,
            io: IO_COUNTERS::default(),
            page_faults: 0,
        };
        member.update();
        Ok(member)
    }

    /// Reads the totals. Once it has exited they are final, so this then does nothing.
    fn update(&mut self) {
        if !self.alive {
            return;
        }
        // Checked first, so that the reading below is the final one if it has exited.
        self.alive = !exited(&self.process);
        if let Ok(times) = times(&self.process) {
            self.times = times;
        }
        let mut io = IO_COUNTERS::default();
        // SAFETY: the handle is open and `io` is writable.
        if unsafe { GetProcessIoCounters(raw(&self.process), &mut io) }.is_ok() {
            self.io = io;
        }
    }
}

pub struct AttachedTree {
    pid: u32,
    started: Instant,
    timer: Option<OwnedHandle>,
    /// Includes the ones that have exited.
    members: HashMap<u32, Member>,
    scanned: Option<Instant>,
    /// Live children that Windows did not let us open.
    refused: u32,
}

impl AttachedTree {
    /// Returns `None` if the process that was created at `created` no longer runs.
    pub fn open(pid: u32, created: u64) -> io::Result<Option<Self>> {
        let root = match Member::open(pid) {
            Ok(root) => root,
            Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(None),
            Err(error) if error.code() == E_ACCESSDENIED => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "Windows does not let TestIng-bench look at process {pid}. If that \
                         program runs as administrator, run TestIng-bench as administrator too."
                    ),
                ));
            }
            Err(error) => return Err(error.into()),
        };
        // `created` is zero if it could not be read a moment ago.
        if !root.alive || (created != 0 && root.created != created) {
            return Ok(None);
        }
        // SAFETY: this only returns the time.
        let now = ticks(unsafe { GetSystemTimePreciseAsFileTime() });
        let age = Duration::from_nanos(now.saturating_sub(root.created) * 100);
        let started = Instant::now();
        let mut tree = Self {
            pid,
            started: started.checked_sub(age).unwrap_or(started),
            timer: high_resolution_timer().ok(),
            members: HashMap::from([(pid, root)]),
            scanned: None,
            refused: 0,
        };
        tree.scan()?;
        Ok(Some(tree))
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    fn root(&self) -> &Member {
        &self.members[&self.pid]
    }

    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        wait_for(raw(&self.root().process), self.timer.as_ref(), timeout)
    }

    /// Adds descendants that are new since the last time.
    fn scan(&mut self) -> io::Result<()> {
        let own = std::process::id();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for entry in snapshot()? {
            // Not ourselves: we may have been started from the program being measured.
            if entry.pid != own && entry.pid != entry.parent {
                children.entry(entry.parent).or_default().push(entry.pid);
            }
        }
        self.scanned = Some(Instant::now());
        self.refused = 0;

        // A member that has exited is still the parent of the children it started.
        let mut parents: Vec<u32> = self.members.keys().copied().collect();
        while let Some(parent) = parents.pop() {
            let parent_created = self.members[&parent].created;
            for pid in children.remove(&parent).unwrap_or_default() {
                if self.members.contains_key(&pid) {
                    continue;
                }
                match Member::open(pid) {
                    // An older process had another parent, whose PID this one got later.
                    Ok(member) if member.created >= parent_created => {
                        tracing::debug!(pid, parent, "new process in the attached tree");
                        self.members.insert(pid, member);
                        parents.push(pid);
                    }
                    Ok(_) => {}
                    Err(error) if error.code() == E_ACCESSDENIED => {
                        tracing::debug!(pid, parent, "not allowed to open this process");
                        self.refused += 1;
                    }
                    // It has exited since.
                    Err(error) => tracing::debug!(pid, %error, "could not open a process"),
                }
            }
        }
        Ok(())
    }

    fn update(&mut self) -> io::Result<()> {
        if self.scanned.is_none_or(|at| at.elapsed() >= SCAN_INTERVAL) {
            self.scan()?;
        }
        self.members.values_mut().for_each(Member::update);
        Ok(())
    }

    fn any_alive(&mut self) -> bool {
        self.members.values_mut().for_each(Member::update);
        self.members.values().any(|member| member.alive)
    }

    pub fn is_empty(&mut self) -> io::Result<bool> {
        if self.any_alive() {
            return Ok(false);
        }
        // The last one may have started another just before it exited.
        self.scan()?;
        Ok(!self.any_alive())
    }

    fn alive(&self) -> impl Iterator<Item = (u32, &Member)> {
        let all = self.members.iter().map(|(pid, member)| (*pid, member));
        all.filter(|(_, member)| member.alive)
    }

    pub fn pids(&mut self) -> io::Result<Vec<u32>> {
        self.update()?;
        Ok(self.alive().map(|(pid, _)| pid).collect())
    }

    pub fn readings(&mut self, meter: &UseMeter) -> io::Result<Vec<Reading>> {
        self.update()?;
        let alive = self.alive();
        Ok(alive
            .filter_map(|(pid, member)| reading(pid, &member.process, meter).ok())
            .collect())
    }

    pub fn collect(&mut self, sample: &mut Sample) -> io::Result<()> {
        self.update()?;
        let (mut user, mut kernel, mut faults, mut private_bytes) = (0, 0, 0, 0);
        sample.unreadable = self.refused;
        for member in self.members.values_mut() {
            if member.alive {
                sample.processes += 1;
                match memory(&member.process) {
                    Ok(memory) => {
                        sample.resident_bytes += memory.WorkingSetSize as u64;
                        private_bytes += memory.PrivateUsage as u64;
                        let faults = u64::from(memory.PageFaultCount);
                        member.page_faults = member.page_faults.max(faults);
                    }
                    Err(_) if exited(&member.process) => {}
                    Err(_) => sample.unreadable += 1,
                }
            }
            user += member.times.user;
            kernel += member.times.kernel;
            faults += member.page_faults;
            sample.io_read_bytes += member.io.ReadTransferCount;
            sample.io_write_bytes += member.io.WriteTransferCount;
        }
        sample.cpu_user_us = user / 10;
        sample.cpu_system_us = kernel / 10;
        sample.private_bytes = Some(private_bytes);
        sample.page_faults = Some(faults);
        Ok(())
    }

    pub fn ask_to_close(&mut self) -> io::Result<usize> {
        Ok(post_close(&self.pids()?))
    }

    pub fn kill(&mut self) -> io::Result<()> {
        self.scan()?;
        self.members.values_mut().for_each(Member::update);
        let mut result = Ok(());
        for (pid, member) in self.alive() {
            // The handle in `member` keeps the PID from meaning another process.
            let ended = open(pid, PROCESS_TERMINATE)
                // SAFETY: the handle is open and allows this.
                .and_then(|process| unsafe { TerminateProcess(raw(&process), 1) });
            if let Err(error) = ended
                && !exited(&member.process)
            {
                result = Err(error.into());
            }
        }
        result
    }

    pub fn finish(mut self) -> io::Result<Exit> {
        while !self.wait(Duration::from_secs(1))? {}
        let mut code = 0;
        // SAFETY: the handle is open and `code` is writable.
        unsafe { GetExitCodeProcess(raw(&self.root().process), &mut code)? };
        self.scan()?;
        self.members.values_mut().for_each(Member::update);
        Ok(Exit {
            code: code as i32,
            os_peak_bytes: None,
            left_running: self.alive().count() as u32,
        })
    }
}
