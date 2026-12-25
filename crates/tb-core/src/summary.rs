use std::time::Duration;

use crate::{Run, Sample};

/// The shortest stretch of a run that counts towards the CPU peak. CPU time advances in steps of
/// up to 16 ms, so the rate between two neighbouring samples is mostly rounding.
const PEAK_WINDOW_US: u64 = 1_000_000;

/// The headline numbers of one run, for the whole process tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub wall_time: Duration,
    pub cpu_user: Duration,
    pub cpu_system: Duration,
    /// Average number of CPUs kept busy: CPU time divided by wall time.
    pub cpus_used: f64,
    /// The same over the busiest second. `None` when the run was shorter than that.
    pub cpus_used_peak: Option<f64>,
    pub resident_peak: u64,
    /// Time-weighted.
    pub resident_average: u64,
    pub pss_peak: Option<u64>,
    pub private_peak: Option<u64>,
    pub processes_peak: u32,
    pub unreadable_peak: u32,
    /// Readings per second that were actually taken. `None` for runs under a second.
    pub sample_rate: Option<f64>,
    pub io_read: u64,
    pub io_write: u64,
    pub disk_read: Option<u64>,
    pub disk_write: Option<u64>,
    /// TestIng-bench's own use, in CPUs.
    pub own_cpus_used: f64,
}

impl Summary {
    pub fn of(run: &Run) -> Self {
        let samples = &run.samples;
        let last = samples.last().cloned().unwrap_or_default();
        Self {
            wall_time: run.wall_time,
            cpu_user: Duration::from_micros(last.cpu_user_us),
            cpu_system: Duration::from_micros(last.cpu_system_us),
            cpus_used: ratio(last.cpu_us() as f64, run.wall_time.as_micros() as f64),
            cpus_used_peak: busiest_window(samples),
            resident_peak: samples.iter().map(|s| s.resident_bytes).max().unwrap_or(0),
            resident_average: average_resident(samples),
            pss_peak: samples.iter().filter_map(|s| s.pss_bytes).max(),
            private_peak: samples.iter().filter_map(|s| s.private_bytes).max(),
            processes_peak: samples.iter().map(|s| s.processes).max().unwrap_or(0),
            unreadable_peak: samples.iter().map(|s| s.unreadable).max().unwrap_or(0),
            // The first and last samples mark the start and the end; the rest are readings.
            sample_rate: (run.wall_time >= Duration::from_secs(1))
                .then(|| samples.len().saturating_sub(2) as f64 / run.wall_time.as_secs_f64()),
            io_read: last.io_read_bytes,
            io_write: last.io_write_bytes,
            disk_read: last.disk_read_bytes,
            disk_write: last.disk_write_bytes,
            own_cpus_used: ratio(run.own_cpu_time.as_secs_f64(), run.wall_time.as_secs_f64()),
        }
    }
}

fn ratio(value: f64, by: f64) -> f64 {
    if by > 0.0 { value / by } else { 0.0 }
}

pub(crate) fn busiest_window(samples: &[Sample]) -> Option<f64> {
    let mut start = 0;
    let mut peak = None;
    for end in samples {
        // The shortest window ending here that is still long enough.
        while samples
            .get(start + 1)
            .is_some_and(|next| next.at_us + PEAK_WINDOW_US <= end.at_us)
        {
            start += 1;
        }
        let from = &samples[start];
        let span = end.at_us.saturating_sub(from.at_us);
        if span >= PEAK_WINDOW_US {
            let used = end.cpu_us().saturating_sub(from.cpu_us()) as f64 / span as f64;
            peak = Some(peak.unwrap_or(0.0_f64).max(used));
        }
    }
    peak
}

/// Each reading holds until the next one.
fn average_resident(samples: &[Sample]) -> u64 {
    let (mut weighted, mut total) = (0u128, 0u128);
    for pair in samples.windows(2) {
        let span = u128::from(pair[1].at_us.saturating_sub(pair[0].at_us));
        weighted += u128::from(pair[0].resident_bytes) * span;
        total += span;
    }
    weighted.checked_div(total).unwrap_or(0) as u64
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::{EnvSnapshot, TreeSource};

    fn sample(at_ms: u64, cpu_ms: u64, resident_bytes: u64) -> Sample {
        Sample {
            at_us: at_ms * 1000,
            cpu_user_us: cpu_ms * 1000,
            resident_bytes,
            processes: 1,
            ..Sample::default()
        }
    }

    fn run(wall_ms: u64, samples: Vec<Sample>) -> Run {
        Run {
            started_at: SystemTime::UNIX_EPOCH,
            command: vec!["x".into()],
            wall_time: Duration::from_millis(wall_ms),
            program_time: Duration::from_millis(wall_ms),
            exit_code: 0,
            source: TreeSource::Proc,
            sample_hz: 10,
            samples,
            os_peak_bytes: None,
            left_running: 0,
            own_cpu_time: Duration::from_millis(wall_ms / 100),
            env: EnvSnapshot::default(),
        }
    }

    #[test]
    fn cpu_is_time_used_over_wall_time() {
        let summary = Summary::of(&run(
            4000,
            vec![
                sample(0, 0, 0),
                sample(1000, 1000, 0),
                sample(2000, 4000, 0),
                sample(4000, 6000, 0),
            ],
        ));
        assert_eq!(summary.cpus_used, 1.5);
        assert_eq!(summary.cpus_used_peak, Some(3.0));
        assert!((summary.own_cpus_used - 0.01).abs() < 1e-9);
    }

    #[test]
    fn a_burst_between_two_samples_is_not_a_peak() {
        let mut samples: Vec<_> = (0..=10).map(|i| sample(i * 100, 0, 0)).collect();
        samples.push(sample(1001, 100, 0));
        let peak = Summary::of(&run(1001, samples)).cpus_used_peak.unwrap();
        assert!(peak < 0.11, "{peak}");
    }

    #[test]
    fn short_runs_have_no_cpu_peak() {
        let summary = Summary::of(&run(500, vec![sample(0, 0, 0), sample(500, 400, 0)]));
        assert_eq!(summary.cpus_used_peak, None);
        assert_eq!(summary.cpus_used, 0.8);
    }

    #[test]
    fn memory_average_is_weighted_by_time() {
        let summary = Summary::of(&run(
            1000,
            vec![sample(0, 0, 100), sample(900, 0, 1100), sample(1000, 0, 0)],
        ));
        assert_eq!(summary.resident_average, 200);
        assert_eq!(summary.resident_peak, 1100);
    }

    #[test]
    fn an_empty_run_is_all_zero() {
        let summary = Summary::of(&run(0, vec![]));
        assert_eq!(summary.cpus_used, 0.0);
        assert_eq!(summary.resident_average, 0);
    }
}
