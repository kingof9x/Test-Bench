//! Per-process CPU shares, worked out from two readings.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use super::ProcessUse;

/// One live process, as the OS describes it.
pub struct Reading {
    pub pid: u32,
    /// Tells this process apart from an earlier one with the same PID.
    pub start: u64,
    pub name: String,
    /// CPU time it has used itself since it started, without its children.
    pub cpu: Duration,
    pub age: Duration,
    pub resident_bytes: u64,
}

struct Seen {
    start: u64,
    name: String,
    cpu: Duration,
}

#[derive(Default)]
pub struct UseMeter {
    last: Option<Instant>,
    seen: HashMap<u32, Seen>,
}

impl UseMeter {
    /// The name found last time, if this is the same process.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub fn known_name(&self, pid: u32, start: u64) -> Option<String> {
        let seen = self.seen.get(&pid).filter(|seen| seen.start == start)?;
        Some(seen.name.clone())
    }

    /// Busiest first.
    pub fn update(
        &mut self,
        now: Instant,
        logical_cpus: usize,
        readings: Vec<Reading>,
    ) -> Vec<ProcessUse> {
        let interval = self.last.map(|last| now.saturating_duration_since(last));
        self.last = Some(now);
        let earlier = std::mem::take(&mut self.seen);

        let mut table = Vec::with_capacity(readings.len());
        for reading in readings {
            let same = earlier
                .get(&reading.pid)
                .filter(|seen| seen.start == reading.start);
            let (used, over) = match (same, interval) {
                (Some(seen), Some(interval)) => (reading.cpu.saturating_sub(seen.cpu), interval),
                // New since the last reading, or this is the first one: its whole life so far.
                (_, interval) => (reading.cpu, reading.age.max(interval.unwrap_or_default())),
            };
            let cpus = used.as_secs_f64() / over.as_secs_f64().max(1e-3);
            table.push(ProcessUse {
                pid: reading.pid,
                name: reading.name.clone(),
                cpu_pct: (100.0 * cpus / logical_cpus.max(1) as f64).clamp(0.0, 100.0),
                resident_bytes: reading.resident_bytes,
            });
            self.seen.insert(
                reading.pid,
                Seen {
                    start: reading.start,
                    name: reading.name,
                    cpu: reading.cpu,
                },
            );
        }
        table.sort_by(|a, b| {
            b.cpu_pct
                .total_cmp(&a.cpu_pct)
                .then(b.resident_bytes.cmp(&a.resident_bytes))
                .then(a.pid.cmp(&b.pid))
        });
        table
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(pid: u32, start: u64, cpu_ms: u64, age_ms: u64) -> Reading {
        Reading {
            pid,
            start,
            name: format!("p{pid}"),
            cpu: Duration::from_millis(cpu_ms),
            age: Duration::from_millis(age_ms),
            resident_bytes: 0,
        }
    }

    #[test]
    fn shares_are_since_the_previous_reading() {
        let mut meter = UseMeter::default();
        let start = Instant::now();
        // First reading: since the process started. 1 of 4 CPUs is 25%.
        let table = meter.update(
            start,
            4,
            vec![reading(1, 7, 100, 1000), reading(2, 7, 1000, 1000)],
        );
        assert_eq!((table[0].pid, table[0].cpu_pct), (2, 25.0));
        assert_eq!((table[1].pid, table[1].cpu_pct), (1, 2.5));

        let later = start + Duration::from_millis(500);
        let table = meter.update(
            later,
            4,
            vec![
                reading(1, 7, 600, 1500),
                // PID 2 was used again by a new process.
                reading(2, 8, 50, 100),
            ],
        );
        assert_eq!((table[0].pid, table[0].cpu_pct), (1, 25.0));
        assert_eq!((table[1].pid, table[1].cpu_pct), (2, 2.5));
        assert_eq!(meter.known_name(2, 8).as_deref(), Some("p2"));
        assert_eq!(meter.known_name(2, 7), None);
    }

    #[test]
    fn odd_input_stays_in_range() {
        let table = UseMeter::default().update(Instant::now(), 0, vec![reading(1, 0, 500, 0)]);
        assert_eq!(table[0].cpu_pct, 100.0);
    }
}
