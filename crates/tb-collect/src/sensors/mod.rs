//! GPU, power and temperature readings.
//!
//! Asking the driver or Windows for these numbers can take many milliseconds, so one background
//! thread asks twice a second and [`Sensors::read`] only copies the newest answer.
//!
//! - GPU use and memory are for the measured process tree. If this machine can't split them by
//!   process, they are for the whole GPU, and a note from [`Sensors::open`] says so.
//! - GPU memory counts the GPU's own memory and the system memory it uses. An integrated GPU can
//!   keep most of its data in system memory.
//! - Power and temperatures are for the whole GPU or CPU. With several GPUs, the discrete one is
//!   reported.
//! - An integrated GPU has no power reading of its own: its driver reports the whole chip. That is
//!   never shown as GPU power. It is used as CPU power if there is no better source.

#[cfg(windows)]
mod adl;
#[cfg(any(target_os = "linux", test))]
mod drm;
#[cfg(any(target_os = "linux", test))]
mod hwmon;
mod nvml;
#[cfg(any(windows, test))]
mod pdh;
#[cfg(any(target_os = "linux", test))]
mod rapl;

use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use tb_core::Sample;
use tracing::{debug, info, warn};

/// Time between two rounds of questions to the driver and the OS.
const PERIOD: Duration = Duration::from_millis(500);
/// Stop looking at the process tree when nobody has asked about it for this long.
const TREE_IDLE: Duration = Duration::from_secs(3);
/// Older answers are dropped, so a driver that hangs doesn't look like a constant reading.
const STALE: Duration = Duration::from_secs(5);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Every sensor source that works on this machine.
#[derive(Default)]
pub struct Sensors {
    worker: Option<Worker>,
    sources: Vec<String>,
}

impl Sensors {
    /// Never fails: the second value says in plain language what is unavailable and why.
    pub fn open() -> (Self, Vec<String>) {
        let shared = Arc::new(Shared::default());
        let (opened_tx, opened_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let for_thread = Arc::clone(&shared);
        let spawned = thread::Builder::new()
            .name("sensors".into())
            .spawn(move || {
                let _done: mpsc::Sender<()> = done_tx;
                let (mut sources, notes) = Sources::open();
                // So that a caller can ask for the temperature right away.
                let first = look(&mut sources, &[], &[], Instant::now());
                for_thread.lock().latest = Some(first);
                let _ = opened_tx.send((sources.names.clone(), notes));
                run(&for_thread, &mut sources);
            });
        if let Err(error) = spawned {
            warn!(%error, "could not start the sensor thread");
            let note = format!(
                "GPU, power and temperature readings are left out: their background thread could not start ({error})."
            );
            return (Self::default(), vec![note]);
        }

        let (sources, notes) = opened_rx.recv_timeout(OPEN_TIMEOUT).unwrap_or_else(|error| {
            warn!(%error, "the sensors did not open");
            let note = "GPU, power and temperature readings are missing: the graphics driver or the system did not answer. Restarting the computer may help.";
            (Vec::new(), vec![note.to_owned()])
        });
        info!(?sources, ?notes, "sensors opened");
        let worker = Worker {
            shared,
            done: done_rx,
        };
        let sensors = Self {
            worker: Some(worker),
            sources,
        };
        (sensors, notes)
    }

    /// Plain names of what is being read, for `doctor` and the logs.
    pub fn sources(&self) -> Vec<String> {
        self.sources.clone()
    }

    /// Fills in the `gpu_*`, `cpu_watts` and `cpu_celsius` fields that this machine can report.
    /// `pids` is the measured process tree. Copies the newest answer, so it takes microseconds.
    pub fn read(&mut self, pids: &[u32], sample: &mut Sample) {
        let Some(worker) = &self.worker else { return };
        let mut state = worker.shared.lock();
        let now = Instant::now();
        state.tree_wanted = Some(now);
        if state.pids != pids {
            let new_tree = !pids.is_empty() && !overlaps(&state.pids, pids);
            state.pids.clear();
            state.pids.extend_from_slice(pids);
            if new_tree {
                // Busy time is a difference between two looks, so take the first one right away.
                worker.shared.wake.notify_all();
            }
        }

        let Some(latest) = state.latest.as_ref().filter(|latest| latest.is_fresh(now)) else {
            return;
        };
        let whole = &latest.whole;
        sample.gpu_watts = whole.gpu_watts;
        sample.gpu_celsius = whole.gpu_celsius;
        sample.cpu_watts = whole.cpu_watts;
        sample.cpu_celsius = whole.cpu_celsius;
        match &latest.tree {
            TreeAnswer::Unsupported => {
                sample.gpu_pct = whole.gpu_pct;
                sample.gpu_memory_bytes = whole.gpu_memory_bytes;
            }
            TreeAnswer::Known { pids: known, usage } if overlaps(known, pids) => {
                sample.gpu_pct = usage.busy_pct;
                sample.gpu_memory_bytes = usage.memory_bytes;
            }
            // About an earlier process tree, or nothing yet.
            TreeAnswer::Known { .. } => {}
        }
    }

    /// Current CPU temperature, for the cooldown between runs.
    pub fn cpu_celsius(&mut self) -> Option<f64> {
        let state = self.worker.as_ref()?.shared.lock();
        let latest = state.latest.as_ref()?;
        latest
            .is_fresh(Instant::now())
            .then_some(latest.whole.cpu_celsius)?
    }
}

fn overlaps(a: &[u32], b: &[u32]) -> bool {
    a.iter().any(|pid| b.contains(pid))
}

struct Worker {
    shared: Arc<Shared>,
    /// Closes when the thread has ended.
    done: mpsc::Receiver<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
        // Not a join: a driver that hangs must not freeze the whole program.
        let _ = self.done.recv_timeout(Duration::from_secs(1));
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
struct State {
    pids: Vec<u32>,
    tree_wanted: Option<Instant>,
    latest: Option<Latest>,
    stop: bool,
}

struct Latest {
    at: Instant,
    whole: Whole,
    tree: TreeAnswer,
}

impl Latest {
    fn is_fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < STALE
    }
}

enum TreeAnswer {
    /// This machine can't split GPU use by process.
    Unsupported,
    Known {
        pids: Vec<u32>,
        usage: TreeUsage,
    },
}

/// GPU use of a process tree.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct TreeUsage {
    /// The busiest engine, 0-100, as Task Manager shows it.
    busy_pct: Option<f64>,
    memory_bytes: Option<u64>,
}

/// Readings that cover the whole machine.
#[derive(Debug, Clone, Default, PartialEq)]
struct Whole {
    gpu_pct: Option<f64>,
    gpu_memory_bytes: Option<u64>,
    gpu_watts: Option<f64>,
    gpu_celsius: Option<f64>,
    cpu_watts: Option<f64>,
    cpu_celsius: Option<f64>,
    /// CPU and integrated GPU together, from the graphics driver.
    chip_watts: Option<f64>,
}

/// Something that reports numbers for the whole machine. Sources are asked in order, and each one
/// only fills in what the earlier ones left empty.
trait WholeSource {
    fn poll(&mut self, whole: &mut Whole);
}

/// Something that can tell how much of the GPU a set of processes uses.
trait TreeSource {
    fn poll(&mut self, pids: &[u32]) -> TreeUsage;
    /// Forget the previous look, because the next one is about other processes or much later.
    fn reset(&mut self);
}

/// A GPU whose driver reports power, temperature or use.
struct GpuFound {
    name: String,
    discrete: bool,
    gives: Gives,
    source: Box<dyn WholeSource>,
}

/// Which readings worked when a source was opened.
#[derive(Debug, Clone, Copy, Default)]
struct Gives {
    gpu_watts: bool,
    gpu_celsius: bool,
    chip_watts: bool,
    cpu_celsius: bool,
}

/// An integrated GPU that isn't the one being reported, but knows about the CPU it is part of.
struct CpuPart(Box<dyn WholeSource>);

impl WholeSource for CpuPart {
    fn poll(&mut self, whole: &mut Whole) {
        let mut all = Whole::default();
        self.0.poll(&mut all);
        whole.cpu_celsius = whole.cpu_celsius.or(all.cpu_celsius);
        whole.chip_watts = whole.chip_watts.or(all.chip_watts);
    }
}

#[derive(Default)]
struct Sources {
    tree: Option<Box<dyn TreeSource>>,
    whole: Vec<Box<dyn WholeSource>>,
    names: Vec<String>,
}

impl Sources {
    fn open() -> (Self, Vec<String>) {
        let mut sources = Self::default();
        let mut notes = Vec::new();
        open_platform(&mut sources, &mut notes);
        (sources, notes)
    }

    fn name(&mut self, name: impl Into<String>) {
        self.names.push(name.into());
    }

    /// Reports the first discrete GPU, or else the first one of any kind. Returns what the GPU
    /// drivers know about the CPU.
    fn use_gpus(&mut self, mut gpus: Vec<GpuFound>, notes: &mut Vec<String>) -> Gives {
        if gpus.is_empty() {
            return Gives::default();
        }
        let best = gpus.iter().position(|gpu| gpu.discrete).unwrap_or(0);
        let gpu = gpus.remove(best);
        if !gpus.is_empty() {
            let others: Vec<&str> = gpus.iter().map(|gpu| gpu.name.as_str()).collect();
            notes.push(format!(
                "This computer has more than one GPU. GPU power and temperature are for {}, not for {}.",
                gpu.name,
                others.join(" or ")
            ));
        }
        let what = match (gpu.gives.gpu_watts, gpu.gives.gpu_celsius) {
            (true, true) => "GPU power and temperature",
            (true, false) => "GPU power",
            (false, true) => "GPU temperature",
            (false, false) => "GPU",
        };
        self.name(format!("{what}: {}", gpu.name));
        if gpu.gives.chip_watts {
            notes.push(
                "There is no separate GPU power: the integrated GPU shares one chip and one power reading with the CPU. CPU power covers both."
                    .into(),
            );
        }
        let mut cpu = gpu.gives;
        self.whole.push(gpu.source);
        for other in gpus {
            if other.gives.cpu_celsius || other.gives.chip_watts {
                cpu.cpu_celsius |= other.gives.cpu_celsius;
                cpu.chip_watts |= other.gives.chip_watts;
                self.whole.push(Box::new(CpuPart(other.source)));
            }
        }
        cpu
    }
}

const CHIP_POWER: &str = "CPU power: graphics driver (CPU and integrated GPU together)";

#[cfg(windows)]
fn open_platform(sources: &mut Sources, notes: &mut Vec<String>) {
    match pdh::GpuProcesses::open() {
        Ok(source) => {
            sources.tree = Some(Box::new(source));
            sources.name("GPU use and memory of the tested program: Windows GPU counters");
        }
        Err(error) => {
            warn!(%error, "no per-process GPU counters");
            notes.push(format!(
                "Windows did not give GPU use per program ({error}), so GPU use covers everything that is running, not only the tested program."
            ));
        }
    }

    let notes_before = notes.len();
    let mut gpus = nvml::open(notes);
    gpus.extend(adl::open(notes));
    if gpus.is_empty() && notes.len() == notes_before {
        notes.push(
            "GPU power and temperature are left out: no AMD or NVIDIA graphics driver was found. Intel GPUs don't report them here yet."
                .into(),
        );
    }
    let cpu = sources.use_gpus(gpus, notes);

    // Mixing two temperature sources would show jumps that never happened, so only one is opened.
    let machine = pdh::Machine::open(!cpu.cpu_celsius);
    if machine.has_power() {
        sources.name("CPU power: Windows energy meter (whole CPU chip)");
    } else if cpu.chip_watts {
        sources.name(CHIP_POWER);
    } else {
        notes.push(
            "CPU power is left out: this computer doesn't share it with Windows, and reading it another way would need a driver."
                .into(),
        );
    }
    if cpu.cpu_celsius {
        sources.name("CPU temperature: sensor inside the CPU, through the AMD driver");
    } else if machine.has_temperature() {
        sources.name("CPU temperature: hottest Windows thermal zone");
        notes.push(
            "CPU temperature comes from the computer's thermal zones, not from inside the CPU. It follows the CPU but can differ from other tools by several degrees."
                .into(),
        );
    } else {
        notes.push(
            "CPU temperature is left out: this computer doesn't share it with Windows.".into(),
        );
    }
    sources.whole.push(Box::new(machine));
}

#[cfg(target_os = "linux")]
fn open_platform(sources: &mut Sources, notes: &mut Vec<String>) {
    use std::path::Path;

    let sys = Path::new("/sys");
    let notes_before = notes.len();
    let mut gpus = nvml::open(notes);
    // NVIDIA's driver doesn't take part in the kernel's per-process numbers.
    if !gpus.is_empty() {
        notes.push(
            "GPU use and memory cover everything that is running, not only the tested program: the NVIDIA driver doesn't split them by program here."
                .into(),
        );
    } else if Path::new("/dev/dri").is_dir() {
        sources.tree = Some(Box::<drm::DrmClients>::default());
        sources.name("GPU use and memory of the tested program: kernel graphics counters (fdinfo)");
    }
    gpus.extend(hwmon::amd_gpus(sys));
    if gpus.is_empty() && notes.len() == notes_before {
        notes.push(
            "GPU power and temperature are left out: no AMD or NVIDIA graphics driver that reports them was found."
                .into(),
        );
    }
    let cpu = sources.use_gpus(gpus, notes);

    match rapl::Rapl::open(&sys.join("class/powercap")) {
        Ok(rapl) => {
            sources.name("CPU power: RAPL energy counters (whole CPU chip)");
            sources.whole.push(Box::new(rapl));
        }
        Err(problem) => {
            debug!(?problem, "no RAPL");
            if cpu.chip_watts {
                sources.name(CHIP_POWER);
            } else {
                notes.push(
                    match problem {
                        rapl::Unavailable::NotAllowed => {
                            "CPU power is left out: Linux only lets the administrator read it. To allow it until the next restart, run: sudo chmod a+r /sys/class/powercap/*/energy_uj"
                        }
                        rapl::Unavailable::NotFound => {
                            "CPU power is left out: this computer has no CPU energy counter that Linux can read."
                        }
                    }
                    .into(),
                );
            }
        }
    }
    match hwmon::CpuTemperature::open(sys) {
        Some(sensor) => {
            sources.name(format!("CPU temperature: {}", sensor.name));
            sources.whole.push(Box::new(sensor));
        }
        None => notes.push(
            "CPU temperature is left out: no CPU sensor was found (looked for k10temp, zenpower and coretemp)."
                .into(),
        ),
    }
}

fn run(shared: &Shared, sources: &mut Sources) {
    let mut previous: Vec<u32> = Vec::new();
    let mut state = shared.lock();
    while !state.stop {
        let started = Instant::now();
        let wanted = state
            .tree_wanted
            .is_some_and(|at| started.saturating_duration_since(at) < TREE_IDLE);
        let pids = if wanted {
            state.pids.clone()
        } else {
            Vec::new()
        };
        drop(state);

        let latest = look(sources, &previous, &pids, started);
        previous = pids;

        state = shared.lock();
        state.latest = Some(latest);
        // Woken early for a new process tree, or to stop.
        let left = PERIOD.saturating_sub(started.elapsed());
        if !state.stop && !is_new_tree(&state, &previous) {
            state = shared
                .wake
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Whether a tree was asked for that the last look knew nothing about.
fn is_new_tree(state: &State, previous: &[u32]) -> bool {
    !state.pids.is_empty()
        && state.tree_wanted.is_some_and(|at| at.elapsed() < TREE_IDLE)
        && !overlaps(&state.pids, previous)
}

fn look(sources: &mut Sources, previous: &[u32], pids: &[u32], at: Instant) -> Latest {
    let mut whole = Whole::default();
    for source in &mut sources.whole {
        source.poll(&mut whole);
    }
    whole.cpu_watts = whole.cpu_watts.or(whole.chip_watts);
    let whole_took = at.elapsed();
    let tree = match &mut sources.tree {
        None => TreeAnswer::Unsupported,
        Some(source) => {
            if !overlaps(previous, pids) {
                source.reset();
            }
            let usage = if pids.is_empty() {
                TreeUsage::default()
            } else {
                source.poll(pids)
            };
            TreeAnswer::Known {
                pids: pids.to_vec(),
                usage,
            }
        }
    };
    debug!(?whole_took, took = ?at.elapsed(), ?whole, pids = pids.len(), "sensors read");
    Latest { at, whole, tree }
}

/// A temperature a working sensor could report. Dead ones tend to give 0 or something huge.
fn plausible_celsius(value: f64) -> Option<f64> {
    (value > 0.0 && value < 150.0).then_some(value)
}

/// Remembers whether a power sensor ever showed anything. One that is stuck at 0 W is not working;
/// one that worked before may really read 0 for a moment.
#[derive(Debug, Default)]
struct PowerGate {
    seen: bool,
}

impl PowerGate {
    fn check(&mut self, watts: f64) -> Option<f64> {
        if !(0.0..2000.0).contains(&watts) {
            return None;
        }
        self.seen |= watts > 0.0;
        self.seen.then_some(watts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absurd_values_are_not_readings() {
        assert_eq!(plausible_celsius(75.0), Some(75.0));
        for value in [0.0, -273.15, 150.0, 6280.0, f64::NAN] {
            assert_eq!(plausible_celsius(value), None, "{value}");
        }
        let mut gate = PowerGate::default();
        assert_eq!(gate.check(0.0), None);
        assert_eq!(gate.check(12.0), Some(12.0));
        assert_eq!(gate.check(0.0), Some(0.0));
        assert_eq!(gate.check(-1.0), None);
        assert_eq!(gate.check(4e9), None);
    }

    struct FakeTree {
        looks: u32,
    }

    /// Like the real ones: the first look after a reset has no busy time yet.
    impl TreeSource for FakeTree {
        fn poll(&mut self, pids: &[u32]) -> TreeUsage {
            self.looks += 1;
            TreeUsage {
                busy_pct: (self.looks > 1).then_some(50.0),
                memory_bytes: Some(pids.len() as u64),
            }
        }
        fn reset(&mut self) {
            self.looks = 0;
        }
    }

    struct FakeWhole;

    impl WholeSource for FakeWhole {
        fn poll(&mut self, whole: &mut Whole) {
            whole.gpu_pct = Some(99.0);
            whole.chip_watts = Some(30.0);
            whole.cpu_celsius = Some(60.0);
        }
    }

    fn sensors_after(look: Latest) -> Sensors {
        let shared = Shared::default();
        shared.lock().latest = Some(look);
        Sensors {
            worker: Some(Worker {
                shared: Arc::new(shared),
                done: mpsc::channel().1,
            }),
            sources: Vec::new(),
        }
    }

    fn read(sensors: &mut Sensors, pids: &[u32]) -> Sample {
        let mut sample = Sample::default();
        sensors.read(pids, &mut sample);
        sample
    }

    #[test]
    fn an_answer_about_another_tree_is_not_used() {
        let mut sources = Sources {
            tree: Some(Box::new(FakeTree { looks: 0 })),
            whole: vec![Box::new(FakeWhole)],
            names: Vec::new(),
        };
        let now = Instant::now();
        look(&mut sources, &[], &[1, 2], now);
        let second = look(&mut sources, &[1, 2], &[2, 3], now);
        let mut sensors = sensors_after(second);
        let sample = read(&mut sensors, &[3, 4]);
        assert_eq!(sample.gpu_pct, Some(50.0));
        assert_eq!(sample.gpu_memory_bytes, Some(2));
        assert_eq!(sample.cpu_watts, Some(30.0));
        assert_eq!(sample.gpu_watts, None);

        let sample = read(&mut sensors, &[9]);
        assert_eq!((sample.gpu_pct, sample.gpu_memory_bytes), (None, None));
        assert_eq!(sample.cpu_celsius, Some(60.0));
        assert_eq!(sensors.cpu_celsius(), Some(60.0));

        // A tree that shares nothing with the last one starts from scratch.
        let TreeAnswer::Known { usage, .. } = look(&mut sources, &[2, 3], &[9], now).tree else {
            panic!("the tree source was not asked");
        };
        assert_eq!(usage.busy_pct, None);
    }

    #[test]
    fn the_whole_gpu_stands_in_where_processes_cannot_be_split() {
        let mut sources = Sources {
            whole: vec![Box::new(FakeWhole)],
            ..Sources::default()
        };
        let latest = look(&mut sources, &[], &[1], Instant::now());
        assert_eq!(read(&mut sensors_after(latest), &[1]).gpu_pct, Some(99.0));
    }

    #[test]
    fn old_answers_expire() {
        let Some(at) = Instant::now().checked_sub(STALE) else {
            return;
        };
        let latest = Latest {
            at,
            whole: Whole {
                cpu_celsius: Some(60.0),
                ..Whole::default()
            },
            tree: TreeAnswer::Unsupported,
        };
        let mut sensors = sensors_after(latest);
        assert_eq!(sensors.cpu_celsius(), None);
        assert_eq!(read(&mut sensors, &[1]), Sample::default());
    }

    /// Runs on whatever the machine has, which can be nothing at all.
    #[test]
    fn opens_reads_and_closes_anywhere() {
        fn is_send<T: Send>(_: &T) {}
        let (mut sensors, notes) = Sensors::open();
        is_send(&sensors);
        if sensors.sources().iter().any(|s| s.starts_with("CPU temp")) {
            assert!(sensors.cpu_celsius().is_some());
        }
        assert!(!sensors.sources().is_empty() || !notes.is_empty());
        let pids = [std::process::id()];
        for _ in 0..4 {
            let sample = read(&mut sensors, &pids);
            assert!(
                sample
                    .gpu_pct
                    .is_none_or(|pct| (0.0..=100.0).contains(&pct))
            );
            assert!(sample.cpu_celsius.is_none_or(|c| (0.0..150.0).contains(&c)));
            thread::sleep(Duration::from_millis(200));
        }
        let started = Instant::now();
        drop(sensors);
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
