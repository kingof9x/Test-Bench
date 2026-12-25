//! What machine and OS are we running on?

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod imp;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod imp;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
compile_error!("TestIng-bench supports Windows and Linux only");

use tb_core::HwFingerprint;
use tracing::info;

/// Basic facts about this machine. A field is `None` (or empty) when the OS did not report it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    pub gpu_driver: Option<String>,
    pub hostname: Option<String>,
    /// Installed memory where the OS says, otherwise what is left for the OS to use.
    pub ram_bytes: Option<u64>,
    /// Mainboard maker and model.
    pub board: Option<String>,
    /// The same on both sides of a dual-boot machine.
    pub fingerprint: HwFingerprint,
}

impl PlatformInfo {
    pub fn detect() -> Self {
        let (mut info, mut gpu_ids) = imp::detect();
        gpu_ids.sort();
        // Straight from the processor, so that no OS can spell it differently.
        let cpu = cpu_brand().or_else(|| info.cpu.clone());
        info.fingerprint = HwFingerprint::new(
            cpu.as_deref().unwrap_or_default(),
            &gpu_ids.join(" "),
            info.ram_bytes.unwrap_or(0),
            info.board.as_deref().unwrap_or_default(),
        );
        info!(
            os = ?info.os, kernel = ?info.kernel, cpu, gpus = ?info.gpus, ?gpu_ids,
            driver = ?info.gpu_driver, ram = ?info.ram_bytes, board = ?info.board,
            fingerprint = info.fingerprint.hash, "detected this machine"
        );
        info
    }
}

/// The name built into the processor.
#[cfg(target_arch = "x86_64")]
fn cpu_brand() -> Option<String> {
    use std::arch::x86_64::__cpuid;
    #[allow(unused_unsafe)] // Newer Rust versions made this a safe function.
    // SAFETY: every x86-64 processor has the CPUID instruction.
    let read = |leaf| unsafe { __cpuid(leaf) };

    if read(0x8000_0000).eax < 0x8000_0004 {
        return None;
    }
    let bytes: Vec<u8> = (0x8000_0002..=0x8000_0004)
        .map(read)
        .flat_map(|r| [r.eax, r.ebx, r.ecx, r.edx])
        .flat_map(u32::to_le_bytes)
        .take_while(|&byte| byte != 0)
        .collect();
    let text = String::from_utf8_lossy(&bytes);
    let name = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

#[cfg(not(target_arch = "x86_64"))]
fn cpu_brand() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable() {
        let info = PlatformInfo::detect();
        assert_eq!(info.fingerprint.hash.len(), 64);
        assert!(info.ram_bytes.is_some_and(|bytes| bytes > 1 << 28));
        assert!(info.hostname.is_some());
        assert_eq!(info.fingerprint, PlatformInfo::detect().fingerprint);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn processor_name_agrees_with_the_os() {
        let (info, _) = imp::detect();
        if let (Some(brand), Some(os)) = (cpu_brand(), info.cpu) {
            let hash = |name: &str| HwFingerprint::new(name, "", 0, "").hash;
            assert_eq!(hash(&brand), hash(&os));
        }
    }
}
