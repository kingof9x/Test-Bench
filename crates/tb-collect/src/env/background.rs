//! How busy other programs keep the machine.

use std::{collections::HashMap, fmt, process, thread, time::Duration, time::Instant};

/// All processes of one program together.
#[derive(Debug, Clone, PartialEq)]
pub struct Busy {
    pub name: String,
    /// Share of the whole machine's CPU, 0 to 1.
    pub share: f64,
}

impl fmt::Display for Busy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {:.0}%", self.name, self.share * 100.0)
    }
}

pub(crate) struct Process {
    pub pid: u32,
    pub name: String,
    cpu_us: u64,
}

/// Every program that used any CPU while watching for this long, busiest first. TestIng-bench is
/// left out.
pub fn busiest(watch: Duration) -> Vec<Busy> {
    let start = Instant::now();
    let before = processes();
    thread::sleep(watch);
    let after = processes();
    let cpus = thread::available_parallelism().map_or(1, |n| n.get());
    let capacity_us = start.elapsed().as_micros() as f64 * cpus as f64;
    compare(&before, after, capacity_us)
}

fn compare(before: &[Process], after: Vec<Process>, capacity_us: f64) -> Vec<Busy> {
    let before: HashMap<_, _> = before
        .iter()
        .map(|p| ((p.pid, p.name.as_str()), p.cpu_us))
        .collect();
    let mut used: HashMap<String, u64> = HashMap::new();
    for process in after {
        // A process that is new since the first look used all of its time since then.
        let earlier = before.get(&(process.pid, process.name.as_str()));
        let used_us = process.cpu_us.saturating_sub(earlier.copied().unwrap_or(0));
        if used_us > 0 && process.pid != process::id() {
            *used.entry(process.name).or_default() += used_us;
        }
    }
    let mut busy: Vec<_> = used
        .into_iter()
        .map(|(name, used_us)| Busy {
            name,
            share: (used_us as f64 / capacity_us).min(1.0),
        })
        .collect();
    busy.sort_by(|a, b| {
        b.share
            .total_cmp(&a.share)
            .then_with(|| a.name.cmp(&b.name))
    });
    busy
}

/// Everything that is running, without the idle process. Empty if the OS would not say.
#[cfg(target_os = "linux")]
pub(crate) fn processes() -> Vec<Process> {
    // SAFETY: no preconditions.
    let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let us_per_tick = 1_000_000 / u64::try_from(ticks_per_second).unwrap_or(100).max(1);
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read(entry.path().join("stat")).ok()?;
            let (name, ticks) = parse_stat(&String::from_utf8_lossy(&stat))?;
            Some(Process {
                pid,
                name,
                cpu_us: ticks * us_per_tick,
            })
        })
        .collect()
}

/// Name and CPU time from `/proc/<pid>/stat`. The name is in parentheses and may contain any
/// character, including more parentheses.
#[cfg(any(target_os = "linux", test))]
fn parse_stat(stat: &str) -> Option<(String, u64)> {
    let (_, rest) = stat.split_once('(')?;
    let (name, rest) = rest.rsplit_once(')')?;
    let mut fields = rest.split_whitespace().skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    Some((name.to_owned(), user + system))
}

/// Everything that is running, without the idle process. Empty if the OS would not say.
///
/// One call returns them all, including the protected ones (such as the virus scanner) whose times
/// cannot be read one by one without administrator rights.
#[cfg(windows)]
pub(crate) fn processes() -> Vec<Process> {
    use windows::{
        Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation},
        Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH,
    };

    // In units of 8 bytes, which is the alignment the entries need.
    let mut buffer = vec![0_u64; 64 * 1024];
    for _ in 0..8 {
        let bytes = buffer.len() * size_of::<u64>();
        let mut needed = 0;
        // SAFETY: the buffer is writable for the length passed along with it.
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessInformation,
                buffer.as_mut_ptr().cast(),
                bytes as u32,
                &mut needed,
            )
        };
        if status.is_ok() {
            return parse_processes(&buffer);
        }
        if status != STATUS_INFO_LENGTH_MISMATCH {
            tracing::warn!(?status, "could not list the running processes");
            return Vec::new();
        }
        // More may have started by the next call.
        let wanted = (needed as usize).max(bytes) + 64 * 1024;
        buffer = vec![0; wanted.div_ceil(size_of::<u64>())];
    }
    Vec::new()
}

/// The buffer must have been filled by the kernel, because names in it are followed as pointers.
#[cfg(windows)]
fn parse_processes(buffer: &[u64]) -> Vec<Process> {
    use windows::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;

    // Documented as reserved, but unchanged since Windows NT: user and kernel time in units of
    // 100 ns, counted from the start of `Reserved1`.
    const USER_TIME: usize = 32;
    const KERNEL_TIME: usize = 40;

    let mut processes = Vec::new();
    let mut offset = 0;
    while offset + size_of::<SYSTEM_PROCESS_INFORMATION>() <= size_of_val(buffer) {
        // SAFETY: the range was just checked, and any bit pattern is valid for this struct.
        let entry = unsafe {
            buffer
                .as_ptr()
                .byte_add(offset)
                .cast::<SYSTEM_PROCESS_INFORMATION>()
                .read_unaligned()
        };
        let time = |at: usize| {
            let bytes = entry.Reserved1[at..at + 8].try_into().unwrap_or_default();
            u64::from_le_bytes(bytes)
        };
        let pid = entry.UniqueProcessId.0 as usize as u32;
        if pid != 0 {
            let name = if entry.ImageName.Buffer.is_null() {
                "System".to_owned()
            } else {
                let len = usize::from(entry.ImageName.Length) / 2;
                // SAFETY: the kernel points this at a name of that length inside `buffer`.
                let name = unsafe { std::slice::from_raw_parts(entry.ImageName.Buffer.0, len) };
                String::from_utf16_lossy(name)
            };
            processes.push(Process {
                pid,
                name: match name
                    .len()
                    .checked_sub(4)
                    .and_then(|at| name.split_at_checked(at))
                {
                    Some((stem, ext)) if ext.eq_ignore_ascii_case(".exe") => stem.to_owned(),
                    _ => name,
                },
                cpu_us: (time(USER_TIME) + time(KERNEL_TIME)) / 10,
            });
        }
        if entry.NextEntryOffset == 0 {
            break;
        }
        offset += entry.NextEntryOffset as usize;
    }
    processes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, name: &str, cpu_us: u64) -> Process {
        Process {
            pid,
            name: name.into(),
            cpu_us,
        }
    }

    #[test]
    fn adds_up_the_processes_of_a_program() {
        // Above any real process id, so that none of them is taken for this one.
        let id = |n| u32::MAX - n;
        let before = [
            process(id(1), "browser", 1_000),
            process(id(2), "browser", 0),
            process(id(3), "idle", 500),
        ];
        let after = vec![
            process(id(1), "browser", 6_000),
            process(id(2), "browser", 7_000),
            process(id(3), "idle", 500),
            process(id(4), "new", 3_000),
            process(process::id(), "us", 90_000),
        ];
        let busy = compare(&before, after, 100_000.0);
        let text: Vec<_> = busy.iter().map(ToString::to_string).collect();
        assert_eq!(text, ["browser 12%", "new 3%"]);
    }

    #[test]
    fn stat_with_an_awkward_name() {
        let stat = "42 (a) b (c) S 1 42 42 0 -1 4194304 10 0 0 0 70 30 0 0 20 0 1 0 5 6 7";
        assert_eq!(parse_stat(stat), Some(("a) b (c".into(), 100)));
        assert_eq!(parse_stat("nonsense"), None);
    }

    #[test]
    fn sees_this_process_and_its_cpu_time() {
        let own = |list: Vec<Process>| list.into_iter().find(|p| p.pid == process::id());
        let before = own(processes()).expect("this test is running");
        assert!(!before.name.is_empty() && !before.name.ends_with(".exe"));
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(200) {
            std::hint::spin_loop();
        }
        let after = own(processes()).unwrap();
        let used = after.cpu_us - before.cpu_us;
        // Other tests run in this process at the same time, so there is no useful upper limit.
        assert!(used > 20_000, "{used} us");
    }
}
