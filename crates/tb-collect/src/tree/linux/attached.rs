//! Following a program that we did not start and are not the parent of, through `/proc`.

use std::{
    collections::HashMap,
    io,
    os::fd::OwnedFd,
    time::{Duration, Instant},
};

use libc::pid_t;
use tb_core::Sample;

use super::{
    PssTimer, SwitchTimer, own_pid, pidfd_open, poll_exit,
    proc::{self, Counters, Stat},
    signal,
};
use crate::tree::{
    Exit,
    meter::{Reading, UseMeter},
    names::{self, Candidate},
};

/// Reading the state of every process takes milliseconds, so this limits it at high sample rates.
const SCAN_INTERVAL: Duration = Duration::from_millis(40);

pub fn candidates(name: &str) -> io::Result<Vec<Candidate>> {
    let all = proc::all()?.into_iter();
    Ok(all
        .filter(|(pid, stat)| {
            *pid != own_pid()
                && !stat.is_dead()
                && names::matches_linux(name, &stat.name, &proc::argv0(*pid))
        })
        .map(|(pid, stat)| Candidate {
            pid: pid as u32,
            parent: stat.parent as u32,
            start: stat.start_ticks,
        })
        .collect())
}

/// Adds up a set of processes that come and go.
///
/// The kernel's totals for a process include the children it has waited for, so what a process
/// used moves to its parent when it is gone. That is lost if the parent is not one of ours or did
/// not wait; then the last totals we saw have to do.
#[derive(Default)]
struct Members {
    alive: HashMap<pid_t, Member>,
    /// Last totals of processes that are gone and whose parent does not have them.
    retired: Counters,
}

#[derive(Debug, Clone)]
struct Member {
    stat: Stat,
    /// Distance from the program we attached to.
    depth: u32,
    last: Counters,
}

impl Members {
    /// The first step: forgets who is gone and adds the descendants that are new.
    fn scan(&mut self, all: &HashMap<pid_t, Stat>, own: pid_t) {
        let gone: HashMap<pid_t, Member> = self
            .alive
            .extract_if(|pid, member| {
                all.get(pid)
                    .is_none_or(|now| now.start_ticks != member.stat.start_ticks)
            })
            .collect();
        for member in gone.values() {
            // If its parent went too, that one's parent may have both. Whoever is at the top of
            // the ones that are gone decides.
            let mut parent = member.stat.parent;
            while let Some(above) = gone.get(&parent) {
                parent = above.stat.parent;
            }
            if !self.alive.contains_key(&parent) {
                self.retired += member.last;
            }
        }

        let mut children: HashMap<pid_t, Vec<pid_t>> = HashMap::new();
        for (pid, stat) in all {
            if let Some(member) = self.alive.get_mut(pid) {
                // An orphan has a new parent now, but stays in the tree.
                member.stat = stat.clone();
            } else if *pid != own {
                // Not ourselves: we may have been started from the program being measured.
                children.entry(stat.parent).or_default().push(*pid);
            }
        }
        let mut parents: Vec<(pid_t, u32)> =
            self.alive.iter().map(|(pid, m)| (*pid, m.depth)).collect();
        while let Some((parent, depth)) = parents.pop() {
            for pid in children.remove(&parent).unwrap_or_default() {
                tracing::debug!(pid, parent, "new process in the attached tree");
                let member = Member {
                    stat: all[&pid].clone(),
                    depth: depth + 1,
                    last: Counters::default(),
                };
                self.alive.insert(pid, member);
                parents.push((pid, depth + 1));
            }
        }
    }

    /// The second step: reads the totals. Parents before children, because the other order could
    /// count a child twice that exits in between. Returns how many processes hid their I/O.
    fn read(&mut self, counters: impl Fn(pid_t) -> Option<(Counters, bool)>) -> u32 {
        let mut order: Vec<_> = self.alive.iter_mut().collect();
        order.sort_by_key(|(_, member)| member.depth);
        let mut denied = 0;
        for (pid, member) in order {
            if let Some((now, io_denied)) = counters(*pid) {
                // Never down, whatever happens to the PID.
                member.last = member.last.max(now);
                denied += u32::from(io_denied);
            }
        }
        denied
    }

    fn total(&self) -> Counters {
        let mut total = self.retired;
        for member in self.alive.values() {
            total += member.last;
        }
        total
    }

    fn running(&self) -> impl Iterator<Item = (pid_t, &Stat)> {
        let all = self.alive.iter().map(|(pid, member)| (*pid, &member.stat));
        all.filter(|(_, stat)| !stat.is_dead())
    }
}

pub struct AttachedTree {
    started: Instant,
    /// Readable once the program has exited.
    exited: OwnedFd,
    members: Members,
    scanned: Instant,
    unreadable: u32,
    /// Keeps the totals from dipping while a process that exits is in between two readings.
    highest: Counters,
    pss: PssTimer,
    switches: SwitchTimer,
}

impl AttachedTree {
    /// Returns `None` if the process that started at `start` ticks no longer runs.
    pub fn open(pid: u32, start: u64) -> io::Result<Option<Self>> {
        let pid = pid as pid_t;
        let exited = match pidfd_open(pid) {
            Ok(fd) => fd,
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => return Ok(None),
            Err(error) => return Err(error),
        };
        // Checked after opening, so the descriptor is certainly for this process.
        let Some(stat) = proc::stat(pid).filter(|s| s.start_ticks == start && !s.is_dead()) else {
            return Ok(None);
        };
        let now = Instant::now();
        let mut tree = Self {
            started: now.checked_sub(proc::age(&stat)?).unwrap_or(now),
            exited,
            members: Members::default(),
            scanned: now,
            unreadable: 0,
            highest: Counters::default(),
            pss: PssTimer::default(),
            switches: SwitchTimer::default(),
        };
        let root = Member {
            stat,
            depth: 0,
            last: Counters::default(),
        };
        tree.members.alive.insert(pid, root);
        tree.scan()?;
        Ok(Some(tree))
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        poll_exit(&self.exited, timeout)
    }

    fn scan(&mut self) -> io::Result<()> {
        self.members.scan(&proc::all()?, own_pid());
        self.scanned = Instant::now();
        self.unreadable = self.members.read(proc::counters);
        self.highest = self.highest.max(self.members.total());
        Ok(())
    }

    fn update(&mut self) -> io::Result<()> {
        if self.scanned.elapsed() >= SCAN_INTERVAL {
            self.scan()?;
        }
        Ok(())
    }

    pub fn is_empty(&mut self) -> io::Result<bool> {
        // Cheap as long as something runs: only that one is looked at.
        let runs = |(pid, stat): (pid_t, &Stat)| {
            proc::stat(pid).is_some_and(|now| now.start_ticks == stat.start_ticks && !now.is_dead())
        };
        if self.members.running().any(runs) {
            return Ok(false);
        }
        // The last one may have started another just before it exited.
        self.scan()?;
        Ok(self.members.running().next().is_none())
    }

    pub fn pids(&mut self) -> io::Result<Vec<u32>> {
        self.update()?;
        let running = self.members.running();
        Ok(running.map(|(pid, _)| pid as u32).collect())
    }

    pub fn readings(&mut self, _: &UseMeter) -> io::Result<Vec<Reading>> {
        self.update()?;
        let pids = self.members.running().map(|(pid, _)| pid);
        Ok(pids.filter_map(proc::reading).collect())
    }

    pub fn collect(&mut self, sample: &mut Sample) -> io::Result<()> {
        self.update()?;
        sample.unreadable = self.unreadable;
        for (_, stat) in self.members.running() {
            sample.processes += 1;
            sample.resident_bytes += stat.resident_bytes;
        }
        self.highest.fill(sample);
        let pids: Vec<pid_t> = self.members.running().map(|(pid, _)| pid).collect();
        self.pss.fill(sample, &pids);
        self.switches.fill(sample, &pids);
        Ok(())
    }

    pub fn ask_to_close(&mut self) -> io::Result<usize> {
        self.scan()?;
        self.signal(libc::SIGTERM)
    }

    pub fn kill(&mut self) -> io::Result<()> {
        self.scan()?;
        self.signal(libc::SIGKILL).map(drop)
    }

    fn signal(&self, number: i32) -> io::Result<usize> {
        let running = self.members.running();
        signal(running.map(|(pid, stat)| (pid, stat.start_ticks)), number)
    }

    pub fn finish(mut self) -> io::Result<Exit> {
        while !self.wait(Duration::from_secs(1))? {}
        self.scan()?;
        Ok(Exit {
            // Only the parent of a process gets to know.
            code: 0,
            os_peak_bytes: None,
            left_running: self.members.running().count() as u32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(parent: pid_t, start_ticks: u64) -> Stat {
        Stat {
            parent,
            start_ticks,
            ..Stat::default()
        }
    }

    fn used(user_us: u64) -> Option<(Counters, bool)> {
        let counters = Counters {
            user_us,
            ..Counters::default()
        };
        Some((counters, false))
    }

    /// 10 is the program, with child 11 and grandchild 12. 99 is us, below the program.
    fn tree() -> (Members, HashMap<pid_t, Stat>) {
        let all = HashMap::from([
            (1, stat(0, 0)),
            (10, stat(1, 5)),
            (11, stat(10, 6)),
            (12, stat(11, 7)),
            (99, stat(10, 8)),
            (50, stat(1, 9)),
        ]);
        let mut members = Members::default();
        let root = Member {
            stat: all[&10].clone(),
            depth: 0,
            last: Counters::default(),
        };
        members.alive.insert(10, root);
        members.scan(&all, 99);
        members.read(|_| used(100));
        assert_eq!(members.alive.len(), 3);
        assert_eq!(members.total().user_us, 300);
        (members, all)
    }

    #[test]
    fn a_child_moves_into_its_parents_total() {
        let (mut members, mut all) = tree();
        all.remove(&12);
        members.scan(&all, 99);
        members.read(|pid| used(if pid == 11 { 205 } else { 100 }));
        assert_eq!(members.total().user_us, 305);

        // Both gone at once: the program waited for 11, which had waited for 12.
        let (mut members, mut all) = tree();
        all.remove(&11);
        all.remove(&12);
        members.scan(&all, 99);
        members.read(|_| used(300));
        assert_eq!(members.total().user_us, 300);
    }

    #[test]
    fn an_orphan_stays_and_its_total_is_kept() {
        let (mut members, mut all) = tree();
        all.remove(&11);
        all.insert(12, stat(1, 7));
        members.scan(&all, 99);
        members.read(|pid| used(if pid == 10 { 200 } else { 150 }));
        assert_eq!(members.total().user_us, 350);

        // Its parent is not one of ours, so nobody else has its total.
        all.remove(&12);
        members.scan(&all, 99);
        members.read(|_| used(200));
        assert_eq!(members.total().user_us, 350);
    }

    #[test]
    fn a_pid_that_is_used_again_is_not_ours() {
        let (mut members, mut all) = tree();
        all.insert(12, stat(1, 70));
        members.scan(&all, 99);
        assert!(!members.alive.contains_key(&12));
    }
}
