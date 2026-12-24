use std::{fs, path::Path};

use super::PlatformInfo;

const PCI_DEVICES: &str = "/sys/bus/pci/devices";
const PCI_IDS: [&str; 2] = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"];

pub(super) fn detect() -> PlatformInfo {
    let os_release = fs::read_to_string("/etc/os-release")
        .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();

    PlatformInfo {
        os: os_name(&os_release),
        kernel: read_trimmed("/proc/sys/kernel/osrelease"),
        cpu: cpu_model(&cpuinfo),
        logical_cpus: logical_cpus(&cpuinfo),
        gpus: gpus(),
        gpu_note: None,
    }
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

/// Display controllers on the PCI bus. Reading sysfs finds a card even when its driver is missing.
fn gpus() -> Vec<String> {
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
            Some(format!("{name} [{vendor}:{device}]"))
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
    fn detects_this_machine() {
        let info = detect();
        assert!(info.kernel.is_some());
        assert!(info.logical_cpus.is_some());
    }
}
