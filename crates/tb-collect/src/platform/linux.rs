use std::{fs, path::Path};

use tracing::debug;

use super::PlatformInfo;
use crate::env::tool;

const PCI_DEVICES: &str = "/sys/bus/pci/devices";
const PCI_IDS: [&str; 2] = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"];

/// Everything systemd read from the firmware's tables, which only root may read directly.
const UDEV_DMI: &str = "/run/udev/data/+dmi:id";

/// Also returns the PCI ids of all graphics cards, including those that no display uses.
pub(super) fn detect() -> (PlatformInfo, Vec<String>) {
    let os_release = fs::read_to_string("/etc/os-release")
        .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let cards = cards();

    let info = PlatformInfo {
        os: os_name(&os_release),
        kernel: read_trimmed("/proc/sys/kernel/osrelease"),
        cpu: cpu_model(&cpuinfo),
        logical_cpus: logical_cpus(&cpuinfo),
        gpus: cards.iter().map(|card| card.name.clone()).collect(),
        gpu_driver: gpu_driver(&cards),
        hostname: read_trimmed("/proc/sys/kernel/hostname"),
        ram_bytes: ram_bytes(),
        board: board(),
        ..PlatformInfo::default()
    };
    (info, cards.into_iter().map(|card| card.id).collect())
}

fn board() -> Option<String> {
    let parts = ["board_vendor", "board_name"]
        .map(|file| read_trimmed(Path::new("/sys/class/dmi/id").join(file)));
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn ram_bytes() -> Option<u64> {
    let installed = fs::read_to_string(UDEV_DMI)
        .ok()
        .and_then(|text| installed_ram(&text));
    installed.or_else(|| {
        debug!("the installed memory size is not available, using MemTotal");
        mem_total(&fs::read_to_string("/proc/meminfo").ok()?)
    })
}

/// Adds up the memory modules, which is also what Windows does. `MemTotal` would not match it,
/// because it leaves out what is set aside for an integrated GPU.
fn installed_ram(udev: &str) -> Option<u64> {
    let total = udev
        .lines()
        .filter_map(|line| line.strip_prefix("E:MEMORY_DEVICE_")?.split_once("_SIZE="))
        .filter(|(slot, _)| slot.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|(_, bytes)| bytes.trim().parse::<u64>().ok())
        .sum();
    (total > 0).then_some(total)
}

fn mem_total(meminfo: &str) -> Option<u64> {
    let kib = cpuinfo_values(meminfo, "MemTotal").next()?;
    Some(kib.strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024)
}

/// Mesa's or NVIDIA's version if a tool can tell, otherwise the kernel driver.
fn gpu_driver(cards: &[Card]) -> Option<String> {
    tool::output("vulkaninfo", &["--summary"])
        .and_then(|text| vulkan_driver(&text))
        .or_else(|| tool::output("glxinfo", &["-B"]).and_then(|text| opengl_driver(&text)))
        .or_else(|| {
            let version = read_trimmed("/sys/module/nvidia/version")?;
            Some(format!("NVIDIA {version}"))
        })
        .or_else(|| {
            let mut drivers: Vec<_> = cards.iter().filter_map(|c| c.driver.clone()).collect();
            drivers.sort();
            drivers.dedup();
            (!drivers.is_empty()).then(|| format!("{} (kernel driver)", drivers.join(", ")))
        })
}

/// From `vulkaninfo --summary`, skipping devices that render on the CPU.
fn vulkan_driver(text: &str) -> Option<String> {
    let mut found: Vec<String> = Vec::new();
    // The part before the first device lists layers and extensions.
    for device in text.split("\nGPU").skip(1) {
        let field = |key: &str| {
            device.lines().find_map(|line| {
                let (name, value) = line.split_once('=')?;
                (name.trim() == key).then(|| value.trim())
            })
        };
        if field("deviceType").is_some_and(|kind| kind.ends_with("_CPU")) {
            continue;
        }
        let parts = [field("driverName"), field("driverInfo")];
        let parts: Vec<_> = parts
            .into_iter()
            .flatten()
            .filter(|p| !p.is_empty())
            .collect();
        let driver = parts.join(" ");
        if !driver.is_empty() && !found.contains(&driver) {
            found.push(driver);
        }
    }
    (!found.is_empty()).then(|| found.join("; "))
}

/// From `glxinfo -B`, for example "Mesa 25.3.1".
fn opengl_driver(text: &str) -> Option<String> {
    let version = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("OpenGL version string:"))?;
    let driver = ["Mesa ", "NVIDIA "]
        .iter()
        .find_map(|name| version.find(name))?;
    Some(version[driver..].trim().to_owned())
}

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn os_name(os_release: &str) -> Option<String> {
    let field = |key: &str| {
        os_release.lines().find_map(|line| {
            let value = line.strip_prefix(key)?.strip_prefix('=')?;
            let value = value.trim().trim_matches(['"', '\'']);
            (!value.is_empty()).then(|| value.to_owned())
        })
    };
    field("PRETTY_NAME").or_else(|| field("NAME"))
}

fn cpuinfo_values<'a>(cpuinfo: &'a str, key: &str) -> impl Iterator<Item = &'a str> {
    cpuinfo.lines().filter_map(move |line| {
        let (name, value) = line.split_once(':')?;
        (name.trim() == key).then(|| value.trim())
    })
}

fn cpu_model(cpuinfo: &str) -> Option<String> {
    cpuinfo_values(cpuinfo, "model name")
        .next()
        .map(str::to_owned)
}

fn logical_cpus(cpuinfo: &str) -> Option<usize> {
    match cpuinfo_values(cpuinfo, "processor").count() {
        0 => None,
        n => Some(n),
    }
}

struct Card {
    /// Vendor and device, for example `1002:15bf`.
    id: String,
    name: String,
    /// Kernel driver.
    driver: Option<String>,
}

/// Display controllers on the PCI bus. Reading sysfs finds a card even when its driver is missing.
fn cards() -> Vec<Card> {
    let Ok(entries) = fs::read_dir(PCI_DEVICES) else {
        return Vec::new();
    };
    let mut devices: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    devices.sort();

    let pci_ids = PCI_IDS
        .iter()
        .find_map(|path| fs::read(path).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();

    devices
        .iter()
        .filter(|path| {
            // PCI base class 0x03 is "display controller".
            read_trimmed(path.join("class")).is_some_and(|class| class.starts_with("0x03"))
        })
        .filter_map(|path| {
            let vendor = pci_id(path, "vendor")?;
            let device = pci_id(path, "device")?;
            let name = path
                .file_name()
                .and_then(|address| nvidia_model(&address.to_string_lossy()))
                .or_else(|| pci_name(&pci_ids, &vendor, &device))
                .unwrap_or_else(|| format!("{} GPU", vendor_name(&vendor)));
            let driver = fs::read_link(path.join("driver")).ok();
            let driver = driver.and_then(|d| Some(d.file_name()?.to_string_lossy().into_owned()));
            let id = format!("{vendor}:{device}");
            Some(Card {
                name: format!("{name} [{id}]"),
                id,
                driver,
            })
        })
        .collect()
}

fn pci_id(device: &Path, file: &str) -> Option<String> {
    let id = read_trimmed(device.join(file))?;
    Some(id.trim_start_matches("0x").to_ascii_lowercase())
}

/// The NVIDIA driver knows the exact card name; `pci.ids` often lists several.
fn nvidia_model(pci_address: &str) -> Option<String> {
    let info = fs::read_to_string(format!(
        "/proc/driver/nvidia/gpus/{pci_address}/information"
    ))
    .ok()?;
    cpuinfo_values(&info, "Model").next().map(str::to_owned)
}

fn vendor_name(vendor: &str) -> &str {
    match vendor {
        "10de" => "NVIDIA",
        "1002" => "AMD",
        "8086" => "Intel",
        _ => "Unknown",
    }
}

/// Looks a device up in the `pci.ids` database: vendors start at column 0, their devices are
/// indented by one tab, and subsystems by two.
fn pci_name(pci_ids: &str, vendor: &str, device: &str) -> Option<String> {
    let mut lines = pci_ids.lines();
    lines.find(|line| {
        line.strip_prefix(vendor)
            .is_some_and(|r| r.starts_with(' '))
    })?;
    let name = lines
        .take_while(|line| line.is_empty() || line.starts_with(['\t', '#']))
        .find_map(|line| {
            let name = line.strip_prefix('\t')?.strip_prefix(device)?;
            name.starts_with(' ').then(|| name.trim())
        })?;
    Some(match vendor_name(vendor) {
        "Unknown" => name.to_owned(),
        known => format!("{known} {name}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_name_prefers_pretty_name_and_strips_quotes() {
        let text = "NAME=\"CachyOS Linux\"\nPRETTY_NAME=\"CachyOS\"\nID=cachyos\n";
        assert_eq!(os_name(text).as_deref(), Some("CachyOS"));
        assert_eq!(os_name("NAME=Arch\n").as_deref(), Some("Arch"));
        assert_eq!(os_name(""), None);
    }

    #[test]
    fn cpuinfo_gives_model_and_thread_count() {
        let text = "processor\t: 0\nmodel\t\t: 97\nmodel name\t: AMD Ryzen 9 7950X\n\n\
                    processor\t: 1\nmodel\t\t: 97\nmodel name\t: AMD Ryzen 9 7950X\n";
        assert_eq!(cpu_model(text).as_deref(), Some("AMD Ryzen 9 7950X"));
        assert_eq!(logical_cpus(text), Some(2));
        assert_eq!(logical_cpus(""), None);
    }

    #[test]
    fn pci_name_stays_inside_the_vendor_block() {
        let ids = "# comment\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\
                   \t744c  Navi 31 [Radeon RX 7900 XTX]\n\t\t1002 0e3b  Subsystem\n\
                   10de  NVIDIA Corporation\n\t2704  AD103 [GeForce RTX 4080]\n";
        assert_eq!(
            pci_name(ids, "1002", "744c").as_deref(),
            Some("AMD Navi 31 [Radeon RX 7900 XTX]")
        );
        assert_eq!(
            pci_name(ids, "10de", "2704").as_deref(),
            Some("NVIDIA AD103 [GeForce RTX 4080]")
        );
        assert_eq!(pci_name(ids, "1002", "2704"), None);
        assert_eq!(pci_name(ids, "8086", "744c"), None);
    }

    #[test]
    fn installed_memory_is_the_sum_of_the_modules() {
        let text = "I:1\nE:ID_VENDOR=Example\nE:MEMORY_ARRAY_MAX_CAPACITY=137438953472\n\
                    E:MEMORY_DEVICE_0_SIZE=34359738368\nE:MEMORY_DEVICE_0_TYPE=DDR5\n\
                    E:MEMORY_DEVICE_1_PRESENT=0\nE:MEMORY_DEVICE_2_SIZE=34359738368\n";
        assert_eq!(installed_ram(text), Some(64 << 30));
        assert_eq!(installed_ram("E:ID_VENDOR=Example\n"), None);
        assert_eq!(
            mem_total("MemTotal:       58520436 kB\nMemFree: 1 kB\n"),
            Some(58_520_436 * 1024)
        );
    }

    #[test]
    fn graphics_driver_version_skips_the_software_renderer() {
        let text = "Instance Layers:\n----\nVK_LAYER_x = y\n\nDevices:\n========\nGPU0:\n\
                    \tdeviceType         = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU\n\
                    \tdriverName         = radv\n\tdriverInfo         = Mesa 25.3.1-arch1.1\n\
                    GPU1:\n\tdeviceType         = PHYSICAL_DEVICE_TYPE_CPU\n\
                    \tdriverName         = llvmpipe\n\tdriverInfo         = Mesa 25.3.1 (LLVM 21)\n";
        assert_eq!(
            vulkan_driver(text).as_deref(),
            Some("radv Mesa 25.3.1-arch1.1")
        );
        assert_eq!(vulkan_driver("Devices:\n"), None);
        assert_eq!(
            opengl_driver("OpenGL version string: 4.6 (Compatibility Profile) Mesa 25.3.1\n")
                .as_deref(),
            Some("Mesa 25.3.1")
        );
    }

    #[test]
    fn detects_this_machine() {
        let (info, _) = detect();
        assert!(info.kernel.is_some());
        assert!(info.logical_cpus.is_some());
    }
}
