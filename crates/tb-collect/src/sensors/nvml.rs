//! NVIDIA GPU readings through NVML, which comes with the driver and is loaded only if present.

use std::sync::Arc;

use nvml_wrapper::{Nvml, enum_wrappers::device::TemperatureSensor, error::NvmlError};
use tracing::{debug, info, warn};

use super::{GpuFound, PowerGate, Whole, WholeSource, plausible_celsius};

#[cfg(windows)]
fn load() -> Result<Nvml, NvmlError> {
    // The full path, so that no other folder's nvml.dll is picked up.
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let library = std::path::Path::new(&system).join(r"System32\nvml.dll");
    Nvml::builder().lib_path(library.as_os_str()).init()
}

#[cfg(not(windows))]
fn load() -> Result<Nvml, NvmlError> {
    // The plain ".so" name only exists where development packages are installed.
    Nvml::builder()
        .lib_path("libnvidia-ml.so.1".as_ref())
        .init()
}

/// Every NVIDIA GPU. Empty, without a fuss, where there is no NVIDIA driver.
pub(super) fn open(notes: &mut Vec<String>) -> Vec<GpuFound> {
    let nvml = match load() {
        Ok(nvml) => Arc::new(nvml),
        Err(NvmlError::LibloadingError(error)) => {
            debug!(%error, "no NVIDIA driver library");
            return Vec::new();
        }
        Err(error) => {
            warn!(%error, "the NVIDIA library did not start");
            notes.push(format!(
                "NVIDIA GPU power and temperature are left out: the NVIDIA driver is installed but did not answer ({error}). Restarting or updating the driver may help."
            ));
            return Vec::new();
        }
    };
    let count = nvml.device_count().unwrap_or(0);
    (0..count)
        .filter_map(|index| {
            let device = nvml.device_by_index(index).ok()?;
            let name = device
                .name()
                .unwrap_or_else(|_| format!("NVIDIA GPU {index}"));
            info!(name, index, "NVIDIA GPU");
            Some(GpuFound {
                name,
                discrete: true,
                gives: device_gives(&device),
                source: Box::new(NvidiaGpu {
                    nvml: Arc::clone(&nvml),
                    index,
                    power: PowerGate::default(),
                }),
            })
        })
        .collect()
}

fn device_gives(device: &nvml_wrapper::Device<'_>) -> super::Gives {
    super::Gives {
        gpu_watts: device.power_usage().is_ok(),
        gpu_celsius: device.temperature(TemperatureSensor::Gpu).is_ok(),
        ..Default::default()
    }
}

struct NvidiaGpu {
    nvml: Arc<Nvml>,
    index: u32,
    power: PowerGate,
}

impl WholeSource for NvidiaGpu {
    fn poll(&mut self, whole: &mut Whole) {
        let device = match self.nvml.device_by_index(self.index) {
            Ok(device) => device,
            Err(error) => {
                debug!(%error, "the NVIDIA GPU did not answer");
                return;
            }
        };
        whole.gpu_watts = device
            .power_usage()
            .ok()
            .and_then(|milliwatts| self.power.check(f64::from(milliwatts) / 1000.0));
        whole.gpu_celsius = device
            .temperature(TemperatureSensor::Gpu)
            .ok()
            .and_then(|celsius| plausible_celsius(f64::from(celsius)));
        whole.gpu_pct = device
            .utilization_rates()
            .ok()
            .map(|rates| f64::from(rates.gpu.min(100)));
        whole.gpu_memory_bytes = device.memory_info().ok().map(|memory| memory.used);
    }
}
