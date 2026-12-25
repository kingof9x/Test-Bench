//! Windows performance counters: GPU use per process, CPU package power and thermal zones.
//! None of them needs administrator rights.

use std::collections::HashMap;

/// Splits "pid_1234_luid_0x0_0xC0F7_phys_0_eng_3_engtype_3D" into the process and the engine.
fn parse_gpu_instance(name: &str) -> Option<(u32, &str)> {
    let (pid, engine) = name.strip_prefix("pid_")?.split_once('_')?;
    // Windows numbers instances that would otherwise share a name: "...3D#1".
    let engine = engine.split_once('#').map_or(engine, |(engine, _)| engine);
    Some((pid.parse().ok()?, engine))
}

/// Adds up each engine's use over all processes and takes the busiest engine, as Task Manager does.
/// A tree with no engine in the list is not using the GPU.
fn busiest_engine<'a>(rows: impl Iterator<Item = (&'a str, f64)>) -> f64 {
    let mut engines: HashMap<&str, f64> = HashMap::new();
    for (engine, pct) in rows {
        *engines.entry(engine).or_default() += pct;
    }
    engines.into_values().fold(0.0, f64::max).clamp(0.0, 100.0)
}

/// The hottest zone that isn't obviously broken, from kelvin. A PC reports several (CPU, board,
/// battery, storage) with names that say nothing, and under load the CPU is the hottest.
fn hottest_zone(kelvin: impl Iterator<Item = f64>) -> Option<f64> {
    kelvin
        .filter_map(|kelvin| super::plausible_celsius(kelvin - 273.15))
        .reduce(f64::max)
}

/// "RAPL_Package0_PKG": everything on the CPU chip, which includes integrated graphics. The other
/// meters are parts of it or the same thing measured elsewhere.
fn is_package_meter(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.strip_prefix("rapl_package")
        .and_then(|rest| rest.strip_suffix("_pkg"))
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(windows)]
pub(super) use os::{GpuProcesses, Machine};

#[cfg(windows)]
mod os {
    use std::{fmt, mem::size_of};

    use tracing::{debug, warn};
    use windows::{
        Win32::System::Performance::{
            PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W,
            PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW,
            PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
        },
        core::{HSTRING, PCWSTR},
    };

    use super::super::{PowerGate, TreeSource, TreeUsage, Whole, WholeSource};
    use super::*;

    /// A PDH error code.
    #[derive(Debug, Clone, Copy)]
    pub struct PdhError(u32);

    impl fmt::Display for PdhError {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
            write!(f, "Windows performance counter error 0x{:08X}", self.0)
        }
    }

    fn check(status: u32) -> Result<(), PdhError> {
        if status == 0 {
            Ok(())
        } else {
            Err(PdhError(status))
        }
    }

    /// Counters that are collected together.
    struct Query {
        handle: PDH_HQUERY,
        /// `u64`s, because the items PDH writes here hold pointers and doubles.
        buffer: Vec<u64>,
        name: String,
    }

    impl Query {
        fn open() -> Result<Self, PdhError> {
            let mut handle = PDH_HQUERY::default();
            // SAFETY: `handle` is valid for writes, and a null data source means live counters.
            check(unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut handle) })?;
            Ok(Self {
                handle,
                buffer: Vec::new(),
                name: String::new(),
            })
        }

        /// `path` is in English whatever the language of Windows is. A `*` instance is looked up
        /// again at each collection, so it covers processes that start later.
        fn add(&self, path: &str) -> Result<PDH_HCOUNTER, PdhError> {
            let mut counter = PDH_HCOUNTER::default();
            // SAFETY: the query is open, and both pointers are valid for the call.
            let status = unsafe {
                PdhAddEnglishCounterW(self.handle, &HSTRING::from(path), 0, &mut counter)
            };
            check(status).inspect_err(|error| debug!(path, %error, "counter not available"))?;
            Ok(counter)
        }

        fn collect(&self) -> Result<(), PdhError> {
            // SAFETY: the query is open.
            check(unsafe { PdhCollectQueryData(self.handle) })
        }

        /// Calls `row` with the name and value of each instance that has a value.
        fn each(
            &mut self,
            counter: PDH_HCOUNTER,
            mut row: impl FnMut(&str, f64),
        ) -> Result<(), PdhError> {
            let mut count = 0;
            loop {
                let mut bytes = u32::try_from(self.buffer.len() * size_of::<u64>()).unwrap_or(0);
                let items = (bytes > 0).then(|| self.buffer.as_mut_ptr().cast());
                // SAFETY: `items` points to `bytes` writable bytes aligned for the item type, or
                // is absent with a size of 0, which asks for the size.
                let status = unsafe {
                    PdhGetFormattedCounterArrayW(
                        counter,
                        PDH_FMT_DOUBLE,
                        &mut bytes,
                        &mut count,
                        items,
                    )
                };
                if status != PDH_MORE_DATA {
                    check(status)?;
                    break;
                }
                // Room to spare, so that a few new processes don't mean asking twice again.
                let needed = (bytes as usize).div_ceil(size_of::<u64>());
                self.buffer
                    .resize(needed.max(self.buffer.len()) * 5 / 4 + 64, 0);
            }
            if self.buffer.is_empty() {
                return Ok(());
            }
            // SAFETY: the successful call wrote `count` items to the start of the buffer.
            let items = unsafe {
                std::slice::from_raw_parts(
                    self.buffer.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
                    count as usize,
                )
            };
            for item in items {
                if !matches!(
                    item.FmtValue.CStatus,
                    PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                ) || item.szName.is_null()
                {
                    continue;
                }
                self.name.clear();
                // SAFETY: PDH points `szName` at a null-terminated string inside the buffer.
                let name = unsafe { item.szName.as_wide() };
                self.name.extend(
                    char::decode_utf16(name.iter().copied())
                        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)),
                );
                // SAFETY: the value was asked for as a double.
                row(&self.name, unsafe { item.FmtValue.Anonymous.doubleValue });
            }
            Ok(())
        }
    }

    impl Drop for Query {
        fn drop(&mut self) {
            // SAFETY: the query is open and not used again. This also frees its counters.
            unsafe { PdhCloseQuery(self.handle) };
        }
    }

    /// GPU use and memory per process.
    pub struct GpuProcesses {
        query: Query,
        busy: PDH_HCOUNTER,
        memory: Vec<PDH_HCOUNTER>,
        /// Use is measured between two collections.
        primed: bool,
        failing: bool,
    }

    impl GpuProcesses {
        pub fn open() -> Result<Self, PdhError> {
            let query = Query::open()?;
            let busy = query.add(r"\GPU Engine(*)\Utilization Percentage")?;
            // "Local" is the GPU's own memory and "Non Local" the system memory it uses. The more
            // familiar "Dedicated Usage" is far too high for programs that show other programs'
            // pictures: 27 GB for the desktop on a PC whose GPU held 4 GB in total, while the
            // local numbers of all programs added up to that total.
            let memory = ["Local Usage", "Non Local Usage"]
                .iter()
                .filter_map(|name| query.add(&format!(r"\GPU Process Memory(*)\{name}")).ok())
                .collect();
            Ok(Self {
                query,
                busy,
                memory,
                primed: false,
                failing: false,
            })
        }

        fn usage(&mut self, pids: &[u32]) -> Result<TreeUsage, PdhError> {
            self.query.collect()?;
            let mut usage = TreeUsage::default();
            if self.primed {
                let mut rows = Vec::new();
                self.query.each(self.busy, |name, pct| {
                    if let Some((pid, engine)) = parse_gpu_instance(name)
                        && pids.contains(&pid)
                    {
                        rows.push((engine.to_owned(), pct));
                    }
                })?;
                usage.busy_pct = Some(busiest_engine(
                    rows.iter().map(|(engine, pct)| (engine.as_str(), *pct)),
                ));
            }
            self.primed = true;

            let mut bytes = 0.0;
            for &counter in &self.memory {
                self.query.each(counter, |name, value| {
                    if parse_gpu_instance(name).is_some_and(|(pid, _)| pids.contains(&pid)) {
                        bytes += value;
                    }
                })?;
            }
            usage.memory_bytes = (!self.memory.is_empty()).then_some(bytes as u64);
            Ok(usage)
        }
    }

    impl TreeSource for GpuProcesses {
        fn poll(&mut self, pids: &[u32]) -> TreeUsage {
            let result = self.usage(pids);
            if let Err(error) = &result
                && !self.failing
            {
                warn!(%error, "reading GPU use per process failed");
            }
            self.failing = result.is_err();
            result.unwrap_or_default()
        }

        fn reset(&mut self) {
            self.primed = false;
        }
    }

    /// CPU package power and thermal zones.
    pub struct Machine {
        power: Option<(Query, PDH_HCOUNTER)>,
        power_gate: PowerGate,
        zones: Option<Zones>,
    }

    struct Zones {
        query: Query,
        counter: PDH_HCOUNTER,
        per_kelvin: f64,
    }

    impl Zones {
        fn open() -> Option<Self> {
            [("High Precision Temperature", 10.0), ("Temperature", 1.0)]
                .into_iter()
                .find_map(|(name, per_kelvin)| {
                    let query = Query::open().ok()?;
                    let counter = query
                        .add(&format!(r"\Thermal Zone Information(*)\{name}"))
                        .ok()?;
                    let mut zones = Self {
                        query,
                        counter,
                        per_kelvin,
                    };
                    zones.celsius(true).map(|_| zones)
                })
        }

        fn celsius(&mut self, log: bool) -> Option<f64> {
            self.query.collect().ok()?;
            let mut kelvin = Vec::new();
            let per_kelvin = self.per_kelvin;
            self.query
                .each(self.counter, |name, value| {
                    if log {
                        debug!(zone = name, kelvin = value / per_kelvin, "thermal zone");
                    }
                    kelvin.push(value / per_kelvin);
                })
                .ok()?;
            hottest_zone(kelvin.into_iter())
        }
    }

    impl Machine {
        /// `temperature`: whether the thermal zones are wanted.
        pub fn open(temperature: bool) -> Self {
            Self {
                power: open_power(),
                power_gate: PowerGate::default(),
                zones: temperature.then(Zones::open).flatten(),
            }
        }

        pub fn has_power(&self) -> bool {
            self.power.is_some()
        }

        pub fn has_temperature(&self) -> bool {
            self.zones.is_some()
        }

        fn watts(&mut self) -> Option<f64> {
            let (query, counter) = self.power.as_mut()?;
            query.collect().ok()?;
            let mut milliwatts = None;
            query
                .each(*counter, |name, value| {
                    if is_package_meter(name) {
                        *milliwatts.get_or_insert(0.0) += value;
                    }
                })
                .ok()?;
            self.power_gate.check(milliwatts? / 1000.0)
        }
    }

    /// Only if there is a meter for the CPU package: some PCs have the counter with other meters.
    fn open_power() -> Option<(Query, PDH_HCOUNTER)> {
        let mut query = Query::open().ok()?;
        // A plain number, so that one collection is enough to see the names.
        let energy = query.add(r"\Energy Meter(*)\Time").ok()?;
        let power = query.add(r"\Energy Meter(*)\Power").ok()?;
        query.collect().ok()?;
        let mut found = false;
        let listed = query.each(energy, |name, _| {
            debug!(meter = name, "energy meter");
            found |= is_package_meter(name);
        });
        if let Err(error) = listed {
            debug!(%error, "energy meters could not be listed");
        }
        found.then_some((query, power))
    }

    impl WholeSource for Machine {
        fn poll(&mut self, whole: &mut Whole) {
            if whole.cpu_watts.is_none() {
                whole.cpu_watts = self.watts();
            }
            if whole.cpu_celsius.is_none() {
                whole.cpu_celsius = self.zones.as_mut().and_then(|zones| zones.celsius(false));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENGINE_3D: &str = "luid_0x00000000_0x0000C0F7_phys_0_eng_0_engtype_3D";
    const ENGINE_COPY: &str = "luid_0x00000000_0x0000C0F7_phys_0_eng_3_engtype_Copy";

    #[test]
    fn gpu_instances_name_a_process_and_an_engine() {
        let name = format!("pid_1234_{ENGINE_3D}");
        assert_eq!(parse_gpu_instance(&name), Some((1234, ENGINE_3D)));
        assert_eq!(
            parse_gpu_instance(&format!("{name}#1")),
            Some((1234, ENGINE_3D))
        );
        assert_eq!(parse_gpu_instance("_Total"), None);
        assert_eq!(parse_gpu_instance("pid_x_luid"), None);
    }

    #[test]
    fn use_is_summed_per_engine_and_the_busiest_counts() {
        let rows = [(ENGINE_3D, 30.0), (ENGINE_COPY, 45.0), (ENGINE_3D, 25.0)];
        assert_eq!(busiest_engine(rows.into_iter()), 55.0);
        assert_eq!(
            busiest_engine([(ENGINE_3D, 70.0), (ENGINE_3D, 60.0)].into_iter()),
            100.0
        );
        assert_eq!(busiest_engine(std::iter::empty()), 0.0);
    }

    #[test]
    fn hottest_plausible_zone_wins() {
        let celsius = hottest_zone([318.0, 0.0, 330.15, 6553.5].into_iter()).unwrap();
        assert!((celsius - 57.0).abs() < 1e-9);
        assert_eq!(hottest_zone([0.0, 6553.5].into_iter()), None);
    }

    #[test]
    fn only_whole_packages_count_as_cpu_power() {
        assert!(is_package_meter("RAPL_Package0_PKG"));
        assert!(is_package_meter("rapl_package12_pkg"));
        for other in [
            "RAPL_Package0_Core0_CORE",
            "RAPL_Package0_DRAM",
            "APU Power",
            "_Total",
        ] {
            assert!(!is_package_meter(other), "{other}");
        }
    }
}
