//! Linux temperatures from `/sys/class/hwmon` and `/sys/class/thermal`, and AMD GPU readings from
//! `/sys/class/drm`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use tracing::{debug, info};

use super::{Gives, GpuFound, PowerGate, Whole, WholeSource, plausible_celsius};

fn read(path: &Path) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_owned())
}

fn number(path: &Path) -> Option<f64> {
    read(path)?.parse().ok()
}

/// Folders inside `root` in a steady order.
fn folders(root: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    folders.sort();
    folders
}

/// CPU temperature files, in thousandths of a degree. More than one on multi-socket machines.
pub(super) struct CpuTemperature {
    files: Vec<PathBuf>,
    pub name: String,
}

impl CpuTemperature {
    /// `sys` is `/sys`.
    pub fn open(sys: &Path) -> Option<Self> {
        let chips = folders(&sys.join("class/hwmon"));
        let labelled = |driver: &str, wanted: &dyn Fn(&str) -> bool| -> Vec<PathBuf> {
            chips
                .iter()
                .filter(|chip| read(&chip.join("name")).as_deref() == Some(driver))
                .flat_map(|chip| folders(chip))
                .filter(|file| {
                    file.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("temp") && name.ends_with("_label"))
                        && read(file).is_some_and(|label| wanted(&label))
                })
                .filter_map(|file| {
                    let input = file.to_str()?.strip_suffix("_label")?.to_owned() + "_input";
                    Some(PathBuf::from(input))
                })
                .filter(|input| number(input).is_some())
                .collect()
        };
        let found = |files: Vec<PathBuf>, name: &str| {
            (!files.is_empty()).then(|| Self {
                files,
                name: name.to_owned(),
            })
        };
        for driver in ["k10temp", "zenpower"] {
            // Tctl can sit a fixed amount above the real temperature, Tdie never does.
            for label in ["Tdie", "Tctl"] {
                let files = labelled(driver, &|found| found == label);
                if let Some(this) = found(files, &format!("CPU sensor ({driver} {label})")) {
                    return Some(this);
                }
            }
        }
        let files = labelled("coretemp", &|label| label.starts_with("Package id"));
        found(files, "CPU sensor (coretemp package)").or_else(|| {
            let files = folders(&sys.join("class/thermal"))
                .into_iter()
                .filter(|zone| read(&zone.join("type")).as_deref() == Some("x86_pkg_temp"))
                .map(|zone| zone.join("temp"))
                .filter(|file| number(file).is_some())
                .collect();
            found(files, "CPU package thermal zone")
        })
    }

    fn celsius(&self) -> Option<f64> {
        self.files
            .iter()
            .filter_map(|file| plausible_celsius(number(file)? / 1000.0))
            .reduce(f64::max)
    }
}

impl WholeSource for CpuTemperature {
    fn poll(&mut self, whole: &mut Whole) {
        whole.cpu_celsius = whole.cpu_celsius.or_else(|| self.celsius());
    }
}

/// Every GPU run by the amdgpu driver. `sys` is `/sys`.
pub(super) fn amd_gpus(sys: &Path) -> Vec<GpuFound> {
    let mut gpus = Vec::new();
    for card in folders(&sys.join("class/drm")) {
        let Some(name) = card.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        // "card1", but not its outputs such as "card1-DP-1".
        if !name
            .strip_prefix("card")
            .is_some_and(|number| number.parse::<u32>().is_ok())
        {
            continue;
        }
        let device = card.join("device");
        let Some(hwmon) = folders(&device.join("hwmon"))
            .into_iter()
            .find(|chip| read(&chip.join("name")).as_deref() == Some("amdgpu"))
        else {
            debug!(name, "not an amdgpu card, or it has no sensors");
            continue;
        };
        let integrated = is_integrated(&device, &hwmon);
        // Older kernels have the average, some newer GPUs only the momentary value.
        let watts = ["power1_average", "power1_input"]
            .iter()
            .map(|file| hwmon.join(file))
            .find(|file| number(file).is_some());
        let celsius = hwmon.join("temp1_input");
        let gives = Gives {
            gpu_watts: watts.is_some() && !integrated,
            gpu_celsius: number(&celsius).is_some(),
            chip_watts: watts.is_some() && integrated,
            cpu_celsius: false,
        };
        info!(name, integrated, ?gives, "AMD GPU");
        gpus.push(GpuFound {
            name: format!(
                "AMD {} GPU ({name})",
                if integrated { "integrated" } else { "discrete" }
            ),
            discrete: !integrated,
            gives,
            source: Box::new(AmdGpu {
                device,
                watts,
                celsius,
                integrated,
                power: PowerGate::default(),
            }),
        });
    }
    gpus
}

/// The metrics table of integrated GPUs has format 2 or 3 and that of discrete ones format 1. On
/// older kernels, only integrated GPUs have a northbridge voltage.
fn is_integrated(device: &Path, hwmon: &Path) -> bool {
    match fs::read(device.join("gpu_metrics")).as_deref() {
        Ok([_, _, format, ..]) => *format >= 2,
        _ => read(&hwmon.join("in1_label")).as_deref() == Some("vddnb"),
    }
}

struct AmdGpu {
    device: PathBuf,
    watts: Option<PathBuf>,
    celsius: PathBuf,
    integrated: bool,
    power: PowerGate,
}

impl WholeSource for AmdGpu {
    fn poll(&mut self, whole: &mut Whole) {
        whole.gpu_pct =
            number(&self.device.join("gpu_busy_percent")).filter(|pct| (0.0..=100.0).contains(pct));
        let used = |file| number(&self.device.join(file));
        whole.gpu_memory_bytes = used("mem_info_vram_used")
            .map(|vram| (vram + used("mem_info_gtt_used").unwrap_or(0.0)) as u64);
        whole.gpu_celsius =
            number(&self.celsius).and_then(|milli| plausible_celsius(milli / 1000.0));
        let watts = self
            .watts
            .as_deref()
            .and_then(number)
            .and_then(|microwatts| self.power.check(microwatts / 1e6));
        if self.integrated {
            whole.chip_watts = watts;
        } else {
            whole.gpu_watts = watts;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, files: &[(&str, &[u8])]) {
        for (path, content) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
    }

    #[test]
    fn amd_cpu_prefers_tdie_over_tctl() {
        let sys = tempfile::tempdir().unwrap();
        write(
            sys.path(),
            &[
                ("class/hwmon/hwmon0/name", b"nvme\n"),
                ("class/hwmon/hwmon0/temp1_label", b"Tctl\n"),
                ("class/hwmon/hwmon0/temp1_input", b"99000\n"),
                ("class/hwmon/hwmon3/name", b"k10temp\n"),
                ("class/hwmon/hwmon3/temp1_label", b"Tctl\n"),
                ("class/hwmon/hwmon3/temp1_input", b"80000\n"),
            ],
        );
        let cpu = CpuTemperature::open(sys.path()).unwrap();
        assert_eq!(cpu.celsius(), Some(80.0));
        write(
            sys.path(),
            &[
                ("class/hwmon/hwmon3/temp2_label", b"Tdie\n"),
                ("class/hwmon/hwmon3/temp2_input", b"53500\n"),
            ],
        );
        let cpu = CpuTemperature::open(sys.path()).unwrap();
        assert_eq!(cpu.celsius(), Some(53.5));
        assert_eq!(cpu.name, "CPU sensor (k10temp Tdie)");
    }

    #[test]
    fn intel_cpu_uses_the_package_then_the_thermal_zone() {
        let sys = tempfile::tempdir().unwrap();
        assert!(CpuTemperature::open(sys.path()).is_none());
        write(
            sys.path(),
            &[
                ("class/thermal/thermal_zone0/type", b"acpitz\n"),
                ("class/thermal/thermal_zone0/temp", b"16800\n"),
                ("class/thermal/thermal_zone4/type", b"x86_pkg_temp\n"),
                ("class/thermal/thermal_zone4/temp", b"47000\n"),
            ],
        );
        let cpu = CpuTemperature::open(sys.path()).unwrap();
        assert_eq!(cpu.celsius(), Some(47.0));
        write(
            sys.path(),
            &[
                ("class/hwmon/hwmon1/name", b"coretemp\n"),
                ("class/hwmon/hwmon1/temp1_label", b"Package id 0\n"),
                ("class/hwmon/hwmon1/temp1_input", b"48000\n"),
                ("class/hwmon/hwmon1/temp2_label", b"Core 0\n"),
                ("class/hwmon/hwmon1/temp2_input", b"51000\n"),
            ],
        );
        let cpu = CpuTemperature::open(sys.path()).unwrap();
        assert_eq!(cpu.celsius(), Some(48.0));
    }

    const DISCRETE: &[(&str, &[u8])] = &[
        ("class/drm/card1/device/gpu_metrics", &[0x78, 0, 1, 3]),
        ("class/drm/card1/device/gpu_busy_percent", b"97\n"),
        ("class/drm/card1/device/mem_info_vram_used", b"4294967296\n"),
        ("class/drm/card1/device/mem_info_gtt_used", b"1048576\n"),
        ("class/drm/card1/device/hwmon/hwmon2/name", b"amdgpu\n"),
        (
            "class/drm/card1/device/hwmon/hwmon2/power1_average",
            b"211000000\n",
        ),
        (
            "class/drm/card1/device/hwmon/hwmon2/temp1_input",
            b"64000\n",
        ),
        ("class/drm/card1-DP-1/status", b"connected\n"),
    ];

    #[test]
    fn discrete_amd_gpu_reports_its_own_power() {
        let sys = tempfile::tempdir().unwrap();
        write(sys.path(), DISCRETE);
        let mut gpus = amd_gpus(sys.path());
        assert_eq!(gpus.len(), 1);
        assert!(gpus[0].discrete);
        let mut whole = Whole::default();
        gpus[0].source.poll(&mut whole);
        assert_eq!(
            whole,
            Whole {
                gpu_pct: Some(97.0),
                gpu_memory_bytes: Some(4294967296 + 1048576),
                gpu_watts: Some(211.0),
                gpu_celsius: Some(64.0),
                ..Whole::default()
            }
        );
    }

    #[test]
    fn integrated_amd_gpu_power_is_for_the_whole_chip() {
        let sys = tempfile::tempdir().unwrap();
        write(
            sys.path(),
            &[
                ("class/drm/card0/device/hwmon/hwmon5/name", b"amdgpu\n"),
                ("class/drm/card0/device/hwmon/hwmon5/in1_label", b"vddnb\n"),
                (
                    "class/drm/card0/device/hwmon/hwmon5/power1_input",
                    b"25000000\n",
                ),
            ],
        );
        let mut gpus = amd_gpus(sys.path());
        assert!(!gpus[0].discrete);
        let mut whole = Whole::default();
        gpus[0].source.poll(&mut whole);
        assert_eq!(whole.gpu_watts, None);
        assert_eq!(whole.chip_watts, Some(25.0));

        // With both, the discrete one is used.
        write(sys.path(), DISCRETE);
        let mut sources = super::super::Sources::default();
        let mut notes = Vec::new();
        sources.use_gpus(amd_gpus(sys.path()), &mut notes);
        assert_eq!(
            sources.names[0],
            "GPU power and temperature: AMD discrete GPU (card1)"
        );
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("not for AMD integrated GPU (card0)"));
    }
}
