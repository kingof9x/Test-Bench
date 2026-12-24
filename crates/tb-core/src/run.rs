use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

/// One reading of the whole process tree. CPU and I/O count up from the start of the run and
/// include processes that have already exited. Memory is what the live processes hold right now.
///
/// An optional field is `None` when it was not read for this sample or this OS has no such number.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sample {
    /// Microseconds since the program was launched.
    pub at_us: u64,
    pub cpu_user_us: u64,
    pub cpu_system_us: u64,
    /// Live processes in the tree.
    pub processes: u32,
    /// Live processes with a number we were not allowed to read: memory on Windows, I/O on Linux.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unreadable: u32,
    /// RSS on Linux, working set on Windows. Memory shared by several processes counts once for
    /// each of them.
    pub resident_bytes: u64,
    /// Linux PSS: like RSS, but shared memory is split between the processes that share it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pss_bytes: Option<u64>,
    /// Windows private bytes: memory that no other process can share, in RAM or paged out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_bytes: Option<u64>,
    /// Bytes passed through read and write calls, whether or not a disk was involved.
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    /// Linux only: the part of the I/O that went to storage rather than the file cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_read_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_write_bytes: Option<u64>,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl Sample {
    pub fn cpu_us(&self) -> u64 {
        self.cpu_user_us + self.cpu_system_us
    }
}

/// How the process tree was tracked, which decides how exact the CPU total is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeSource {
    /// Linux cgroup v2: the kernel adds up CPU time for every process.
    Cgroup,
    /// Linux without a cgroup of our own: added up from `/proc`.
    Proc,
    /// Windows Job Object: the kernel adds up CPU time and I/O for every process.
    JobObject,
}

/// What the machine looked like during a run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSnapshot {
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub cpu: Option<String>,
    pub logical_cpus: Option<usize>,
    pub gpus: Vec<String>,
}

/// One launch of a program, with everything it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub started_at: SystemTime,
    /// The program and its arguments.
    pub command: Vec<String>,
    /// Launch until measuring stopped, normally when the last process of the tree exited.
    pub wall_time: Duration,
    /// Launch until the launched program itself exited.
    pub program_time: Duration,
    /// On Linux, 128 plus the signal number when a signal ended the program.
    pub exit_code: i32,
    pub source: TreeSource,
    pub sample_hz: u32,
    pub samples: Vec<Sample>,
    /// The memory peak the OS itself kept, which cannot miss a spike between two samples. On Linux
    /// this is what the cgroup used, including file cache. On Windows it is committed memory.
    pub os_peak_bytes: Option<u64>,
    /// Processes of the tree that were still running when measuring stopped.
    pub left_running: u32,
    /// CPU time TestIng-bench itself used during the run.
    pub own_cpu_time: Duration,
    pub env: EnvSnapshot,
}
