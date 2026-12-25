//! AMD GPU readings through ADL, the library that comes with AMD's Windows driver.
//!
//! Layouts and sensor numbers are from `adl_structures.h` and `adl_defines.h` in AMD's
//! display-library repository.

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    mem::size_of,
    ptr,
    rc::Rc,
};

use tracing::{debug, info, warn};
use windows::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    },
    core::{PCSTR, s, w},
};

use super::{Gives, GpuFound, PowerGate, Whole, WholeSource, plausible_celsius};

const ADL_OK: c_int = 0;
const ADL_MAX_PATH: usize = 256;
const ADL_PMLOG_MAX_SENSORS: usize = 256;

const ADL_ASIC_INTEGRATED: c_int = 1 << 1;
const ADL_ASIC_FUSION: c_int = 1 << 5;

const PMLOG_TEMPERATURE_EDGE: usize = 8;
const PMLOG_INFO_ACTIVITY_GFX: usize = 19;
const PMLOG_ASIC_POWER: usize = 23;
const PMLOG_TEMPERATURE_HOTSPOT: usize = 27;
const PMLOG_TEMPERATURE_GFX: usize = 28;
const PMLOG_TEMPERATURE_CPU: usize = 32;
const PMLOG_BOARD_POWER: usize = 73;

type Context = *mut c_void;
type MallocCallback = unsafe extern "system" fn(c_int) -> *mut c_void;

#[repr(C)]
#[derive(Clone)]
struct AdapterInfo {
    size: c_int,
    adapter_index: c_int,
    udid: [c_char; ADL_MAX_PATH],
    bus: c_int,
    device: c_int,
    function: c_int,
    vendor_id: c_int,
    adapter_name: [c_char; ADL_MAX_PATH],
    display_name: [c_char; ADL_MAX_PATH],
    present: c_int,
    exist: c_int,
    driver_path: [c_char; ADL_MAX_PATH],
    driver_path_ext: [c_char; ADL_MAX_PATH],
    pnp_string: [c_char; ADL_MAX_PATH],
    os_display_index: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SingleSensorData {
    supported: c_int,
    value: c_int,
}

#[repr(C)]
struct PmLogDataOutput {
    size: c_int,
    sensors: [SingleSensorData; ADL_PMLOG_MAX_SENSORS],
}

impl PmLogDataOutput {
    fn get(&self, sensor: usize) -> Option<f64> {
        let data = self.sensors[sensor];
        (data.supported != 0).then_some(f64::from(data.value))
    }
}

type MainControlCreate = unsafe extern "C" fn(MallocCallback, c_int, *mut Context) -> c_int;
type MainControlDestroy = unsafe extern "C" fn(Context) -> c_int;
type NumberOfAdaptersGet = unsafe extern "C" fn(Context, *mut c_int) -> c_int;
type AdapterInfoGet = unsafe extern "C" fn(Context, *mut AdapterInfo, c_int) -> c_int;
type AsicFamilyTypeGet = unsafe extern "C" fn(Context, c_int, *mut c_int, *mut c_int) -> c_int;
type QueryPmLogDataGet = unsafe extern "C" fn(Context, c_int, *mut PmLogDataOutput) -> c_int;

/// ADL asks for memory this way for the lists it returns. None of the functions used here return
/// one, but the callback is required.
unsafe extern "system" fn allocate(bytes: c_int) -> *mut c_void {
    debug!(bytes, "ADL asked for memory");
    let words = usize::try_from(bytes).unwrap_or(0).div_ceil(16);
    // Never freed, because ADL has no matching callback to free it.
    Box::leak(vec![0u128; words].into_boxed_slice())
        .as_mut_ptr()
        .cast()
}

/// The loaded library with its session.
struct Adl {
    module: HMODULE,
    context: Context,
    destroy: MainControlDestroy,
    query: QueryPmLogDataGet,
}

impl Drop for Adl {
    fn drop(&mut self) {
        // SAFETY: the session and library are open, and nothing uses them after this.
        unsafe {
            (self.destroy)(self.context);
            let _ = FreeLibrary(self.module);
        }
    }
}

impl Adl {
    fn sensors(&self, adapter: c_int) -> Result<Box<PmLogDataOutput>, c_int> {
        let mut output = Box::new(PmLogDataOutput {
            size: size_of::<PmLogDataOutput>() as c_int,
            sensors: [SingleSensorData::default(); ADL_PMLOG_MAX_SENSORS],
        });
        // SAFETY: the session is open and `output` has the layout ADL expects.
        match unsafe { (self.query)(self.context, adapter, &mut *output) } {
            ADL_OK => Ok(output),
            code => Err(code),
        }
    }
}

/// Looks up an ADL function.
///
/// # Safety
/// `F` must be the function pointer type that ADL documents for `name`.
unsafe fn function<F: Copy>(module: HMODULE, name: PCSTR) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    // SAFETY: the module is loaded and `name` is null-terminated.
    let address = unsafe { GetProcAddress(module, name) }?;
    // SAFETY: both are function pointers of the same size, and the caller vouches for the type.
    Some(unsafe { std::mem::transmute_copy(&address) })
}

/// Every AMD GPU whose driver answers. Adds a note when the driver is there but doesn't.
pub(super) fn open(notes: &mut Vec<String>) -> Vec<GpuFound> {
    // Only from System32, where the driver puts it.
    // SAFETY: the name is null-terminated.
    let loaded = unsafe { LoadLibraryExW(w!("atiadlxx.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) };
    let module = match loaded {
        Ok(module) => module,
        Err(error) => {
            debug!(%error, "no AMD driver library");
            return Vec::new();
        }
    };
    match open_loaded(module) {
        Ok(gpus) => gpus,
        Err(problem) => {
            warn!(problem, "the AMD driver did not give readings");
            notes.push(format!(
                "GPU power and temperature are left out: the AMD graphics driver is installed but {problem}. Updating the driver may help."
            ));
            Vec::new()
        }
    }
}

fn open_loaded(module: HMODULE) -> Result<Vec<GpuFound>, String> {
    // SAFETY: the types are the ones in ADL's documentation.
    let functions = unsafe {
        (|| {
            Some((
                function::<MainControlCreate>(module, s!("ADL2_Main_Control_Create"))?,
                function::<MainControlDestroy>(module, s!("ADL2_Main_Control_Destroy"))?,
                function::<QueryPmLogDataGet>(module, s!("ADL2_New_QueryPMLogData_Get"))?,
                function::<NumberOfAdaptersGet>(module, s!("ADL2_Adapter_NumberOfAdapters_Get"))?,
                function::<AdapterInfoGet>(module, s!("ADL2_Adapter_AdapterInfo_Get"))?,
            ))
        })()
    };
    let free = || {
        // SAFETY: the library is loaded and nothing from it is used after this.
        let _ = unsafe { FreeLibrary(module) };
    };
    let Some((create, destroy, query, count, info)) = functions else {
        free();
        return Err("is too old to report them".into());
    };
    // SAFETY: as above. This one is optional.
    let family =
        unsafe { function::<AsicFamilyTypeGet>(module, s!("ADL2_Adapter_ASICFamilyType_Get")) };

    let mut context = ptr::null_mut();
    // SAFETY: the callback allocates what is asked for, and `context` is valid for writes. The 1
    // means only GPUs that are present.
    let code = unsafe { create(allocate, 1, &mut context) };
    if code != ADL_OK {
        free();
        return Err(format!("did not start (ADL code {code})"));
    }
    let adl = Rc::new(Adl {
        module,
        context,
        destroy,
        query,
    });

    let mut adapters = 0;
    // SAFETY: the session is open and `adapters` is valid for writes.
    let code = unsafe { count(context, &mut adapters) };
    if code != ADL_OK {
        return Err(format!("did not list its GPUs (ADL code {code})"));
    }
    if adapters <= 0 {
        info!("the AMD driver is installed but lists no GPU");
        return Ok(Vec::new());
    }
    // SAFETY: all fields are integers, for which zero is valid.
    let blank: AdapterInfo = unsafe { std::mem::zeroed() };
    let mut infos = vec![blank; adapters as usize];
    let bytes = (infos.len() * size_of::<AdapterInfo>()) as c_int;
    // SAFETY: `infos` has room for `bytes` bytes.
    let code = unsafe { info(context, infos.as_mut_ptr(), bytes) };
    if code != ADL_OK {
        return Err(format!("did not describe its GPUs (ADL code {code})"));
    }

    // Each display output is an adapter of its own. One per physical GPU is enough.
    let mut seen = Vec::new();
    let mut gpus = Vec::new();
    let mut failure = None;
    for info in infos {
        let slot = (info.bus, info.device, info.function);
        if seen.contains(&slot) {
            continue;
        }
        let sensors = match adl.sensors(info.adapter_index) {
            Ok(sensors) => sensors,
            Err(code) => {
                debug!(adapter = info.adapter_index, code, "no sensor data");
                failure = Some(code);
                continue;
            }
        };
        seen.push(slot);
        let integrated = family.is_some_and(|family| {
            let (mut types, mut valid) = (0, 0);
            // SAFETY: the session is open and both pointers are valid for writes.
            let code = unsafe { family(context, info.adapter_index, &mut types, &mut valid) };
            code == ADL_OK && types & valid & (ADL_ASIC_INTEGRATED | ADL_ASIC_FUSION) != 0
        });
        let name = text(&info.adapter_name);
        let supported: Vec<(usize, c_int)> = sensors
            .sensors
            .iter()
            .enumerate()
            .filter(|(_, data)| data.supported != 0)
            .map(|(id, data)| (id, data.value))
            .collect();
        info!(name, integrated, ?supported, "AMD GPU sensors (id, value)");
        gpus.push(GpuFound {
            name,
            discrete: !integrated,
            gives: Gives {
                gpu_watts: !integrated && watts(&sensors).is_some(),
                gpu_celsius: gpu_celsius(&sensors).is_some(),
                chip_watts: integrated && watts(&sensors).is_some(),
                cpu_celsius: integrated && cpu_celsius(&sensors).is_some(),
            },
            source: Box::new(AmdGpu {
                adl: Rc::clone(&adl),
                adapter: info.adapter_index,
                integrated,
                power: PowerGate::default(),
                failing: false,
            }),
        });
    }
    match failure {
        Some(code) if gpus.is_empty() => Err(format!("has no sensor data (ADL code {code})")),
        _ => Ok(gpus),
    }
}

fn text(chars: &[c_char; ADL_MAX_PATH]) -> String {
    let bytes = chars.map(|c| c as u8);
    CStr::from_bytes_until_nul(&bytes)
        .map(|text| text.to_string_lossy().trim().to_owned())
        .unwrap_or_default()
}

struct AmdGpu {
    adl: Rc<Adl>,
    adapter: c_int,
    integrated: bool,
    power: PowerGate,
    failing: bool,
}

impl WholeSource for AmdGpu {
    fn poll(&mut self, whole: &mut Whole) {
        let sensors = match self.adl.sensors(self.adapter) {
            Ok(sensors) => sensors,
            Err(code) => {
                if !self.failing {
                    warn!(code, "reading the AMD GPU sensors failed");
                }
                self.failing = true;
                return;
            }
        };
        self.failing = false;
        whole.gpu_celsius = gpu_celsius(&sensors);
        whole.gpu_pct = sensors
            .get(PMLOG_INFO_ACTIVITY_GFX)
            .filter(|pct| (0.0..=100.0).contains(pct));
        let watts = watts(&sensors).and_then(|watts| self.power.check(watts));
        if self.integrated {
            whole.chip_watts = watts;
            whole.cpu_celsius = cpu_celsius(&sensors);
        } else {
            whole.gpu_watts = watts;
        }
    }
}

/// The edge of the GPU chip, as most tools show, or the nearest thing to it.
fn gpu_celsius(sensors: &PmLogDataOutput) -> Option<f64> {
    [
        PMLOG_TEMPERATURE_EDGE,
        PMLOG_TEMPERATURE_GFX,
        PMLOG_TEMPERATURE_HOTSPOT,
    ]
    .into_iter()
    .find_map(|id| sensors.get(id).and_then(plausible_celsius))
}

/// Only integrated GPUs have this one.
fn cpu_celsius(sensors: &PmLogDataOutput) -> Option<f64> {
    sensors
        .get(PMLOG_TEMPERATURE_CPU)
        .and_then(plausible_celsius)
}

/// The whole card if known, or else its chip. On an integrated GPU the chip includes the CPU, and
/// so does its "graphics power" (28 W with the GPU 2% busy and the CPU loaded), which is why that
/// one isn't used.
fn watts(sensors: &PmLogDataOutput) -> Option<f64> {
    [PMLOG_BOARD_POWER, PMLOG_ASIC_POWER]
        .into_iter()
        .find_map(|id| sensors.get(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sizes added up from the fields in AMD's headers: 9 numbers and 6 texts, and 1 number and 256
    /// pairs.
    #[test]
    fn layouts_match_the_headers() {
        assert_eq!(size_of::<AdapterInfo>(), 9 * 4 + 6 * 256);
        assert_eq!(size_of::<PmLogDataOutput>(), 4 + 256 * 8);
    }

    #[test]
    fn integrated_and_discrete_sensors() {
        let output = |values: &[(usize, c_int)]| {
            let mut sensors = [SingleSensorData::default(); ADL_PMLOG_MAX_SENSORS];
            for &(id, value) in values {
                sensors[id] = SingleSensorData {
                    supported: 1,
                    value,
                };
            }
            PmLogDataOutput { size: 0, sensors }
        };
        let integrated = output(&[(19, 2), (23, 37), (28, 75), (30, 28), (32, 93)]);
        assert_eq!(gpu_celsius(&integrated), Some(75.0));
        assert_eq!(cpu_celsius(&integrated), Some(93.0));
        assert_eq!(watts(&integrated), Some(37.0));
        let discrete = output(&[(8, 61), (23, 180), (27, 78), (73, 212)]);
        assert_eq!(gpu_celsius(&discrete), Some(61.0));
        assert_eq!(cpu_celsius(&discrete), None);
        assert_eq!(watts(&discrete), Some(212.0));
        assert_eq!(watts(&output(&[])), None);
    }
}
