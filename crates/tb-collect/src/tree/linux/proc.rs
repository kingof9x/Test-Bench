//! Per-process numbers from `/proc`.

use std::{collections::HashMap, fs, io, ops::AddAssign, sync::LazyLock, time::Duration};

use libc::pid_t;
use tb_core::Sample;

use crate::tree::{meter::Reading, names};

static CLOCK_TICK_US: LazyLock<u64> = LazyLock::new(|| {
    // SAFETY: `sysconf` has no preconditions.
    1_000_000 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64
});
static PAGE_BYTES: LazyLock<u64> = LazyLock::new(|| {
    // SAFETY: `sysconf` has no preconditions.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64
});

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stat {
    /// Cut at 15 bytes by the kernel.
    pub name: String,
    pub(super) state: char,
    pub parent: pid_t,
    /// CPU time in clock ticks, including children that this process has waited for.
    pub(super) user_ticks: u64,
    pub(super) system_ticks: u64,
    /// CPU time in clock ticks, user and system, without children.
    pub(super) own_ticks: u64,
    /// Including children, like the CPU time.
    pub(super) page_faults: u64,
    /// Since the machine started.
    pub start_ticks: u64,
    pub resident_bytes: u64,
}

impl Stat {
    /// Exited, but its parent has not waited for it yet.
    pub fn is_dead(&self) -> bool {
        matches!(self.state, 'Z' | 'X')
    }

    fn parse(text: &str) -> Option<Self> {
        // The name in parentheses may itself hold spaces and parentheses.
        let (start, rest) = text.rsplit_once(')')?;
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
        Some(Self {
            name: start.split_once('(')?.1.to_string(),
            state: fields.first()?.chars().next()?,
            parent: fields.get(1)?.parse().ok()?,
            user_ticks: number(11)? + number(13)?,
            system_ticks: number(12)? + number(14)?,
            own_ticks: number(11)? + number(12)?,
            page_faults: number(7)? + number(8)? + number(9)? + number(10)?,
            start_ticks: number(19)?,
            resident_bytes: number(21)? * *PAGE_BYTES,
        })
    }
}

/// Totals that only go up. Like CPU time, the kernel's I/O totals for a process include the
/// children it has waited for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub user_us: u64,
    pub system_us: u64,
    pub read: u64,
    pub written: u64,
    pub disk_read: u64,
    pub disk_written: u64,
    pub page_faults: u64,
}

impl Counters {
    pub fn max(self, other: Self) -> Self {
        Self {
            user_us: self.user_us.max(other.user_us),
            system_us: self.system_us.max(other.system_us),
            read: self.read.max(other.read),
            written: self.written.max(other.written),
            disk_read: self.disk_read.max(other.disk_read),
            disk_written: self.disk_written.max(other.disk_written),
            page_faults: self.page_faults.max(other.page_faults),
        }
    }

    pub fn fill(&self, sample: &mut Sample) {
        sample.cpu_user_us = self.user_us;
        sample.cpu_system_us = self.system_us;
        sample.io_read_bytes = self.read;
        sample.io_write_bytes = self.written;
        sample.disk_read_bytes = Some(self.disk_read);
        sample.disk_write_bytes = Some(self.disk_written);
        sample.page_faults = Some(self.page_faults);
    }
}

impl AddAssign for Counters {
    fn add_assign(&mut self, other: Self) {
        self.user_us += other.user_us;
        self.system_us += other.system_us;
        self.read += other.read;
        self.written += other.written;
        self.disk_read += other.disk_read;
        self.disk_written += other.disk_written;
        self.page_faults += other.page_faults;
    }
}

pub fn stat(pid: pid_t) -> Option<Stat> {
    // A process name need not be valid UTF-8.
    let bytes = fs::read(format!("/proc/{pid}/stat")).ok()?;
    Stat::parse(&String::from_utf8_lossy(&bytes))
}

/// Also returns whether the I/O totals are missing because the process runs as another user.
pub fn counters(pid: pid_t) -> Option<(Counters, bool)> {
    let stat = stat(pid)?;
    let io = fs::read_to_string(format!("/proc/{pid}/io"));
    let denied = matches!(&io, Err(error) if error.kind() == io::ErrorKind::PermissionDenied);
    let io = io.unwrap_or_default();
    let field = |name| field(&io, name).unwrap_or(0);
    let counters = Counters {
        user_us: stat.user_ticks * *CLOCK_TICK_US,
        system_us: stat.system_ticks * *CLOCK_TICK_US,
        read: field("rchar"),
        written: field("wchar"),
        disk_read: field("read_bytes"),
        disk_written: field("write_bytes"),
        page_faults: stat.page_faults,
    };
    Some((counters, denied))
}

/// The first word of the command line, normally the path of the program. Empty for a zombie or a
/// kernel thread.
pub fn argv0(pid: pid_t) -> String {
    let bytes = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let first = bytes.split(|&b| b == 0).next().unwrap_or(&[]);
    String::from_utf8_lossy(first).into_owned()
}

/// How long ago the process started, to within a clock tick (10 ms).
pub fn age(stat: &Stat) -> io::Result<Duration> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is writable. This clock, like start times, counts while the machine sleeps.
    super::check(unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) })?;
    let now = Duration::new(now.tv_sec as u64, now.tv_nsec as u32);
    Ok(now.saturating_sub(Duration::from_micros(stat.start_ticks * *CLOCK_TICK_US)))
}

/// For the process table. The name is not kept between readings, because a process has its
/// parent's name until it loads its own program.
pub fn reading(pid: pid_t) -> Option<Reading> {
    let stat = stat(pid)?;
    Some(Reading {
        pid: pid as u32,
        start: stat.start_ticks,
        name: names::display_name(&stat.name, &argv0(pid)),
        cpu: Duration::from_micros(stat.own_ticks * *CLOCK_TICK_US),
        age: age(&stat).ok()?,
        resident_bytes: stat.resident_bytes,
    })
}

/// Context switches of every thread of a process. The kernel only gives them per thread.
pub fn context_switches(pid: pid_t) -> Vec<(pid_t, u64)> {
    let Ok(threads) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    threads
        .flatten()
        .filter_map(|thread| {
            let status = fs::read_to_string(thread.path().join("status")).ok()?;
            let id = thread.file_name().to_str()?.parse().ok()?;
            Some((id, parse_switches(&status)?))
        })
        .collect()
}

fn parse_switches(status: &str) -> Option<u64> {
    Some(field(status, "voluntary_ctxt_switches")? + field(status, "nonvoluntary_ctxt_switches")?)
}

pub fn pss_bytes(pid: pid_t) -> Option<u64> {
    let rollup = fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    Some(field(&rollup, "Pss")? * 1024)
}

/// The number after `name:`.
fn field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let value = line.strip_prefix(name)?.strip_prefix(':')?;
        value.split_whitespace().next()?.parse().ok()
    })
}

pub fn all() -> io::Result<HashMap<pid_t, Stat>> {
    Ok(fs::read_dir("/proc")?
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            Some((pid, stat(pid)?))
        })
        .collect())
}

/// Everything below `root`, without `root` itself, parents before children.
pub fn descendants(processes: HashMap<pid_t, Stat>, root: pid_t) -> Vec<(pid_t, Stat)> {
    walk(processes, vec![root])
}

pub fn parents_first(processes: HashMap<pid_t, Stat>) -> Vec<(pid_t, Stat)> {
    let outside = processes
        .values()
        .map(|stat| stat.parent)
        .filter(|parent| !processes.contains_key(parent))
        .collect();
    walk(processes, outside)
}

fn walk(processes: HashMap<pid_t, Stat>, mut parents: Vec<pid_t>) -> Vec<(pid_t, Stat)> {
    let mut children: HashMap<pid_t, Vec<(pid_t, Stat)>> = HashMap::new();
    for (pid, stat) in processes {
        children.entry(stat.parent).or_default().push((pid, stat));
    }
    let mut found = Vec::new();
    while let Some(parent) = parents.pop() {
        for (pid, stat) in children.remove(&parent).unwrap_or_default() {
            parents.push(pid);
            found.push((pid, stat));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn child_of(parent: pid_t) -> Stat {
        Stat {
            state: 'S',
            parent,
            ..Stat::default()
        }
    }

    #[test]
    fn stat_survives_an_awkward_process_name() {
        let text = "42 (a) S (b) R 7 42 42 0 -1 4194304 100 20 3 4 11 12 13 14 20 0 1 0 5000 \
                    1000000 25 18446744073709551615 0 0\n";
        let stat = Stat::parse(text).unwrap();
        assert_eq!((stat.state, stat.parent), ('R', 7));
        assert_eq!((stat.user_ticks, stat.system_ticks), (24, 26));
        assert_eq!((stat.own_ticks, stat.page_faults), (23, 127));
        assert_eq!((stat.name.as_str(), stat.start_ticks), ("a) S (b", 5000));
        assert_eq!(stat.resident_bytes, 25 * *PAGE_BYTES);
        assert_eq!(Stat::parse(""), None);
    }

    #[test]
    fn fields_match_whole_names() {
        let io = "rchar: 5\nwchar: 6\nread_bytes: 7\nwrite_bytes: 8\ncancelled_write_bytes: 9\n";
        assert_eq!(field(io, "write_bytes"), Some(8));
        assert_eq!(field("Pss_Dirty:  1 kB\nPss:   20 kB\n", "Pss"), Some(20));
        assert_eq!(field(io, "missing"), None);
    }

    #[test]
    fn adds_both_kinds_of_context_switches() {
        let status = "Name:\tx\nvoluntary_ctxt_switches:\t150\nnonvoluntary_ctxt_switches:\t5\n";
        assert_eq!(parse_switches(status), Some(155));
        assert_eq!(parse_switches("Name:\tx\n"), None);
    }

    #[test]
    fn walks_every_level_and_nothing_else() {
        // 1 -> 90 -> 5 -> 6, and 2 is unrelated.
        let all = HashMap::from([
            (6, child_of(5)),
            (5, child_of(90)),
            (90, child_of(1)),
            (2, child_of(0)),
        ]);
        let pids = |found: Vec<(pid_t, Stat)>| found.iter().map(|p| p.0).collect::<Vec<_>>();
        assert_eq!(pids(descendants(all.clone(), 1)), [90, 5, 6]);
        assert_eq!(parents_first(all).len(), 4);
    }
}
