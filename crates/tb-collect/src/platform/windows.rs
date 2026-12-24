use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND, IDXGIFactory1,
};
use windows_registry::LOCAL_MACHINE;

use super::PlatformInfo;

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const PROCESSORS: &str = r"HARDWARE\DESCRIPTION\System\CentralProcessor";

/// Vendor and device ID of the "Microsoft Basic Render Driver", which renders on the CPU. Windows
/// does not set the software flag on it when the machine has no other adapter.
const BASIC_RENDER_DRIVER: (u32, u32) = (0x1414, 0x008c);

pub(super) fn detect() -> PlatformInfo {
    let (os, kernel) = os_version();
    let (cpu, logical_cpus) = cpu();
    let (gpus, gpu_note) = gpus();
    PlatformInfo {
        os,
        kernel,
        cpu,
        logical_cpus,
        gpus,
        gpu_note,
    }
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
    fn detects_this_machine() {
        let info = detect();
        assert!(info.os.is_some());
        assert!(info.kernel.is_some());
        assert!(info.cpu.is_some());
        assert!(info.logical_cpus.is_some_and(|n| n > 0));
    }
}
