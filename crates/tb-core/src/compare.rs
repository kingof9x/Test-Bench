//! Turn two sets of runs into verdicts.

use crate::stats::{self, Interval};
use crate::{
    EnvSnapshot, FrameSource, HwFingerprint, Metric, RunData, Slot, StopCondition, Unit, Workload,
    format_bytes, format_value,
};
use serde::{Deserialize, Serialize};

/// One side of a comparison, as read from storage. Warmups may be included; they are ignored.
#[derive(Debug, Clone)]
pub struct CompareInput {
    pub label: String,
    pub fingerprint: HwFingerprint,
    pub runs: Vec<RunData>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub workload: String,
    pub a: Side,
    pub b: Side,
    /// The metrics for the big cards, most important first.
    pub headline: Vec<Metric>,
    pub metrics: Vec<MetricComparison>,
    pub same_hardware: bool,
    pub env_diff: Vec<EnvDiff>,
    /// Anything that makes the result less trustworthy, in plain language.
    pub warnings: Vec<String>,
    pub throughput_unit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Side {
    pub label: String,
    pub fingerprint: HwFingerprint,
    pub env: EnvSnapshot,
    pub frame_source: Option<FrameSource>,
    pub runs: Vec<RunPoint>,
    /// When the first of these runs was made.
    pub tested_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Runs left out because they failed or were stopped early.
    pub excluded_runs: usize,
    /// Frametime distribution over all measured runs: (ms, share of frames).
    pub cdf: Vec<(f64, f64)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunPoint {
    pub run_id: String,
    pub order: u32,
    pub metrics: crate::Metrics,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub n: usize,
    pub mean: f64,
    pub sd: f64,
    pub cv_pct: f64,
    /// CV above 3%.
    pub noisy: bool,
    /// Positions in `Side::runs` that are far from the others.
    pub outliers: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricComparison {
    pub metric: Metric,
    pub a: Option<Group>,
    pub b: Option<Group>,
    /// mean(B) - mean(A), in the metric's unit.
    pub delta: Option<f64>,
    pub delta_pct: Option<f64>,
    pub ci: Option<Interval>,
    pub ci_pct: Option<Interval>,
    pub mann_whitney_p: Option<f64>,
    pub verdict: Verdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    BBetter,
    BWorse,
    /// Different, on a metric where neither direction is good or bad.
    BHigher,
    BLower,
    NoRealDifference,
    TooNoisy,
    /// Fewer than three runs on a side, so no interval can be trusted.
    NeedMoreRuns,
    /// Only one side recorded this metric.
    NotComparable,
}

impl Verdict {
    pub fn text(self, metric: Metric) -> &'static str {
        let speed = metric.is_speed();
        match self {
            Self::BBetter if speed => "B is faster",
            Self::BWorse if speed => "B is slower",
            Self::BBetter if metric == Metric::StuttersPerMin || metric == Metric::LongestHitch => {
                "B is smoother"
            }
            Self::BWorse if metric == Metric::StuttersPerMin || metric == Metric::LongestHitch => {
                "B stutters more"
            }
            Self::BBetter if metric.unit() == Unit::Celsius => "B runs cooler",
            Self::BWorse if metric.unit() == Unit::Celsius => "B runs hotter",
            Self::BBetter => "B uses less",
            Self::BWorse => "B uses more",
            Self::BHigher => "B is higher",
            Self::BLower => "B is lower",
            Self::NoRealDifference => "No real difference",
            Self::TooNoisy => "Too noisy to tell",
            Self::NeedMoreRuns => "Not enough runs",
            Self::NotComparable => "Only one side has this",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvDiff {
    pub field: String,
    pub a: String,
    pub b: String,
}

impl Comparison {
    pub fn metric(&self, m: Metric) -> Option<&MetricComparison> {
        self.metrics.iter().find(|x| x.metric == m)
    }

    pub fn side(&self, slot: Slot) -> &Side {
        match slot {
            Slot::A => &self.a,
            Slot::B => &self.b,
        }
    }

    /// Value with the right unit, including the workload's own throughput unit.
    pub fn format(&self, m: Metric, v: f64) -> String {
        if m == Metric::Throughput && !self.throughput_unit.is_empty() {
            format!("{} {}", format_value(Unit::Custom, v), self.throughput_unit)
        } else {
            m.format(v)
        }
    }
}

impl MetricComparison {
    /// "−7.2%" where a percentage makes sense, otherwise the plain difference.
    pub fn delta_text(&self) -> String {
        let pct_first = !matches!(
            self.metric.unit(),
            Unit::Percent | Unit::Celsius | Unit::PerMinute
        );
        match (self.delta, self.delta_pct) {
            (_, Some(p)) if pct_first => signed_pct(p),
            (Some(d), _) => self.metric.format_delta(d),
            _ => "—".into(),
        }
    }

    pub fn ci_text(&self) -> String {
        let pct_first = !matches!(
            self.metric.unit(),
            Unit::Percent | Unit::Celsius | Unit::PerMinute
        );
        match (self.ci, self.ci_pct) {
            (_, Some(c)) if pct_first => format!("CI {} to {}", signed_pct(c.lo), signed_pct(c.hi)),
            (Some(c), _) => format!(
                "CI {} to {}",
                self.metric.format_delta(c.lo),
                self.metric.format_delta(c.hi)
            ),
            _ => "no interval yet".into(),
        }
    }

    pub fn verdict_text(&self) -> &'static str {
        self.verdict.text(self.metric)
    }

    /// The second check disagrees with a verdict that claims a difference. With very few runs it
    /// can't agree with anything, and then it doesn't count.
    pub fn second_check_disagrees(&self) -> bool {
        matches!(
            self.verdict,
            Verdict::BBetter | Verdict::BWorse | Verdict::BHigher | Verdict::BLower
        ) && self.mann_whitney_p.is_some_and(|p| p > 0.05)
            && self
                .a
                .as_ref()
                .zip(self.b.as_ref())
                .is_some_and(|(a, b)| smallest_p(a.n, b.n) <= 0.05)
    }
}

/// What the Mann-Whitney test gives when every run of one side beats every run of the other.
fn smallest_p(a: usize, b: usize) -> f64 {
    let orders = (1..=a).fold(1.0, |n, i| n * (b + i) as f64 / i as f64);
    2.0 / orders
}

fn signed_pct(p: f64) -> String {
    let sign = if p >= 0.05 {
        "+"
    } else if p <= -0.05 {
        "−"
    } else {
        ""
    };
    format!("{sign}{:.1}%", p.abs())
}

fn group(v: &[f64]) -> Option<Group> {
    if v.is_empty() {
        return None;
    }
    let cv_pct = stats::cv_pct(v);
    Some(Group {
        n: v.len(),
        mean: stats::mean(v),
        sd: stats::std_dev(v),
        cv_pct,
        noisy: cv_pct > stats::NOISY_CV_PCT,
        outliers: stats::outliers(v),
    })
}

pub fn compare_metric(
    metric: Metric,
    higher_is_better: Option<bool>,
    a: &[f64],
    b: &[f64],
) -> MetricComparison {
    let (ga, gb) = (group(a), group(b));
    let mut out = MetricComparison {
        metric,
        a: ga.clone(),
        b: gb.clone(),
        delta: None,
        delta_pct: None,
        ci: None,
        ci_pct: None,
        mann_whitney_p: None,
        verdict: Verdict::NotComparable,
    };
    let (Some(ga), Some(gb)) = (ga, gb) else {
        return out;
    };
    let delta = gb.mean - ga.mean;
    out.delta = Some(delta);
    let pct = |v: f64| v / ga.mean.abs() * 100.0;
    if ga.mean != 0.0 {
        out.delta_pct = Some(pct(delta));
    }
    if a.len() < stats::MIN_RUNS || b.len() < stats::MIN_RUNS {
        out.verdict = Verdict::NeedMoreRuns;
        return out;
    }
    let Some(ci) = stats::bootstrap_delta(a, b) else {
        return out;
    };
    out.ci = Some(ci);
    if ga.mean != 0.0 {
        out.ci_pct = Some(Interval {
            lo: pct(ci.lo),
            hi: pct(ci.hi),
        });
    }
    out.mann_whitney_p = stats::mann_whitney_p(a, b);

    let scale = ga.mean.abs().max(gb.mean.abs());
    out.verdict = if ci.excludes_zero() {
        match higher_is_better {
            Some(up) if up == (delta > 0.0) => Verdict::BBetter,
            Some(_) => Verdict::BWorse,
            None if delta > 0.0 => Verdict::BHigher,
            None => Verdict::BLower,
        }
    } else if scale > 0.0 && ci.half_width() / scale * 100.0 > stats::MAX_CI_HALF_WIDTH_PCT {
        Verdict::TooNoisy
    } else {
        Verdict::NoRealDifference
    };
    out
}

pub fn compare(workload: &Workload, a: &CompareInput, b: &CompareInput) -> Comparison {
    let side = |x: &CompareInput| {
        let mut used: Vec<&RunData> = x.runs.iter().filter(|r| r.meta.usable()).collect();
        used.sort_by_key(|r| (r.run.started_at, r.meta.order));
        let ms: Vec<f64> = used
            .iter()
            .filter_map(|r| {
                let win = {
                    let duration = r.run.wall_time.as_secs_f64();
                    stats::window(
                        duration,
                        workload.discard_first_s,
                        workload.trim,
                        &r.meta.markers,
                    )
                    .unwrap_or((0.0, duration))
                };
                r.frames.as_ref().map(|f| stats::frames_in(&f.frames, win))
            })
            .flatten()
            .collect();
        Side {
            label: x.label.clone(),
            fingerprint: x.fingerprint.clone(),
            tested_at: used.first().map(|r| r.run.started_at.into()),
            env: used.first().map(|r| r.run.env.clone()).unwrap_or_default(),
            frame_source: used
                .iter()
                .find_map(|r| r.frames.as_ref().map(|f| f.source)),
            runs: used
                .iter()
                .map(|r| RunPoint {
                    run_id: r.meta.id.clone(),
                    order: r.meta.order,
                    metrics: r.meta.metrics.clone(),
                })
                .collect(),
            excluded_runs: x
                .runs
                .iter()
                .filter(|r| !r.meta.warmup && !r.meta.usable())
                .count(),
            cdf: stats::cdf(&ms, 400),
        }
    };
    let (sa, sb) = (side(a), side(b));

    let throughput_up = workload.throughput.as_ref().map(|t| t.higher_is_better);
    let values = |s: &Side, m: Metric| {
        s.runs
            .iter()
            .filter_map(|r| r.metrics.get(m))
            .collect::<Vec<_>>()
    };
    let metrics: Vec<_> = Metric::ALL
        .into_iter()
        .filter_map(|m| {
            let (va, vb) = (values(&sa, m), values(&sb, m));
            if va.is_empty() && vb.is_empty() {
                return None;
            }
            let up = if m == Metric::Throughput {
                throughput_up.or(Some(true))
            } else {
                m.higher_is_better()
            };
            let mut result = compare_metric(m, up, &va, &vb);
            // Outliers were found among the runs that have this metric; point at the runs instead.
            for (group, side) in [(&mut result.a, &sa), (&mut result.b, &sb)] {
                let has: Vec<usize> = (0..side.runs.len())
                    .filter(|i| side.runs[*i].metrics.get(m).is_some())
                    .collect();
                if let Some(group) = group {
                    group.outliers.iter_mut().for_each(|i| *i = has[*i]);
                }
            }
            Some(result)
        })
        .collect();

    let same_hardware = !a.fingerprint.hash.is_empty() && a.fingerprint.hash == b.fingerprint.hash;
    let env_diff = env_diff(&sa.env, &sb.env);
    let headline = headline(workload, &metrics);
    let warnings = warnings(&sa, &sb, &metrics, &headline, same_hardware);
    Comparison {
        workload: workload.name.clone(),
        headline,
        metrics,
        same_hardware,
        env_diff,
        warnings,
        throughput_unit: workload
            .throughput
            .as_ref()
            .map(|t| t.unit.clone())
            .unwrap_or_default(),
        a: sa,
        b: sb,
    }
}

fn headline(workload: &Workload, metrics: &[MetricComparison]) -> Vec<Metric> {
    // With a fixed duration every run takes equally long, so the time says nothing.
    let timed =
        matches!(workload.stop, StopCondition::ProcessExit { .. }) || workload.trim.is_some();
    let has_fps = metrics.iter().any(|m| m.metric == Metric::AvgFps);
    let order: &[Metric] = if has_fps {
        &[
            Metric::AvgFps,
            Metric::Low1Fps,
            Metric::LoadFirstFrame,
            Metric::MemPeak,
        ]
    } else {
        &[
            Metric::WallClock,
            Metric::Throughput,
            Metric::CpuTime,
            Metric::MemPeak,
            Metric::CpuAvg,
        ]
    };
    order
        .iter()
        .copied()
        .filter(|m| (*m != Metric::WallClock || timed) && metrics.iter().any(|x| x.metric == *m))
        .take(4)
        .collect()
}

fn warnings(
    a: &Side,
    b: &Side,
    metrics: &[MetricComparison],
    headline: &[Metric],
    same_hardware: bool,
) -> Vec<String> {
    let mut w = Vec::new();
    if !same_hardware {
        w.push("Different hardware: these runs come from machines with different fingerprints, so the difference may not be caused by the software.".to_string());
    }
    for (name, s) in [("A", a), ("B", b)] {
        if s.runs.len() < stats::MIN_RUNS {
            w.push(format!(
                "{name} has {} finished run(s). At least {} are needed for a verdict.",
                s.runs.len(),
                stats::MIN_RUNS
            ));
        }
        if s.excluded_runs > 0 {
            w.push(format!(
                "{name}: {} run(s) failed or were stopped early and are not counted.",
                s.excluded_runs
            ));
        }
    }
    if let (Some(x), Some(y)) = (a.frame_source, b.frame_source)
        && x != y
    {
        w.push(format!("Frame sources differ ({} vs {}). They measure at slightly different points, so small frametime differences are not meaningful.", x.label(), y.label()));
    }
    if let (Some(x), Some(y)) = (&a.env.resolution, &b.env.resolution)
        && x != y
    {
        w.push(format!("Screen resolution differs ({x} vs {y})."));
    }
    for m in metrics.iter().filter(|m| headline.contains(&m.metric)) {
        for (name, g) in [("A", &m.a), ("B", &m.b)] {
            let Some(g) = g else { continue };
            if g.noisy && g.n >= stats::MIN_RUNS {
                w.push(format!(
                    "Noisy setup: {} varies by {:.1}% between runs of {name}.",
                    m.metric.label(),
                    g.cv_pct
                ));
            }
            for i in &g.outliers {
                w.push(format!(
                    "Run {} of {name} is an outlier for {}. It is still counted.",
                    i + 1,
                    m.metric.label()
                ));
            }
        }
        if m.second_check_disagrees() {
            w.push(format!(
                "{}: the second check (Mann-Whitney) does not confirm the difference (p = {:.2}).",
                m.metric.label(),
                m.mann_whitney_p.unwrap_or(1.0)
            ));
        }
    }
    w
}

pub fn env_diff(a: &EnvSnapshot, b: &EnvSnapshot) -> Vec<EnvDiff> {
    let rows = |e: &EnvSnapshot| -> Vec<(&'static str, String)> {
        let opt = |v: &Option<String>| v.clone().unwrap_or_default();
        let flag = |v: Option<bool>, yes: &str, no: &str| {
            v.map(|x| if x { yes } else { no }.to_string())
                .unwrap_or_default()
        };
        vec![
            ("OS", opt(&e.os)),
            ("Kernel / build", opt(&e.kernel)),
            ("CPU", opt(&e.cpu)),
            ("GPU", e.gpus.join(" + ")),
            ("GPU driver", opt(&e.gpu_driver)),
            (
                "RAM",
                e.ram_bytes
                    .map(|v| format_bytes(v as f64))
                    .unwrap_or_default(),
            ),
            ("Runtime", opt(&e.runtime)),
            ("DXVK", opt(&e.dxvk)),
            ("VKD3D-Proton", opt(&e.vkd3d)),
            ("Frame source", opt(&e.frame_source)),
            ("Power profile", opt(&e.power_profile)),
            ("On battery", flag(e.on_battery, "yes", "no")),
            ("Resolution", opt(&e.resolution)),
            (
                "Refresh rate",
                e.refresh_hz
                    .map(|v| format!("{v:.0} Hz"))
                    .unwrap_or_default(),
            ),
            ("VRR", flag(e.vrr, "on", "off")),
            ("Compositor", opt(&e.compositor)),
            ("Launch", opt(&e.launch)),
            (
                "Environment",
                e.launch_env
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            ("TestIng-bench", opt(&e.tool_version)),
        ]
    };
    rows(a)
        .into_iter()
        .zip(rows(b))
        .filter(|(x, y)| x.1 != y.1)
        .map(|((field, a), (_, b))| {
            let show = |s: String| if s.is_empty() { "—".into() } else { s };
            EnvDiff {
                field: field.into(),
                a: show(a),
                b: show(b),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(m: Metric, a: &[f64], b: &[f64]) -> Verdict {
        compare_metric(m, m.higher_is_better(), a, b).verdict
    }

    #[test]
    fn the_second_check_needs_enough_runs() {
        assert!((smallest_p(3, 3) - 0.1).abs() < 1e-9);
        assert!((smallest_p(4, 4) - 2.0 / 70.0).abs() < 1e-9);
        assert!((smallest_p(5, 5) - 2.0 / 252.0).abs() < 1e-9);
    }

    #[test]
    fn verdicts_follow_the_interval() {
        let fast = [118.2, 116.9, 117.6, 118.0, 117.1];
        let slow = [109.4, 108.1, 110.0, 108.8, 109.1];
        assert_eq!(verdict(Metric::AvgFps, &fast, &slow), Verdict::BWorse);
        assert_eq!(verdict(Metric::AvgFps, &slow, &fast), Verdict::BBetter);
        // Lower is better for time.
        assert_eq!(verdict(Metric::WallClock, &fast, &slow), Verdict::BBetter);
        assert_eq!(verdict(Metric::GpuBusy, &fast, &slow), Verdict::BLower);
        assert_eq!(
            verdict(Metric::AvgFps, &fast, &[117.0, 118.1, 117.7, 117.2, 118.0]),
            Verdict::NoRealDifference
        );
        assert_eq!(
            verdict(
                Metric::AvgFps,
                &[80., 120., 100., 140., 60.],
                &[130., 70., 100., 60., 125.]
            ),
            Verdict::TooNoisy
        );
    }

    #[test]
    fn a_large_clear_difference_is_not_called_noisy() {
        // Interval wider than ±5%, but nowhere near zero.
        assert_eq!(
            verdict(
                Metric::WallClock,
                &[10.0, 11.0, 12.0, 10.5, 11.5],
                &[30.0, 36.0, 33.0, 28.0, 38.0]
            ),
            Verdict::BWorse
        );
    }

    #[test]
    fn single_runs_never_get_a_verdict() {
        assert_eq!(
            verdict(Metric::AvgFps, &[100.0], &[50.0]),
            Verdict::NeedMoreRuns
        );
        assert_eq!(
            verdict(Metric::AvgFps, &[], &[50.0]),
            Verdict::NotComparable
        );
    }

    #[test]
    fn zero_baselines_do_not_divide_by_zero() {
        let m = compare_metric(Metric::WriteBytes, Some(false), &[0.0; 5], &[0.0; 5]);
        assert_eq!((m.verdict, m.delta_pct), (Verdict::NoRealDifference, None));
        assert_eq!(
            verdict(Metric::WriteBytes, &[0.0; 5], &[10.0; 5]),
            Verdict::BWorse
        );
    }

    #[test]
    fn demo_comparison_is_complete() {
        let (w, a, b) = crate::demo::game();
        let c = compare(&w, &a, &b);
        assert!(c.same_hardware);
        assert_eq!(
            c.headline,
            [
                Metric::AvgFps,
                Metric::Low1Fps,
                Metric::LoadFirstFrame,
                Metric::MemPeak
            ]
        );
        assert_eq!(c.metric(Metric::AvgFps).unwrap().verdict, Verdict::BWorse);
        assert_eq!(
            (c.a.runs.len(), c.b.runs.len()),
            (5, 5),
            "warmups are left out"
        );
        assert!(c.env_diff.iter().any(|d| d.field == "GPU driver"));
        assert!(
            c.warnings
                .iter()
                .any(|w| w.contains("Frame sources differ"))
        );
        assert!(c.a.cdf.len() > 100);
    }

    #[test]
    fn outliers_point_at_the_right_run_when_a_metric_is_missing() {
        let (w, a, mut b) = crate::demo::app();
        let mut runs = b.runs.iter_mut().filter(|r| !r.meta.warmup);
        runs.next().unwrap().meta.metrics.0.remove(&Metric::MemPeak);
        runs.next_back()
            .unwrap()
            .meta
            .metrics
            .set(Metric::MemPeak, 9.0e9);
        let c = compare(&w, &a, &b);
        assert_eq!(
            c.metric(Metric::MemPeak)
                .unwrap()
                .b
                .as_ref()
                .unwrap()
                .outliers,
            [4]
        );
    }

    #[test]
    fn different_hardware_is_called_out() {
        let (w, a, mut b) = crate::demo::game();
        b.fingerprint = HwFingerprint::new("Other CPU", "10de:2684", 32 << 30, "Other board");
        let c = compare(&w, &a, &b);
        assert!(!c.same_hardware && c.warnings[0].starts_with("Different hardware"));
    }
}
