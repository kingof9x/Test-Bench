//! Every number the tool can report, with its unit and which direction is good.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    AvgFps,
    Low1Fps,
    Low01Fps,
    FrametimeP50,
    FrametimeP95,
    FrametimeP99,
    StuttersPerMin,
    LongestHitch,
    LoadFirstFrame,
    LoadFirstMarker,
    WallClock,
    Throughput,
    CpuAvg,
    CpuPeak,
    CpuTime,
    CpuUserTime,
    CpuSysTime,
    MemPeak,
    MemAvg,
    MemPrivatePeak,
    ReadBytes,
    WriteBytes,
    CtxSwitches,
    PageFaults,
    GpuBusy,
    GpuMemPeak,
    GpuPower,
    GpuTempMax,
    CpuPower,
    CpuTempMax,
    SelfCpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Fps,
    Ms,
    Seconds,
    Percent,
    Bytes,
    Watts,
    Celsius,
    PerMinute,
    Count,
    /// Unit text comes from the workload's throughput rule.
    Custom,
}

/// The definition the plan asks to be visible wherever lows are shown.
pub const LOWS_DEFINITION: &str = "1% and 0.1% lows are the average FPS over the slowest 1% / 0.1% of frame times. Other tools may define them differently.";

impl Metric {
    pub const ALL: [Metric; 31] = [
        Self::AvgFps,
        Self::Low1Fps,
        Self::Low01Fps,
        Self::FrametimeP50,
        Self::FrametimeP95,
        Self::FrametimeP99,
        Self::StuttersPerMin,
        Self::LongestHitch,
        Self::LoadFirstFrame,
        Self::LoadFirstMarker,
        Self::WallClock,
        Self::Throughput,
        Self::CpuAvg,
        Self::CpuPeak,
        Self::CpuTime,
        Self::CpuUserTime,
        Self::CpuSysTime,
        Self::MemPeak,
        Self::MemAvg,
        Self::MemPrivatePeak,
        Self::ReadBytes,
        Self::WriteBytes,
        Self::CtxSwitches,
        Self::PageFaults,
        Self::GpuBusy,
        Self::GpuMemPeak,
        Self::GpuPower,
        Self::GpuTempMax,
        Self::CpuPower,
        Self::CpuTempMax,
        Self::SelfCpu,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AvgFps => "Avg FPS",
            Self::Low1Fps => "1% low",
            Self::Low01Fps => "0.1% low",
            Self::FrametimeP50 => "Frametime p50",
            Self::FrametimeP95 => "Frametime p95",
            Self::FrametimeP99 => "Frametime p99",
            Self::StuttersPerMin => "Stutters / min",
            Self::LongestHitch => "Longest hitch",
            Self::LoadFirstFrame => "Load to first frame",
            Self::LoadFirstMarker => "Load to first marker",
            Self::WallClock => "Wall-clock time",
            Self::Throughput => "Throughput",
            Self::CpuAvg => "CPU avg",
            Self::CpuPeak => "CPU peak",
            Self::CpuTime => "CPU time",
            Self::CpuUserTime => "CPU time (user)",
            Self::CpuSysTime => "CPU time (system)",
            Self::MemPeak => "Peak memory (tree)",
            Self::MemAvg => "Avg memory (tree)",
            Self::MemPrivatePeak => "Peak private memory",
            Self::ReadBytes => "Data read",
            Self::WriteBytes => "Data written",
            Self::CtxSwitches => "Context switches",
            Self::PageFaults => "Page faults",
            Self::GpuBusy => "GPU busy avg",
            Self::GpuMemPeak => "Peak GPU memory",
            Self::GpuPower => "GPU power avg",
            Self::GpuTempMax => "GPU temp max",
            Self::CpuPower => "CPU power avg",
            Self::CpuTempMax => "CPU temp max",
            Self::SelfCpu => "TestIng-bench overhead",
        }
    }

    pub fn unit(self) -> Unit {
        match self {
            Self::AvgFps | Self::Low1Fps | Self::Low01Fps => Unit::Fps,
            Self::FrametimeP50 | Self::FrametimeP95 | Self::FrametimeP99 | Self::LongestHitch => {
                Unit::Ms
            }
            Self::LoadFirstFrame
            | Self::LoadFirstMarker
            | Self::WallClock
            | Self::CpuTime
            | Self::CpuUserTime
            | Self::CpuSysTime => Unit::Seconds,
            Self::CpuAvg | Self::CpuPeak | Self::GpuBusy | Self::SelfCpu => Unit::Percent,
            Self::MemPeak
            | Self::MemAvg
            | Self::MemPrivatePeak
            | Self::ReadBytes
            | Self::WriteBytes
            | Self::GpuMemPeak => Unit::Bytes,
            Self::GpuPower | Self::CpuPower => Unit::Watts,
            Self::GpuTempMax | Self::CpuTempMax => Unit::Celsius,
            Self::StuttersPerMin => Unit::PerMinute,
            Self::CtxSwitches | Self::PageFaults => Unit::Count,
            Self::Throughput => Unit::Custom,
        }
    }

    /// Some(true): higher is better. None: neither direction is good or bad in itself.
    pub fn higher_is_better(self) -> Option<bool> {
        match self {
            Self::AvgFps | Self::Low1Fps | Self::Low01Fps | Self::Throughput => Some(true),
            Self::GpuBusy | Self::SelfCpu | Self::CtxSwitches | Self::PageFaults => None,
            _ => Some(false),
        }
    }

    /// Speed metrics read as "faster/slower"; the rest as "uses less/more".
    pub fn is_speed(self) -> bool {
        matches!(
            self,
            Self::AvgFps
                | Self::Low1Fps
                | Self::Low01Fps
                | Self::FrametimeP50
                | Self::FrametimeP95
                | Self::FrametimeP99
                | Self::LoadFirstFrame
                | Self::LoadFirstMarker
                | Self::WallClock
                | Self::Throughput
        )
    }

    pub fn format(self, v: f64) -> String {
        format_value(self.unit(), v)
    }

    /// Same, always with a sign: "+2.6 s".
    pub fn format_delta(self, v: f64) -> String {
        let sign = if v > 0.0 {
            "+"
        } else if v < 0.0 {
            "−"
        } else {
            ""
        };
        let unit = if self.unit() == Unit::Percent {
            format!("{:.1} pts", v.abs())
        } else {
            format_value(self.unit(), v.abs())
        };
        format!("{sign}{unit}")
    }
}

pub fn format_value(unit: Unit, v: f64) -> String {
    match unit {
        Unit::Fps | Unit::PerMinute => format!("{v:.1}"),
        Unit::Ms => format!("{v:.1} ms"),
        Unit::Seconds if v.abs() < 10.0 => format!("{v:.2} s"),
        Unit::Seconds => format!("{v:.1} s"),
        Unit::Percent => format!("{v:.1}%"),
        Unit::Bytes => format_bytes(v),
        Unit::Watts => format!("{v:.1} W"),
        Unit::Celsius => format!("{v:.0} °C"),
        Unit::Count => format!("{v:.0}"),
        Unit::Custom if v.abs() >= 1000.0 => format!("{v:.0}"),
        Unit::Custom => format!("{v:.2}"),
    }
}

pub fn format_bytes(v: f64) -> String {
    let a = v.abs();
    const K: f64 = 1024.0;
    if a >= K * K * K {
        format!("{:.2} GB", v / (K * K * K))
    } else if a >= K * K {
        format!("{:.1} MB", v / (K * K))
    } else if a >= K {
        format!("{:.0} KB", v / K)
    } else {
        format!("{v:.0} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deltas_carry_a_sign_and_unit() {
        assert_eq!(Metric::LoadFirstFrame.format_delta(2.6), "+2.60 s");
        assert_eq!(
            Metric::MemPeak.format_delta(-512.0 * 1024.0 * 1024.0),
            "−512.0 MB"
        );
        assert_eq!(Metric::CpuAvg.format_delta(9.0), "+9.0 pts");
    }

    #[test]
    fn all_lists_each_metric_once() {
        let set: std::collections::BTreeSet<_> = Metric::ALL.iter().collect();
        assert_eq!(set.len(), Metric::ALL.len());
    }
}
