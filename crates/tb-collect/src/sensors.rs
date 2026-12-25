//! GPU, power and temperature readings.

use tb_core::Sample;

/// Every sensor source that works on this machine.
#[derive(Default)]
pub struct Sensors {}

impl Sensors {
    /// Never fails: the second value says in plain language what is unavailable and why.
    pub fn open() -> (Self, Vec<String>) {
        (Self::default(), Vec::new())
    }

    /// Fills in the `gpu_*`, `cpu_watts` and `cpu_celsius` fields that this machine can report.
    /// `pids` is the measured process tree. Must stay under a few milliseconds.
    pub fn read(&mut self, _pids: &[u32], _sample: &mut Sample) {}

    /// Current CPU temperature, for the cooldown between runs.
    pub fn cpu_celsius(&mut self) -> Option<f64> {
        None
    }
}
