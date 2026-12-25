//! Samples and frames as CSV tables that people can open and that lose nothing.
//!
//! Every value is a plain number, so there is nothing to quote. Columns are found by name, so
//! columns from a later version are ignored.

use std::fmt::Write;

use tb_core::{Frame, Sample};

use crate::Result;

struct Column<T> {
    name: &'static str,
    /// An empty cell is only allowed, and the column may only be missing, for optional values.
    required: bool,
    get: fn(&T) -> String,
    /// `None` if the text is not a valid value.
    set: fn(&mut T, &str) -> Option<()>,
}

/// Microseconds as seconds, exactly.
fn seconds(us: u64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

fn micros(text: &str) -> Option<u64> {
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    if part.len() > 6 || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let part: u64 = format!("{part:0<6}").parse().ok()?;
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(part)
}

fn finite(text: &str) -> Option<f64> {
    text.parse().ok().filter(|v: &f64| v.is_finite())
}

fn optional<T: ToString>(value: Option<T>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

macro_rules! column {
    ($name:literal, $field:ident, time) => {
        Column {
            name: $name,
            required: true,
            get: |s| seconds(s.$field),
            set: |s, text| {
                s.$field = micros(text)?;
                Some(())
            },
        }
    };
    ($name:literal, $field:ident, optional time) => {
        Column {
            name: $name,
            required: false,
            get: |s| s.$field.map(seconds).unwrap_or_default(),
            set: |s, text| {
                s.$field = Some(micros(text)?);
                Some(())
            },
        }
    };
    ($name:literal, $field:ident, count) => {
        Column {
            name: $name,
            required: true,
            get: |s| s.$field.to_string(),
            set: |s, text| {
                s.$field = text.parse().ok()?;
                Some(())
            },
        }
    };
    ($name:literal, $field:ident, optional count) => {
        Column {
            name: $name,
            required: false,
            get: |s| optional(s.$field),
            set: |s, text| {
                s.$field = Some(text.parse().ok()?);
                Some(())
            },
        }
    };
    ($name:literal, $field:ident, number) => {
        Column {
            name: $name,
            required: true,
            get: |s| s.$field.to_string(),
            set: |s, text| {
                s.$field = finite(text)?;
                Some(())
            },
        }
    };
    ($name:literal, $field:ident, optional number) => {
        Column {
            name: $name,
            required: false,
            get: |s| optional(s.$field.filter(|v| v.is_finite())),
            set: |s, text| {
                s.$field = Some(finite(text)?);
                Some(())
            },
        }
    };
}

const SAMPLES: &[Column<Sample>] = &[
    column!("Time (s)", at_us, time),
    column!("CPU time in programs (s)", cpu_user_us, time),
    column!("CPU time in the system (s)", cpu_system_us, time),
    column!("Processes", processes, count),
    column!("Unreadable processes", unreadable, count),
    column!("Memory in RAM (bytes)", resident_bytes, count),
    column!("Memory PSS (bytes)", pss_bytes, optional count),
    column!("Private memory (bytes)", private_bytes, optional count),
    column!("Read (bytes)", io_read_bytes, count),
    column!("Written (bytes)", io_write_bytes, count),
    column!("Read from disk (bytes)", disk_read_bytes, optional count),
    column!("Written to disk (bytes)", disk_write_bytes, optional count),
    column!("Context switches", context_switches, optional count),
    column!("Page faults", page_faults, optional count),
    column!("GPU use (%)", gpu_pct, optional number),
    column!("GPU memory (bytes)", gpu_memory_bytes, optional count),
    column!("GPU power (W)", gpu_watts, optional number),
    column!("GPU temperature (C)", gpu_celsius, optional number),
    column!("CPU power (W)", cpu_watts, optional number),
    column!("CPU temperature (C)", cpu_celsius, optional number),
    column!("TestIng-bench CPU time (s)", own_cpu_us, optional time),
];

const FRAMES: &[Column<Frame>] = &[
    column!("Time (s)", t, number),
    column!("Frame time (ms)", ms, number),
];

fn write<T>(columns: &[Column<T>], rows: &[T]) -> String {
    let names: Vec<_> = columns.iter().map(|c| c.name).collect();
    let mut text = names.join(",");
    text.push('\n');
    for row in rows {
        for (index, column) in columns.iter().enumerate() {
            let comma = if index > 0 { "," } else { "" };
            let _ = write!(text, "{comma}{}", (column.get)(row));
        }
        text.push('\n');
    }
    text
}

fn read<T: Clone>(columns: &[Column<T>], blank: &T, text: &str) -> Result<Vec<T>> {
    let mut lines = text.lines();
    let header = lines.next().ok_or("it is empty")?;
    let header: Vec<&str> = header
        .trim_start_matches('\u{feff}')
        .split(',')
        .map(str::trim)
        .collect();
    if let Some(missing) = columns
        .iter()
        .find(|c| c.required && !header.contains(&c.name))
    {
        return Err(format!("it has no \"{}\" column", missing.name).into());
    }
    let order: Vec<Option<&Column<T>>> = header
        .iter()
        .map(|name| columns.iter().find(|c| c.name == *name))
        .collect();
    let mut rows = Vec::new();
    for (index, line) in lines.enumerate() {
        if line.is_empty() {
            continue;
        }
        let mut row = blank.clone();
        let mut cells = 0;
        for (cell, column) in line.split(',').zip(&order) {
            cells += 1;
            let Some(column) = column else { continue };
            let cell = cell.trim();
            if cell.is_empty() && !column.required {
                continue;
            }
            (column.set)(&mut row, cell).ok_or_else(|| {
                format!("line {} has a bad value for \"{}\"", index + 2, column.name)
            })?;
        }
        if cells < order.len() {
            return Err(format!("line {} is cut short", index + 2).into());
        }
        rows.push(row);
    }
    Ok(rows)
}

pub fn write_samples(samples: &[Sample]) -> String {
    write(SAMPLES, samples)
}

pub fn read_samples(text: &str) -> Result<Vec<Sample>> {
    read(SAMPLES, &Sample::default(), text)
}

pub fn write_frames(frames: &[Frame]) -> String {
    write(FRAMES, frames)
}

pub fn read_frames(text: &str) -> Result<Vec<Frame>> {
    read(FRAMES, &Frame { t: 0.0, ms: 0.0 }, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_of_a_sample_survives() {
        // Spelled out without `..`, so a new field cannot be forgotten here or in `SAMPLES`.
        let full = Sample {
            at_us: 1_000_001,
            cpu_user_us: u64::MAX,
            cpu_system_us: 3,
            processes: 4,
            unreadable: 5,
            resident_bytes: u64::MAX - 6,
            pss_bytes: Some(7),
            private_bytes: Some(8),
            io_read_bytes: 9,
            io_write_bytes: 10,
            disk_read_bytes: Some(11),
            disk_write_bytes: Some(12),
            context_switches: Some(13),
            page_faults: Some(14),
            gpu_pct: Some(0.1 + 0.2),
            gpu_memory_bytes: Some(16),
            gpu_watts: Some(1e-300),
            gpu_celsius: Some(-18.5),
            cpu_watts: Some(19.0),
            cpu_celsius: Some(1.0 / 3.0),
            own_cpu_us: Some(21),
        };
        let samples = [Sample::default(), full];
        let text = write_samples(&samples);
        assert_eq!(read_samples(&text).unwrap(), samples);
        assert_eq!(
            read_samples(&text.replace('\n', "\r\n")).unwrap(),
            samples,
            "saved by a Windows editor"
        );
    }

    #[test]
    fn unknown_columns_are_ignored_and_bad_ones_reported() {
        let frames = read_frames("Frame time (ms),New thing,Time (s)\n8.5,x,1.25\n").unwrap();
        assert_eq!(frames, [Frame { t: 1.25, ms: 8.5 }]);

        for (text, problem) in [
            ("", "empty"),
            ("Time (s)\n1\n", "no \"Frame time (ms)\""),
            ("Time (s),Frame time (ms)\n1,2\n1\n", "line 3 is cut short"),
            (
                "Time (s),Frame time (ms)\n1,NaN\n",
                "line 2 has a bad value",
            ),
            ("Time (s),Frame time (ms)\n1,\n", "line 2 has a bad value"),
        ] {
            let error = read_frames(text).unwrap_err().to_string();
            assert!(error.contains(problem), "{error}");
        }
    }
}
