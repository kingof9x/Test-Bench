//! Per-run and across-run statistics. Everything is deterministic.

use crate::{Frame, FrameLog, Marker, MarkerTrim, Metric, Sample, Summary, Workload};
use serde::{Deserialize, Serialize};

pub const BOOTSTRAP_RESAMPLES: usize = 10_000;
/// Coefficient of variation above this marks a noisy setup.
pub const NOISY_CV_PCT: f64 = 3.0;
/// A confidence interval wider than plus or minus this is too noisy to call.
pub const MAX_CI_HALF_WIDTH_PCT: f64 = 5.0;
/// Below this many runs per side there is no meaningful interval.
pub const MIN_RUNS: usize = 3;
const STUTTER_WINDOW: usize = 61;

pub fn mean(v: &[f64]) -> f64 {
    if v.is_empty() { f64::NAN } else { v.iter().sum::<f64>() / v.len() as f64 }
}

/// Sample standard deviation (n - 1).
pub fn std_dev(v: &[f64]) -> f64 {
    if v.len() < 2 {
        return 0.0;
    }
    let m = mean(v);
    (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (v.len() - 1) as f64).sqrt()
}

pub fn cv_pct(v: &[f64]) -> f64 {
    let m = mean(v);
    if v.len() < 2 || m == 0.0 { 0.0 } else { std_dev(v) / m.abs() * 100.0 }
}

/// `p` in 0-100, linear interpolation. `sorted` must be ascending.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    match sorted.len() {
        0 => f64::NAN,
        1 => sorted[0],
        n => {
            let pos = (p / 100.0).clamp(0.0, 1.0) * (n - 1) as f64;
            let lo = pos.floor() as usize;
            let hi = pos.ceil() as usize;
            sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f64)
        }
    }
}

fn sorted(v: &[f64]) -> Vec<f64> {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    s
}

pub fn median(v: &[f64]) -> f64 {
    percentile(&sorted(v), 50.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FrameStats {
    pub frames: usize,
    pub avg_fps: f64,
    pub low1_fps: f64,
    pub low01_fps: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub stutters: usize,
    pub stutters_per_min: f64,
    pub longest_ms: f64,
}

pub fn frame_stats(ms: &[f64]) -> Option<FrameStats> {
    let ms: Vec<f64> = ms.iter().copied().filter(|v| v.is_finite() && *v > 0.0).collect();
    if ms.is_empty() {
        return None;
    }
    let total: f64 = ms.iter().sum();
    let s = sorted(&ms);
    let stutters = stutter_flags(&ms).into_iter().filter(|f| *f).count();
    Some(FrameStats {
        frames: ms.len(),
        avg_fps: ms.len() as f64 / total * 1000.0,
        low1_fps: low_fps(&s, 0.01),
        low01_fps: low_fps(&s, 0.001),
        p50_ms: percentile(&s, 50.0),
        p95_ms: percentile(&s, 95.0),
        p99_ms: percentile(&s, 99.0),
        stutters,
        stutters_per_min: stutters as f64 / (total / 60_000.0),
        longest_ms: s[s.len() - 1],
    })
}

/// Average FPS over the slowest `share` of frames (always at least one frame).
fn low_fps(ascending_ms: &[f64], share: f64) -> f64 {
    let n = ascending_ms.len();
    let k = ((n as f64 * share).round() as usize).clamp(1, n);
    let slow: f64 = ascending_ms[n - k..].iter().sum();
    k as f64 / slow * 1000.0
}

/// True for each frame longer than twice the median of the frames around it.
pub fn stutter_flags(ms: &[f64]) -> Vec<bool> {
    let n = ms.len();
    let half = STUTTER_WINDOW / 2;
    let mut window: Vec<f64> = Vec::with_capacity(STUTTER_WINDOW + 1);
    let insert = |w: &mut Vec<f64>, v: f64| {
        let i = w.partition_point(|x| *x < v);
        w.insert(i, v);
    };
    for v in &ms[..n.min(half)] {
        insert(&mut window, *v);
    }
    (0..n)
        .map(|i| {
            if i + half < n {
                insert(&mut window, ms[i + half]);
            }
            if i > half {
                let old = ms[i - half - 1];
                let at = window.partition_point(|x| *x < old);
                window.remove(at);
            }
            ms[i] > 2.0 * percentile(&window, 50.0)
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Interval {
    pub lo: f64,
    pub hi: f64,
}

impl Interval {
    pub fn excludes_zero(self) -> bool {
        self.lo > 0.0 || self.hi < 0.0
    }
    pub fn half_width(self) -> f64 {
        (self.hi - self.lo) / 2.0
    }
}

/// Small deterministic generator (SplitMix64): the same data always gives the same interval.
pub(crate) struct Rng(pub u64);

impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn below(&mut self, n: usize) -> usize {
        ((self.unit() * n as f64) as usize).min(n - 1)
    }
}

/// 95% percentile-bootstrap interval for mean(b) - mean(a).
pub fn bootstrap_delta(a: &[f64], b: &[f64]) -> Option<Interval> {
    if a.len() < 2 || b.len() < 2 {
        return None;
    }
    let mut rng = Rng(0x7e57_be9c);
    let mut draw = |v: &[f64]| (0..v.len()).map(|_| v[rng.below(v.len())]).sum::<f64>() / v.len() as f64;
    let mut deltas: Vec<f64> = (0..BOOTSTRAP_RESAMPLES)
        .map(|_| {
            let ma = draw(a);
            draw(b) - ma
        })
        .collect();
    deltas.sort_by(f64::total_cmp);
    Some(Interval { lo: percentile(&deltas, 2.5), hi: percentile(&deltas, 97.5) })
}

/// Two-sided Mann-Whitney U p-value: exact for small groups, otherwise the
/// normal approximation with tie and continuity corrections.
pub fn mann_whitney_p(a: &[f64], b: &[f64]) -> Option<f64> {
    let (na, nb) = (a.len(), b.len());
    if na == 0 || nb == 0 {
        return None;
    }
    let mut all: Vec<(f64, bool)> = a.iter().map(|v| (*v, true)).chain(b.iter().map(|v| (*v, false))).collect();
    all.sort_by(|x, y| x.0.total_cmp(&y.0));
    let n = all.len();
    let mut ranks = vec![0.0; n];
    let mut ties = 0.0;
    let mut i = 0;
    while i < n {
        let mut j = i;
        while j + 1 < n && all[j + 1].0 == all[i].0 {
            j += 1;
        }
        let r = (i + j) as f64 / 2.0 + 1.0;
        ranks[i..=j].fill(r);
        let t = (j - i + 1) as f64;
        ties += t * t * t - t;
        i = j + 1;
    }
    let ra: f64 = ranks.iter().zip(&all).filter(|(_, x)| x.1).map(|(r, _)| r).sum();
    let expected = na as f64 * (n + 1) as f64 / 2.0;
    let dev = (ra - expected).abs();

    if n <= 20 {
        // Count every way of choosing which ranks belong to A.
        let (mut extreme, mut total) = (0u32, 0u32);
        for mask in 0u32..(1 << n) {
            if mask.count_ones() as usize != na {
                continue;
            }
            total += 1;
            let sum: f64 = (0..n).filter(|k| mask >> k & 1 == 1).map(|k| ranks[k]).sum();
            if (sum - expected).abs() >= dev - 1e-9 {
                extreme += 1;
            }
        }
        return Some(f64::from(extreme) / f64::from(total));
    }
    let nf = n as f64;
    let var = na as f64 * nb as f64 / 12.0 * (nf + 1.0 - ties / (nf * (nf - 1.0)));
    if var <= 0.0 {
        return Some(1.0);
    }
    let z = (dev - 0.5).max(0.0) / var.sqrt();
    Some((2.0 * (1.0 - normal_cdf(z))).clamp(0.0, 1.0))
}

fn normal_cdf(z: f64) -> f64 {
    // Abramowitz & Stegun 26.2.17, error below 1e-7. Only called with z >= 0.
    let t = 1.0 / (1.0 + 0.231_641_9 * z);
    let poly = t * (0.319_381_530 + t * (-0.356_563_782 + t * (1.781_477_937 + t * (-1.821_255_978 + t * 1.330_274_429))));
    1.0 - (-z * z / 2.0).exp() / (2.0 * std::f64::consts::PI).sqrt() * poly
}

/// Indexes of runs far from the rest (modified z-score above 3.5, and at least 2% off the median).
pub fn outliers(v: &[f64]) -> Vec<usize> {
    if v.len() < 4 {
        return Vec::new();
    }
    let m = median(v);
    let mad = median(&v.iter().map(|x| (x - m).abs()).collect::<Vec<_>>());
    v.iter()
        .enumerate()
        .filter(|(_, x)| {
            let d = (*x - m).abs();
            d > m.abs() * 0.02 && 0.6745 * d > 3.5 * mad
        })
        .map(|(i, _)| i)
        .collect()
}

/// The part of a run that counts, in seconds since launch. None if the trim markers are missing.
pub fn window(duration_s: f64, discard_first_s: f64, trim: Option<MarkerTrim>, markers: &[Marker]) -> Option<(f64, f64)> {
    let (mut from, mut to) = (discard_first_s.max(0.0), duration_s);
    if let Some(trim) = trim {
        let at = |n: usize| n.checked_sub(1).and_then(|i| markers.get(i)).map(|m| m.t);
        from = from.max(at(trim.from)?);
        to = to.min(at(trim.to)?);
    }
    (to > from).then_some((from, to))
}

pub fn frames_in(frames: &[Frame], (from, to): (f64, f64)) -> Vec<f64> {
    frames.iter().filter(|f| f.t >= from && f.t <= to).map(|f| f.ms).collect()
}

/// Work out every metric for one run. Second value: problems worth telling the user about.
pub fn summarize(workload: &Workload, duration_s: f64, samples: &[Sample], frames: Option<&FrameLog>, markers: &[Marker], output: &str) -> (Summary, Vec<String>) {
    let mut s = Summary::default();
    let mut warnings = Vec::new();
    let win = window(duration_s, workload.discard_first_s, workload.trim, markers).unwrap_or_else(|| {
        warnings.push("The trim markers or discard time didn't fit this run, so the whole run was used.".to_string());
        (0.0, duration_s)
    });

    let trimmed = workload.trim.is_some();
    s.set(Metric::WallClock, if trimmed { win.1 - win.0 } else { duration_s });
    s.set_opt(Metric::LoadFirstMarker, markers.first().map(|m| m.t));

    if let Some(log) = frames {
        s.set_opt(Metric::LoadFirstFrame, log.frames.first().map(|f| f.t));
        if let Some(f) = frame_stats(&frames_in(&log.frames, win)) {
            s.set(Metric::AvgFps, f.avg_fps);
            s.set(Metric::Low1Fps, f.low1_fps);
            s.set(Metric::Low01Fps, f.low01_fps);
            s.set(Metric::FrametimeP50, f.p50_ms);
            s.set(Metric::FrametimeP95, f.p95_ms);
            s.set(Metric::FrametimeP99, f.p99_ms);
            s.set(Metric::StuttersPerMin, f.stutters_per_min);
            s.set(Metric::LongestHitch, f.longest_ms);
        } else {
            warnings.push("No frames were recorded in the measured part of this run.".to_string());
        }
    }

    if let Some(rule) = &workload.throughput {
        match throughput(&rule.pattern, output) {
            Ok(Some(v)) => s.set(Metric::Throughput, v),
            Ok(None) => warnings.push(format!("No throughput number in the output matched \"{}\".", rule.pattern)),
            Err(e) => warnings.push(format!("The throughput pattern is not valid: {e}")),
        }
    }

    // Half a millisecond of slack so the closing sample is never lost to rounding.
    let inside: Vec<&Sample> = samples.iter().filter(|x| x.t >= win.0 && x.t <= win.1 + 0.0005).collect();
    if let Some(last) = inside.last() {
        // Counters start at zero at launch; otherwise measure from the last sample before the window.
        let base = samples.iter().rfind(|x| x.t < win.0).copied().unwrap_or_default();
        let mut prev = base.t.max(win.0);
        let mut weights = Vec::with_capacity(inside.len());
        for x in &inside {
            weights.push((x.t - prev).max(0.0));
            prev = x.t;
        }
        let avg = |f: &dyn Fn(&Sample) -> Option<f64>| {
            let (mut sum, mut w) = (0.0, 0.0);
            for (x, dt) in inside.iter().zip(&weights) {
                if let Some(v) = f(x) {
                    sum += v * dt;
                    w += dt;
                }
            }
            (w > 0.0).then(|| sum / w)
        };
        let max = |f: &dyn Fn(&Sample) -> Option<f64>| inside.iter().filter_map(|x| f(x)).max_by(f64::total_cmp);

        s.set_opt(Metric::CpuAvg, avg(&|x| Some(x.cpu_pct)));
        s.set_opt(Metric::CpuPeak, max(&|x| Some(x.cpu_pct)));
        let (user, sys) = (last.cpu_user_s - base.cpu_user_s, last.cpu_sys_s - base.cpu_sys_s);
        s.set(Metric::CpuTime, user + sys);
        s.set(Metric::CpuUserTime, user);
        s.set(Metric::CpuSysTime, sys);
        s.set_opt(Metric::MemPeak, max(&|x| Some(x.mem_bytes as f64)));
        s.set_opt(Metric::MemPrivatePeak, max(&|x| Some(x.mem_private_bytes as f64)));
        // The closing sample is taken after exit, when no memory is left to count.
        s.set_opt(Metric::MemAvg, avg(&|x| (x.mem_bytes > 0).then_some(x.mem_bytes as f64)));
        s.set(Metric::ReadBytes, last.read_bytes.saturating_sub(base.read_bytes) as f64);
        s.set(Metric::WriteBytes, last.write_bytes.saturating_sub(base.write_bytes) as f64);
        let counter = |f: &dyn Fn(&Sample) -> Option<u64>| {
            let end = inside.iter().rev().find_map(|x| f(x))?;
            Some(end.saturating_sub(f(&base).unwrap_or(0)) as f64)
        };
        s.set_opt(Metric::CtxSwitches, counter(&|x| x.ctx_switches));
        s.set_opt(Metric::PageFaults, counter(&|x| x.page_faults));
        s.set_opt(Metric::GpuBusy, avg(&|x| x.gpu_pct));
        s.set_opt(Metric::GpuMemPeak, max(&|x| x.gpu_mem_bytes.map(|v| v as f64)));
        s.set_opt(Metric::GpuPower, avg(&|x| x.gpu_power_w));
        s.set_opt(Metric::GpuTempMax, max(&|x| x.gpu_temp_c));
        s.set_opt(Metric::CpuPower, avg(&|x| x.cpu_power_w));
        s.set_opt(Metric::CpuTempMax, max(&|x| x.cpu_temp_c));
        s.set_opt(Metric::SelfCpu, avg(&|x| Some(x.self_cpu_pct)));
    }
    (s, warnings)
}

/// Last number captured by `pattern` in `output`.
pub fn throughput(pattern: &str, output: &str) -> Result<Option<f64>, regex::Error> {
    let re = regex::RegexBuilder::new(pattern).multi_line(true).build()?;
    Ok(re.captures_iter(output).filter_map(|c| c.get(1).or_else(|| c.get(0))).filter_map(|m| m.as_str().replace(',', "").trim().parse().ok()).last())
}

/// Cumulative distribution of frame times as (ms, share 0-1), thinned to `points`.
pub fn cdf(ms: &[f64], points: usize) -> Vec<(f64, f64)> {
    let s = sorted(ms);
    if s.is_empty() || points < 2 {
        return Vec::new();
    }
    (0..points)
        .map(|i| {
            let q = i as f64 / (points - 1) as f64;
            (percentile(&s, q * 100.0), q)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StopCondition, ThroughputRule, WorkloadKind};

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-6, "{a} != {b}");
    }

    #[test]
    fn basics_match_hand_computed_values() {
        let v = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0];
        close(mean(&v), 5.0);
        close(std_dev(&v), (32.0f64 / 7.0).sqrt());
        close(percentile(&[1.0, 2.0, 3.0, 4.0], 50.0), 2.5);
        close(percentile(&[1.0, 2.0, 3.0, 4.0], 95.0), 3.85);
    }

    #[test]
    fn average_fps_is_frames_over_time_not_mean_of_fps() {
        // 10 ms and 30 ms: 2 frames in 40 ms = 50 FPS. Averaging 100 and 33.3 would say 66.7.
        close(frame_stats(&[10.0, 30.0]).unwrap().avg_fps, 50.0);
    }

    #[test]
    fn lows_average_the_slowest_frames() {
        let mut ms = vec![10.0; 990];
        ms.extend([20.0, 20.0, 20.0, 20.0, 20.0, 40.0, 40.0, 40.0, 40.0, 60.0]);
        let s = frame_stats(&ms).unwrap();
        close(s.low1_fps, 10.0 / 320.0 * 1000.0);
        close(s.low01_fps, 1000.0 / 60.0);
        close(s.longest_ms, 60.0);
        assert_eq!(s.stutters, 5, "20 ms is exactly twice the median, so not a stutter");
    }

    #[test]
    fn stutter_uses_a_local_median() {
        // A steady drop from 100 to 40 FPS is slow, but it is not stutter.
        let mut ms = vec![10.0; 200];
        ms.extend(vec![25.0; 200]);
        let flags = stutter_flags(&ms);
        assert!(flags[250..].iter().all(|f| !f));
        ms[100] = 25.0;
        assert!(stutter_flags(&ms)[100]);
    }

    #[test]
    fn bootstrap_interval_is_repeatable_and_brackets_the_delta() {
        let a = [100.0, 101.0, 99.0, 100.5, 99.5];
        let b = [90.0, 91.0, 89.0, 90.5, 89.5];
        let ci = bootstrap_delta(&a, &b).unwrap();
        assert!(ci.lo < -10.0 && ci.hi > -10.0 && ci.excludes_zero());
        assert!(ci.half_width() < 1.5);
        assert_eq!(Some(ci), bootstrap_delta(&a, &b));
    }

    #[test]
    fn mann_whitney_matches_published_values() {
        // Fully separated groups of five: exact two-sided p = 2/252.
        close(mann_whitney_p(&[1., 2., 3., 4., 5.], &[6., 7., 8., 9., 10.]).unwrap(), 2.0 / 252.0);
        close(mann_whitney_p(&[1., 2., 3.], &[1., 2., 3.]).unwrap(), 1.0);
        // Large groups use the approximation. By hand: U = 112.5, mean 450, sd 67.6, z = 4.99.
        let a: Vec<f64> = (0..30).map(f64::from).collect();
        let b: Vec<f64> = (15..45).map(f64::from).collect();
        let p = mann_whitney_p(&a, &b).unwrap();
        assert!(p > 5.0e-7 && p < 8.0e-7, "{p}");
    }

    #[test]
    fn outliers_are_flagged_but_tiny_wobble_is_not() {
        assert_eq!(outliers(&[100.0, 101.0, 99.0, 100.5, 140.0]), vec![4]);
        assert!(outliers(&[10.0, 10.0, 10.01, 10.0, 10.05]).is_empty());
    }

    #[test]
    fn throughput_takes_the_last_match() {
        let out = "speed: 10.5 MB/s\nspeed: 1,234.5 MB/s\n";
        assert_eq!(throughput(r"speed: ([\d.,]+)", out).unwrap(), Some(1234.5));
        assert_eq!(throughput(r"none: (\d+)", out).unwrap(), None);
        assert!(throughput("(", out).is_err());
    }

    fn sample(t: f64, cpu_pct: f64, user: f64, mem: u64) -> Sample {
        Sample { t, cpu_pct, cpu_user_s: user, mem_bytes: mem, read_bytes: (t * 100.0) as u64, ..Default::default() }
    }

    #[test]
    fn summary_respects_trim_markers() {
        let mut w = Workload::new("w", WorkloadKind::App);
        w.stop = StopCondition::ProcessExit { max_s: None };
        w.throughput = Some(ThroughputRule { pattern: r"(\d+) fps".into(), unit: "fps".into(), higher_is_better: true });
        let samples = [sample(1.0, 10.0, 1.0, 50), sample(2.0, 50.0, 3.0, 100), sample(3.0, 50.0, 5.0, 90), sample(4.0, 0.0, 5.0, 0)];
        let marks = [Marker { t: 1.5, label: "start".into() }, Marker { t: 3.0, label: "end".into() }];

        let (s, warn) = summarize(&w, 4.0, &samples, None, &marks, "60 fps");
        assert!(warn.is_empty());
        close(s.get(Metric::WallClock).unwrap(), 4.0);
        close(s.get(Metric::CpuTime).unwrap(), 5.0);
        close(s.get(Metric::CpuAvg).unwrap(), 27.5);
        close(s.get(Metric::MemAvg).unwrap(), 80.0);
        close(s.get(Metric::Throughput).unwrap(), 60.0);
        close(s.get(Metric::LoadFirstMarker).unwrap(), 1.5);

        w.trim = Some(MarkerTrim { from: 1, to: 2 });
        let (s, _) = summarize(&w, 4.0, &samples, None, &marks, "60 fps");
        close(s.get(Metric::WallClock).unwrap(), 1.5);
        close(s.get(Metric::CpuTime).unwrap(), 4.0);
        close(s.get(Metric::CpuAvg).unwrap(), 50.0);

        let (_, warn) = summarize(&w, 4.0, &samples, None, &marks[..1], "60 fps");
        assert_eq!(warn.len(), 1);
    }
}
