//! What machine and operating system is this?

use serde::Serialize;
use tb_core::{HwFingerprint, Os};

#[derive(Debug, Clone, Serialize)]
pub struct PlatformInfo {
    pub os: Os,
    /// For example "Windows 11 Pro" or "CachyOS Linux".
    pub os_name: String,
    /// Windows build number or Linux kernel release.
    pub kernel: String,
    pub hostname: String,
    pub cpu: String,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub ram_bytes: u64,
    pub gpus: Vec<GpuInfo>,
    pub board: String,
    pub fingerprint: HwFingerprint,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GpuInfo {
    pub name: String,
    /// "vendor:device" in lowercase hex, for example "1002:15bf". Same on Windows and Linux.
    pub pci_id: String,
    pub driver: String,
}

impl GpuInfo {
    pub fn is_amd(&self) -> bool {
        self.pci_id.starts_with("1002:")
    }
    pub fn is_nvidia(&self) -> bool {
        self.pci_id.starts_with("10de:")
    }
    pub fn is_intel(&self) -> bool {
        self.pci_id.starts_with("8086:")
    }
}

impl PlatformInfo {
    pub fn gather() -> Self {
        use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
        let sys = System::new_with_specifics(RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing()).with_memory(MemoryRefreshKind::nothing().with_ram()));
        let cpus = sys.as_ref().map(System::cpus).unwrap_or_default();
        let cpu = cpus.first().map(|c| c.brand().trim().to_string()).unwrap_or_else(|| "unknown CPU".into());
        let logical_cores = cpus.len().max(1);
        let ram_bytes = sys.as_ref().map(System::total_memory).unwrap_or_default();
        let (gpus, board) = (os::gpus(), os::board());
        let mut ids: Vec<&str> = gpus.iter().map(|g| g.pci_id.as_str()).filter(|s| !s.is_empty()).collect();
        ids.sort_unstable();
        ids.dedup();
        let fingerprint = HwFingerprint::new(&cpu, &ids.join(" "), ram_bytes, &board);
        Self {
            os: Os::current(),
            os_name: System::long_os_version().or_else(|_| System::name()).unwrap_or_else(|_| "unknown".into()),
            kernel: System::kernel_version().unwrap_or_else(|_| "unknown".into()),
            hostname: System::host_name().unwrap_or_else(|_| "unknown".into()),
            cpu,
            physical_cores: System::physical_core_count().unwrap_or(logical_cores),
            logical_cores,
            ram_bytes,
            gpus,
            board,
            fingerprint,
        }
    }

    pub fn gpu_names(&self) -> String {
        if self.gpus.is_empty() { "none found".into() } else { self.gpus.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(" + ") }
    }

    pub fn gpu_drivers(&self) -> String {
        self.gpus.iter().map(|g| g.driver.as_str()).filter(|d| !d.is_empty()).collect::<Vec<_>>().join(" + ")
    }
}

#[cfg(windows)]
mod os {
    use super::GpuInfo;
    use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
    use windows::core::PCWSTR;
    use windows_registry::LOCAL_MACHINE;

    const DISPLAY_CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

    pub fn gpus() -> Vec<GpuInfo> {
        let mut found: Vec<GpuInfo> = Vec::new();
        for i in 0.. {
            let mut dev = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            // SAFETY: `dev` is a valid, correctly sized structure for the whole call.
            if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dev, 0) }.as_bool() {
                break;
            }
            let id = text(&dev.DeviceID).to_lowercase();
            // One adapter shows up once per output; virtual displays have no PCI id.
            let Some(pci_id) = pci_id(&id) else { continue };
            let name = text(&dev.DeviceString);
            if found.iter().any(|g| g.pci_id == pci_id && g.name == name) {
                continue;
            }
            found.push(GpuInfo { driver: driver_version(&name).unwrap_or_default(), name, pci_id });
        }
        found
    }

    fn text(utf16: &[u16]) -> String {
        let end = utf16.iter().position(|c| *c == 0).unwrap_or(utf16.len());
        String::from_utf16_lossy(&utf16[..end]).trim().to_string()
    }

    /// "pci\ven_1002&dev_15bf&..." -> "1002:15bf"
    pub fn pci_id(device_id: &str) -> Option<String> {
        let part = |tag: &str| {
            let at = device_id.find(tag)? + tag.len();
            device_id.get(at..at + 4)
        };
        Some(format!("{}:{}", part("ven_")?, part("dev_")?))
    }

    fn driver_version(name: &str) -> Option<String> {
        let class = LOCAL_MACHINE.open(DISPLAY_CLASS).ok()?;
        class
            .keys()
            .ok()?
            .filter(|k| k.chars().all(|c| c.is_ascii_digit()))
            .filter_map(|k| class.open(k).ok())
            .find(|k| k.get_string("DriverDesc").is_ok_and(|d| d.trim() == name))
            .and_then(|k| k.get_string("DriverVersion").ok())
    }

    pub fn board() -> String {
        let Ok(bios) = LOCAL_MACHINE.open(r"HARDWARE\DESCRIPTION\System\BIOS") else { return String::new() };
        let get = |n: &str| bios.get_string(n).unwrap_or_default();
        format!("{} {}", get("BaseBoardManufacturer").trim(), get("BaseBoardProduct").trim()).trim().to_string()
    }

    #[test]
    fn reads_pci_ids() {
        assert_eq!(pci_id(r"pci\ven_1002&dev_15bf&subsys_0005").as_deref(), Some("1002:15bf"));
        assert_eq!(pci_id(r"root\basicrender"), None);
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::GpuInfo;
    use std::{fs, path::Path};

    fn read(p: impl AsRef<Path>) -> String {
        fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
    }

    pub fn gpus() -> Vec<GpuInfo> {
        let Ok(dir) = fs::read_dir("/sys/class/drm") else { return Vec::new() };
        let mut cards: Vec<_> = dir
            .flatten()
            .filter(|e| e.file_name().to_str().and_then(|n| n.strip_prefix("card")).is_some_and(|n| n.chars().all(|c| c.is_ascii_digit())))
            .map(|e| e.path().join("device"))
            .collect();
        cards.sort();
        cards
            .iter()
            .filter_map(|dev| {
                let id = |f: &str| read(dev.join(f)).trim_start_matches("0x").to_lowercase();
                let (vendor, device) = (id("vendor"), id("device"));
                if vendor.is_empty() || device.is_empty() {
                    return None;
                }
                let module = fs::read_link(dev.join("driver")).ok().and_then(|p| Some(p.file_name()?.to_str()?.to_string())).unwrap_or_default();
                let version = read(format!("/sys/module/{module}/version"));
                Some(GpuInfo {
                    name: pci_name(&vendor, &device).unwrap_or_else(|| format!("GPU {vendor}:{device}")),
                    pci_id: format!("{vendor}:{device}"),
                    driver: format!("{module} {version}").trim().to_string(),
                })
            })
            .collect()
    }

    fn pci_name(vendor: &str, device: &str) -> Option<String> {
        ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"].iter().find_map(|p| {
            let bytes = fs::read(p).ok()?;
            lookup(&String::from_utf8_lossy(&bytes), vendor, device)
        })
    }

    pub fn lookup(ids: &str, vendor: &str, device: &str) -> Option<String> {
        let short = match vendor {
            "1002" => "AMD",
            "10de" => "NVIDIA",
            "8086" => "Intel",
            _ => "",
        };
        ids.lines()
            .skip_while(|l| !l.starts_with(vendor))
            .skip(1)
            .take_while(|l| l.starts_with('\t') || l.starts_with('#') || l.is_empty())
            .find_map(|l| l.strip_prefix('\t')?.strip_prefix(device))
            .map(|n| format!("{short} {}", n.trim()).trim().to_string())
    }

    pub fn board() -> String {
        format!("{} {}", read("/sys/class/dmi/id/board_vendor"), read("/sys/class/dmi/id/board_name")).trim().to_string()
    }

    #[test]
    fn looks_up_pci_names() {
        let ids = "1002  Advanced Micro Devices\n\t15bf  Phoenix1\n\t\t1002 0001  sub\n\t744c  Navi 31\n10de  NVIDIA\n\t744c  wrong\n";
        assert_eq!(lookup(ids, "1002", "744c").as_deref(), Some("AMD Navi 31"));
        assert_eq!(lookup(ids, "1002", "ffff"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gathers_the_basics() {
        let p = PlatformInfo::gather();
        assert!(p.logical_cores >= 1 && p.ram_bytes > 1 << 28);
        assert!(!p.cpu.is_empty() && p.fingerprint.hash.len() == 64);
        assert_eq!(p.fingerprint, PlatformInfo::gather().fingerprint, "must be stable");
    }
}
