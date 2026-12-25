use tracing::warn;
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT,
            CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW, CR_SUCCESS,
        },
        Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND, IDXGIFactory1,
        },
        System::SystemInformation::{
            GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX,
        },
    },
    core::w,
};
use windows_registry::{Key, LOCAL_MACHINE};

use super::PlatformInfo;

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const BIOS: &str = r"HARDWARE\DESCRIPTION\System\BIOS";
const TCPIP: &str = r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters";
const DEVICES: &str = r"SYSTEM\CurrentControlSet\Enum";
const DRIVERS: &str = r"SYSTEM\CurrentControlSet\Control\Class";
const PROCESSORS: &str = r"HARDWARE\DESCRIPTION\System\CentralProcessor";

/// Vendor and device ID of the "Microsoft Basic Render Driver", which renders on the CPU. Windows
/// does not set the software flag on it when the machine has no other adapter.
const BASIC_RENDER_DRIVER: (u32, u32) = (0x1414, 0x008c);

/// Also returns the PCI ids of all graphics cards, including those that no display uses.
pub(super) fn detect() -> (PlatformInfo, Vec<String>) {
    let (os, kernel) = os_version();
    let (cpu, logical_cpus) = cpu();
    let (gpus, gpu_note) = gpus();
    let cards = pci_cards();
    let mut drivers: Vec<_> = cards
        .iter()
        .filter_map(|card| card.driver.clone())
        .collect();
    drivers.dedup();
    let info = PlatformInfo {
        os,
        kernel,
        cpu,
        logical_cpus,
        gpus,
        gpu_note,
        gpu_driver: (!drivers.is_empty()).then(|| drivers.join("; ")),
        hostname: string(TCPIP, "Hostname").or_else(|| std::env::var("COMPUTERNAME").ok()),
        ram_bytes: ram_bytes(),
        board: board(),
        ..PlatformInfo::default()
    };
    (info, cards.into_iter().map(|card| card.id).collect())
}

fn string(key: &str, value: &str) -> Option<String> {
    let text = LOCAL_MACHINE
        .open(key)
        .and_then(|key| key.get_string(value));
    let text = text.ok()?.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn board() -> Option<String> {
    let parts = ["BaseBoardManufacturer", "BaseBoardProduct"].map(|value| string(BIOS, value));
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn ram_bytes() -> Option<u64> {
    let mut kib = 0;
    // SAFETY: the pointer is valid for the call.
    match unsafe { GetPhysicallyInstalledSystemMemory(&mut kib) } {
        Ok(()) if kib > 0 => return Some(kib * 1024),
        // Virtual machines often have no such table.
        result => warn!(?result, "the installed memory size is not available"),
    }
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the pointer is valid and `dwLength` says how large the struct is.
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    Some(status.ullTotalPhys)
}

struct Card {
    /// Vendor and device, for example `1002:15bf`.
    id: String,
    driver: Option<String>,
}

/// Every display controller plugged into the PCI bus. DXGI is no use for the fingerprint: it can
/// hide a card on hybrid laptops, and it knows nothing about cards without a driver.
fn pci_cards() -> Vec<Card> {
    let Ok(devices) = LOCAL_MACHINE.open(DEVICES) else {
        return Vec::new();
    };
    present_pci_devices()
        .iter()
        .filter_map(|instance| {
            let device = devices.open(instance).ok()?;
            let ids = ["HardwareID", "CompatibleIDs"]
                .iter()
                .filter_map(|value| device.get_multi_string(value).ok())
                .flatten()
                .collect::<Vec<_>>();
            Some(Card {
                id: display_controller(instance, &ids)?,
                driver: driver_version(&device),
            })
        })
        .collect()
}

/// Device instance ids such as `PCI\VEN_1002&DEV_15BF&SUBSYS_00000000&REV_C1\4&3B6F79CB&0&0041`.
fn present_pci_devices() -> Vec<String> {
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    let mut len = 0;
    // SAFETY: the length pointer is valid and the filter is a constant string.
    let result = unsafe { CM_Get_Device_ID_List_SizeW(&mut len, w!("PCI"), flags) };
    if result != CR_SUCCESS || len == 0 {
        warn!(?result, "could not list the PCI devices");
        return Vec::new();
    }
    let mut buffer = vec![0; len as usize];
    // SAFETY: the buffer's length is passed along with it.
    let result = unsafe { CM_Get_Device_ID_ListW(w!("PCI"), &mut buffer, flags) };
    if result != CR_SUCCESS {
        warn!(?result, "could not list the PCI devices");
        return Vec::new();
    }
    buffer
        .split(|&c| c == 0)
        .filter(|id| !id.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// The PCI id, if the device is a display controller: PCI base class 03, as on Linux.
fn display_controller(instance: &str, ids: &[String]) -> Option<String> {
    let is_display = ids.iter().any(|id| id.to_uppercase().contains("CC_03"));
    let instance = instance.to_ascii_lowercase();
    let part = |name| instance.split_once(name)?.1.get(..4);
    is_display.then_some(())?;
    Some(format!("{}:{}", part("ven_")?, part("dev_")?))
}

fn driver_version(device: &Key) -> Option<String> {
    let class = device.get_string("Driver").ok()?;
    let driver = LOCAL_MACHINE.open(format!(r"{DRIVERS}\{class}")).ok()?;
    let version = driver.get_string("DriverVersion").ok()?;
    Some(match driver.get_string("RadeonSoftwareVersion") {
        Ok(name) if !name.is_empty() => format!("AMD Software {name} ({version})"),
        _ => version,
    })
}

fn os_version() -> (Option<String>, Option<String>) {
    let Ok(key) = LOCAL_MACHINE.open(CURRENT_VERSION) else {
        return (None, None);
    };
    let build = key.get_string("CurrentBuildNumber").ok();
    let os = key.get_string("ProductName").ok().map(|product| {
        let build = build.as_deref().and_then(|build| build.parse().ok());
        os_name(&product, build, key.get_string("DisplayVersion").ok())
    });
    let kernel = build.map(|build| match key.get_u32("UBR") {
        Ok(revision) => format!("build {build}.{revision}"),
        Err(_) => format!("build {build}"),
    });
    (os, kernel)
}

/// The registry still says "Windows 10" on Windows 11, so the build number decides.
fn os_name(product: &str, build: Option<u32>, display_version: Option<String>) -> String {
    let mut name = product.to_owned();
    if build.is_some_and(|build| build >= 22000) {
        name = name.replacen("Windows 10", "Windows 11", 1);
    }
    if let Some(version) = display_version {
        name = format!("{name} {version}");
    }
    name
}

fn cpu() -> (Option<String>, Option<usize>) {
    let Ok(processors) = LOCAL_MACHINE.open(PROCESSORS) else {
        return (None, None);
    };
    let name = processors
        .open("0")
        .and_then(|cpu| cpu.get_string("ProcessorNameString"))
        .ok()
        .map(|name| name.trim().to_owned());
    // One subkey per logical CPU, across all processor groups.
    let count = processors.keys().ok().map(|keys| keys.count());
    (name, count)
}

/// The cards that were found, and a note when there are none or listing them failed part way.
fn gpus() -> (Vec<String>, Option<String>) {
    let mut gpus = Vec::new();
    let note = match list_gpus(&mut gpus) {
        Err(error) => Some(format!("listing the GPUs failed: {error}")),
        Ok(true) if gpus.is_empty() => {
            Some("only Microsoft's basic display driver is active".into())
        }
        Ok(_) => None,
    };
    (gpus, note)
}

/// Returns whether any software adapters were skipped.
fn list_gpus(gpus: &mut Vec<String>) -> windows::core::Result<bool> {
    // SAFETY: no preconditions; the returned COM pointer is owned by `factory`.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut skipped = false;
    for index in 0.. {
        // SAFETY: `factory` is a live interface; an index past the end returns an error.
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            adapter => adapter?,
        };
        // SAFETY: `adapter` is a live interface.
        let desc = unsafe { adapter.GetDesc1()? };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
            || (desc.VendorId, desc.DeviceId) == BASIC_RENDER_DRIVER
        {
            skipped = true;
            continue;
        }
        let end = desc.Description.iter().position(|&c| c == 0);
        let name = String::from_utf16_lossy(&desc.Description[..end.unwrap_or(128)]);
        gpus.push(format!(
            "{} [{:04x}:{:04x}]",
            name.trim(),
            desc.VendorId,
            desc.DeviceId
        ));
    }
    Ok(skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_is_not_reported_as_10() {
        let name = |build| os_name("Windows 10 Pro", Some(build), Some("24H2".into()));
        assert_eq!(name(26100), "Windows 11 Pro 24H2");
        assert_eq!(name(19045), "Windows 10 Pro 24H2");
    }

    #[test]
    fn only_display_controllers_count_as_cards() {
        let instance = r"PCI\VEN_1002&DEV_15BF&SUBSYS_00000000&REV_C1\4&1&0&0041";
        let ids = |class: &str| vec![format!(r"PCI\VEN_1002&DEV_15BF&{class}")];
        assert_eq!(
            display_controller(instance, &ids("CC_0300")).as_deref(),
            Some("1002:15bf")
        );
        // The card's own sound output.
        assert_eq!(display_controller(instance, &ids("CC_0403")), None);
    }

    #[test]
    fn detects_this_machine() {
        let (info, _) = detect();
        assert!(info.os.is_some());
        assert!(info.kernel.is_some());
        assert!(info.cpu.is_some());
        assert!(info.logical_cpus.is_some_and(|n| n > 0));
    }
}
