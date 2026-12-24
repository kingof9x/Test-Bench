//! What machine and OS are we running on?

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod imp;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod imp;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
compile_error!("TestIng-bench supports Windows and Linux only");

/// Basic facts about this machine. A field is `None` (or empty) when the OS did not report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformInfo {
    /// Marketing name and version, e.g. `CachyOS` or `Windows 11 Pro 24H2`.
    pub os: Option<String>,
    /// Kernel release on Linux, full build number on Windows.
    pub kernel: Option<String>,
    pub cpu: Option<String>,
    pub logical_cpus: Option<usize>,
    pub gpus: Vec<String>,
    /// Why `gpus` may be empty or incomplete.
    pub gpu_note: Option<String>,
}

impl PlatformInfo {
    pub fn detect() -> Self {
        imp::detect()
    }
}
