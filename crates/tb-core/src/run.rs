use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};

/// One reading of the whole process tree. CPU and I/O count up from the start of the run and
/// include processes that have already exited. Memory is what the live processes hold right now.
///
/// An optional field is `None` when it was not read for this sample or this OS has no such number.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_switches: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_faults: Option<u64>,
    /// GPU use by the process tree where the OS can tell, 0-100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory_bytes: Option<u64>,
    /// Power and temperatures are for the whole GPU or CPU.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_watts: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_celsius: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_watts: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_celsius: Option<f64>,
    /// CPU time used by TestIng-bench itself since launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_cpu_us: Option<u64>,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl Sample {
    /// Seconds since launch.
    pub fn at(&self) -> f64 {
        self.at_us as f64 / 1e6
    }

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
    /// Attached to a program that something else started: its processes are found one by one, so
    /// one that lived very shortly may be missing.
    Attached,
}

/// What the machine looked like during a run: everything that could explain a difference.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvSnapshot {
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub cpu: Option<String>,
    pub logical_cpus: Option<usize>,
    pub gpus: Vec<String>,
    pub gpu_driver: Option<String>,
    pub ram_bytes: Option<u64>,
    /// "Native", or the Proton / Wine version.
    pub runtime: Option<String>,
    pub dxvk: Option<String>,
    pub vkd3d: Option<String>,
    /// Frame capture tool and version.
    pub frame_source: Option<String>,
    /// Windows power plan or Linux governor.
    pub power_profile: Option<String>,
    pub on_battery: Option<bool>,
    /// For example "2560x1440".
    pub resolution: Option<String>,
    pub refresh_hz: Option<f64>,
    pub vrr: Option<bool>,
    pub compositor: Option<String>,
    /// Busiest other programs just before the run, for example "firefox 12%".
    pub background: Vec<String>,
    pub launch: Option<String>,
    pub launch_env: BTreeMap<String, String>,
    pub tool_version: Option<String>,
}

/// One launch of a program, with everything it started.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
