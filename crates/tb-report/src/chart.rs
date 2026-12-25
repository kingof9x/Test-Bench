//! Small SVG charts. Each is drawn twice, for wide and narrow places, so the text stays readable
//! on a phone and in print; the style sheet shows one of them.

use crate::page::{esc, put, shorten};
use tb_core::{Metric, Unit, stats};

pub struct Size {
    pub w: f64,
    pub h: f64,
    class: &'static str,
}

const WIDE: Size = Size {
    w: 520.0,
    h: 290.0,
    class: "wide",
};
const NARROW: Size = Size {
    w: 340.0,
    h: 260.0,
    class: "narrow",
};

/// Average width of a character at the 12 px chart font.
const CHAR_W: f64 = 6.6;

fn both(describe: &str, draw: impl Fn(&Size) -> String) -> String {
    [WIDE, NARROW]
        .iter()
        .map(|s| {
            format!(
                "<svg class=\"plot {}\" viewBox=\"0 0 {} {}\" role=\"img\" aria-label=\"{}\">{}</svg>\n",
                s.class,
                s.w,
                s.h,
                esc(describe),
                draw(s)
            )
        })
        .collect()
}

/// Divides values into the unit an axis is labelled with.
pub struct Scale {
    pub div: f64,
    /// Empty where the metric name says it all ("Avg FPS").
    pub unit: String,
}

pub fn scale_for(m: Metric, max: f64, throughput_unit: &str) -> Scale {
    let (div, unit) = match m.unit() {
        Unit::Bytes => {
            const K: f64 = 1024.0;
            match max.abs() {
                v if v >= K * K * K => (K * K * K, "GB"),
                v if v >= K * K => (K * K, "MB"),
                v if v >= K => (K, "KB"),
                _ => (1.0, "bytes"),
            }
        }
        Unit::Ms => (1.0, "ms"),
        Unit::Seconds => (1.0, "seconds"),
        Unit::Percent => (1.0, "%"),
        Unit::Watts => (1.0, "W"),
        Unit::Celsius => (1.0, "°C"),
        Unit::Custom => (1.0, throughput_unit),
        Unit::Fps | Unit::PerMinute | Unit::Count => (1.0, ""),
    };
    Scale {
        div,
        unit: unit.into(),
    }
}

impl Scale {
    /// "Peak memory (tree), GB"
    pub fn title(&self, m: Metric) -> String {
        if self.unit.is_empty() {
            m.label().into()
        } else {
            format!("{}, {}", m.label(), self.unit)
        }
    }
}

/// Round tick values covering lo..=hi, and how many decimals they need.
fn ticks(lo: f64, hi: f64, about: usize) -> (Vec<f64>, usize) {
    let span = (hi - lo).max(1e-9);
    let raw = span / about.max(1) as f64;
    let pow = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .map(|k| k * pow)
        .find(|s| *s >= raw * 0.999)
        .unwrap_or(10.0 * pow);
    let first = (lo / step - 1e-6).ceil() as i64;
    let last = (hi / step + 1e-6).floor() as i64;
    let decimals = (0..8)
        .find(|d| {
            let v = step * 10f64.powi(*d);
            (v - v.round()).abs() < 1e-6 * v.max(1.0)
        })
        .unwrap_or(8) as usize;
    ((first..=last).map(|i| i as f64 * step).collect(), decimals)
}

/// Tick text: whole numbers up to 9,999, then "12K" / "3.4M".
fn tick_text(v: f64, decimals: usize) -> String {
    let a = v.abs();
    let short = |v: f64, unit: &str| {
        let s = format!("{v:.2}");
        format!("{}{unit}", s.trim_end_matches('0').trim_end_matches('.'))
    };
    if a >= 1e9 {
        short(v / 1e9, "B")
    } else if a >= 1e6 {
        short(v / 1e6, "M")
    } else if a >= 1e4 {
        short(v / 1e3, "K")
    } else {
        format!("{v:.decimals$}")
    }
}

fn value_text(v: f64) -> String {
    match v.abs() {
        a if a >= 1e4 => tick_text(v, 0),
        a if a >= 1000.0 => format!("{v:.0}"),
        a if a >= 10.0 => format!("{v:.1}"),
        _ => format!("{v:.2}"),
    }
}

/// The value range to draw, with some air. Dots need no zero baseline.
fn padded(values: impl Iterator<Item = f64>) -> (f64, f64) {
    let (lo, hi) = values.fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(v), h.max(v)));
    if lo > hi {
        return (0.0, 1.0);
    }
    let pad = if hi - lo > hi.abs() * 1e-6 {
        (hi - lo) * 0.12
    } else {
        (hi.abs() * 0.05).max(0.5)
    };
    // Never suggest that a value which cannot be negative could be.
    let bottom = if lo >= 0.0 {
        (lo - pad).max(0.0)
    } else {
        lo - pad
    };
    (bottom, hi + pad)
}

/// The plotting area inside a chart.
struct Area {
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
    lo: (f64, f64),
    hi: (f64, f64),
}

impl Area {
    fn x(&self, v: f64) -> f64 {
        self.x0 + (v - self.lo.0) / (self.hi.0 - self.lo.0) * (self.x1 - self.x0)
    }
    fn y(&self, v: f64) -> f64 {
        self.y1 - (v - self.lo.1) / (self.hi.1 - self.lo.1) * (self.y1 - self.y0)
    }

    fn y_axis(&self, out: &mut String, title: &str, text: impl Fn(f64, usize) -> String) {
        let (values, decimals) = ticks(self.lo.1, self.hi.1, 6);
        for v in values {
            let y = self.y(v);
            put!(
                out,
                "<line class=\"grid\" x1=\"{:.1}\" x2=\"{:.1}\" y1=\"{y:.1}\" y2=\"{y:.1}\"/><text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\">{}</text>",
                self.x0,
                self.x1,
                self.x0 - 8.0,
                y + 4.0,
                esc(&text(v, decimals))
            );
        }
        put!(
            out,
            "<text x=\"4\" y=\"12\">{}</text><line class=\"axis\" x1=\"{:.1}\" x2=\"{:.1}\" y1=\"{y:.1}\" y2=\"{y:.1}\"/>",
            esc(title),
            self.x0,
            self.x1,
            y = self.y1
        );
    }

    fn x_title(&self, out: &mut String, title: &str) {
        put!(
            out,
            "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\">{}</text>",
            (self.x0 + self.x1) / 2.0,
            self.y1 + 36.0,
            esc(title)
        );
    }
    fn x_tick(&self, out: &mut String, x: f64, text: &str, full: &str) {
        // Keep a long last label inside the picture.
        let half = text.chars().count() as f64 * CHAR_W / 2.0;
        let x = x.min(self.x1 + 12.0 - half);
        put!(
            out,
            "<text x=\"{x:.1}\" y=\"{:.1}\" text-anchor=\"middle\">{}{}</text>",
            self.y1 + 18.0,
            if text == full {
                String::new()
            } else {
                format!("<title>{}</title>", esc(full))
            },
            esc(text)
        );
    }
}

fn path(points: impl Iterator<Item = (f64, f64)>) -> String {
    let mut d = String::new();
    for (i, (x, y)) in points.enumerate() {
        put!(d, "{}{x:.1} {y:.1}", if i == 0 { "M" } else { "L" });
    }
    d
}

/// A is a circle and B a diamond, so they differ without colour too.
pub fn mark(slot: usize, x: f64, y: f64, title: &str) -> String {
    let t = if title.is_empty() {
        String::new()
    } else {
        format!("<title>{}</title>", esc(title))
    };
    if slot == 0 {
        format!("<circle class=\"dot a\" cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"5\">{t}</circle>")
    } else {
        format!(
            "<path class=\"dot b\" d=\"M{x:.1} {:.1}l6 6l-6 6l-6 -6z\">{t}</path>",
            y - 6.0
        )
    }
}

/// Where the frametime axis ends: 99.5% of the frames, but at most twice the usual frame, or a few
/// hitches would squash everything else.
pub fn cdf_end(a: &[(f64, f64)], b: &[(f64, f64)]) -> f64 {
    let at = |share: f64| {
        [a, b]
            .iter()
            .filter_map(|c| c.iter().find(|p| p.1 >= share))
            .map(|p| p.0)
            .fold(0.0, f64::max)
    };
    at(0.995).min(at(0.5) * 2.0)
}

/// The part of a curve up to `end`, finishing exactly on it.
fn cut_at(curve: &[(f64, f64)], end: f64) -> Vec<(f64, f64)> {
    let inside = curve.iter().take_while(|p| p.0 <= end).count();
    let mut out = curve[..inside].to_vec();
    if let (Some(p), Some(q)) = (out.last().copied(), curve.get(inside)) {
        out.push((end, p.1 + (q.1 - p.1) * (end - p.0) / (q.0 - p.0)));
    }
    out
}

/// Frametime CDF.
pub fn cdf(a: &[(f64, f64)], b: &[(f64, f64)]) -> String {
    let end = cdf_end(a, b);
    let cut = [cut_at(a, end), cut_at(b, end)];
    let (lo, _) = padded(cut.iter().flatten().map(|p| p.0));
    let hi = end.max(lo + 0.5);
    both(
        "Share of frames that were at least this fast, for A and B",
        |s| {
            let area = Area {
                x0: 46.0,
                x1: s.w - 14.0,
                y0: 28.0,
                y1: s.h - 46.0,
                lo: (lo, 0.0),
                hi: (hi, 1.0),
            };
            let mut out = String::new();
            area.y_axis(&mut out, "Share of frames", |v, _| {
                format!("{:.0}%", v * 100.0)
            });
            let (xs, decimals) = ticks(lo, hi, if s.w > 400.0 { 7 } else { 5 });
            for v in xs {
                let t = tick_text(v, decimals);
                area.x_tick(&mut out, area.x(v), &t, &t);
            }
            area.x_title(&mut out, "Frametime, ms (left is faster)");
            for (i, c) in cut.iter().enumerate().filter(|(_, c)| !c.is_empty()) {
                put!(
                    out,
                    "<path class=\"line {}\" d=\"{}\"/>",
                    ["a", "b"][i],
                    path(c.iter().map(|p| (area.x(p.0), area.y(p.1))))
                );
            }
            // Name the curves where they pass 50%, each on its outer side.
            let half = |c: &[(f64, f64)]| c.iter().find(|p| p.1 >= 0.5).map(|p| p.0);
            let (ma, mb) = (half(&cut[0]), half(&cut[1]));
            for (i, own, other) in [(0, ma, mb), (1, mb, ma)] {
                let Some(own) = own else { continue };
                let left = other.is_none_or(|o| own < o || (own == o && i == 0));
                put!(
                    out,
                    "<text class=\"{}\" x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"{}\">{}</text>",
                    ["a", "b"][i],
                    area.x(own) + if left { -10.0 } else { 10.0 },
                    area.y(0.5) + 4.0,
                    if left { "end" } else { "start" },
                    ["A", "B"][i]
                );
            }
            out
        },
    )
}

pub struct Dot {
    pub order: u32,
    /// Number among its own side's runs, from 1.
    pub run: usize,
    pub value: f64,
    pub text: String,
    pub outlier: bool,
}

/// One dot per run, in the order they ran. A slope across the chart means the machine drifted.
/// Returns the chart and whether both sides share one run order.
pub fn runs(m: Metric, sides: &[Vec<Dot>; 2], throughput_unit: &str) -> (String, bool) {
    let all = || sides.iter().flatten();
    let mut orders: Vec<u32> = all().map(|d| d.order).collect();
    orders.sort_unstable();
    let total = orders.len();
    orders.dedup();
    // Runs from two separate sessions reuse the same positions; then only their own order is known.
    let shared = orders.len() == total;
    let slots = if shared {
        total
    } else {
        all().map(|d| d.run).max().unwrap_or(1)
    };
    let (lo, hi) = padded(all().map(|d| d.value));
    let scale = scale_for(m, hi, throughput_unit);
    let (lo, hi) = (lo / scale.div, hi / scale.div);
    let svg = both(&format!("{} of every run, in run order", m.label()), |s| {
        let area = Area {
            x0: 50.0,
            x1: s.w - 64.0,
            y0: 28.0,
            y1: s.h - 46.0,
            lo: (0.5, lo),
            hi: (slots as f64 + 0.5, hi),
        };
        let mut out = String::new();
        area.y_axis(&mut out, &scale.title(m), tick_text);
        let every = (slots as f64 * 24.0 / (area.x1 - area.x0)).ceil().max(1.0) as usize;
        for i in (1..=slots).step_by(every) {
            let t = i.to_string();
            area.x_tick(&mut out, area.x(i as f64), &t, &t);
        }
        area.x_title(
            &mut out,
            if shared {
                "Run order (1 ran first)"
            } else {
                "Run number on each side"
            },
        );

        // Mean lines, named in the right margin and kept apart if they nearly touch.
        let means: Vec<Option<f64>> = sides
            .iter()
            .map(|d| {
                let v: Vec<f64> = d.iter().map(|d| d.value / scale.div).collect();
                (!v.is_empty()).then(|| stats::mean(&v))
            })
            .collect();
        let mut at: Vec<f64> = means.iter().map(|m| m.map_or(0.0, |v| area.y(v))).collect();
        if means[0].is_some() && means[1].is_some() && (at[0] - at[1]).abs() < 15.0 {
            let mid = (at[0] + at[1]) / 2.0;
            let up = if at[0] <= at[1] { 0 } else { 1 };
            at[up] = mid - 7.5;
            at[1 - up] = mid + 7.5;
        }
        for (i, mean) in means.iter().enumerate() {
            let Some(v) = mean else { continue };
            put!(
                out,
                "<line class=\"mean {c}\" x1=\"{:.1}\" x2=\"{:.1}\" y1=\"{y:.1}\" y2=\"{y:.1}\"/><text class=\"v\" x=\"{:.1}\" y=\"{:.1}\"><tspan class=\"{c}\">{}</tspan> {}</text>",
                area.x0,
                area.x1,
                area.x1 + 6.0,
                at[i] + 4.0,
                ["A", "B"][i],
                value_text(*v),
                c = ["a", "b"][i],
                y = area.y(*v),
            );
        }
        let nudge = ((area.x1 - area.x0) / slots as f64 * 0.18).min(8.0);
        for (i, side) in sides.iter().enumerate() {
            for d in side {
                let x = if shared {
                    let at = orders.iter().position(|o| *o == d.order).unwrap_or(0);
                    area.x(at as f64 + 1.0)
                } else {
                    area.x(d.run as f64) + if i == 0 { -nudge } else { nudge }
                };
                let y = area.y(d.value / scale.div);
                let name = format!("Run {} of {}: {}", d.run, ["A", "B"][i], d.text);
                out.push_str(&mark(i, x, y, &name));
                if d.outlier {
                    // Above the dot, unless that would leave the chart.
                    let ty = if y < area.y0 + 16.0 {
                        y + 22.0
                    } else {
                        y - 13.0
                    };
                    put!(
                        out,
                        "<circle class=\"outlier\" cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"9.5\"/><text class=\"w\" x=\"{:.1}\" y=\"{ty:.1}\" text-anchor=\"middle\">outlier</text>",
                        x.clamp(area.x0 + 20.0, area.x1 - 20.0)
                    );
                }
            }
        }
        out
    });
    (svg, shared)
}

/// One metric over several versions: every run, the mean, and a band of one SD either side.
pub fn trend(m: Metric, labels: &[&str], values: &[&[f64]]) -> String {
    struct P {
        at: usize,
        mean: f64,
        sd: f64,
    }
    let points: Vec<P> = values
        .iter()
        .enumerate()
        .filter(|(_, v)| !v.is_empty())
        .map(|(at, v)| P {
            at,
            mean: stats::mean(v),
            sd: stats::std_dev(v),
        })
        .collect();
    let (lo, hi) = padded(
        values
            .iter()
            .flat_map(|v| v.iter().copied())
            .chain(points.iter().flat_map(|p| [p.mean - p.sd, p.mean + p.sd])),
    );
    let scale = scale_for(m, hi, "");
    let (lo, hi) = (lo / scale.div, hi / scale.div);
    let n = labels.len().max(1);
    both(&format!("{} for each version", m.label()), |s| {
        let area = Area {
            x0: 50.0,
            x1: s.w - 12.0,
            y0: 28.0,
            y1: s.h - 30.0,
            lo: (0.5, lo),
            hi: (n as f64 + 0.5, hi),
        };
        let mut out = String::new();
        area.y_axis(&mut out, &scale.title(m), tick_text);

        // Enough room for a useful piece of each name, or name only some versions.
        let slot_w = (area.x1 - area.x0) / n as f64;
        let longest = labels.iter().map(|l| l.chars().count()).max().unwrap_or(1);
        let wanted = longest.clamp(1, 9) as f64 * CHAR_W + 20.0;
        let every = (wanted / slot_w).ceil().max(1.0) as usize;
        let fits = ((slot_w * every as f64 - 20.0) / CHAR_W).floor() as usize;
        // Counted from the end, so the newest version is always named.
        for (i, l) in labels.iter().enumerate() {
            if (n - 1 - i).is_multiple_of(every) {
                area.x_tick(&mut out, area.x(i as f64 + 1.0), &shorten(l, fits), l);
            }
        }

        let x = |p: &P| area.x(p.at as f64 + 1.0);
        let y = |v: f64| area.y(v / scale.div);
        if points.len() > 1 {
            let upper = points.iter().map(|p| (x(p), y(p.mean + p.sd)));
            let lower = points.iter().rev().map(|p| (x(p), y(p.mean - p.sd)));
            put!(
                out,
                "<path class=\"band\" d=\"{}Z\"/><path class=\"line a\" d=\"{}\"/>",
                path(upper.chain(lower)),
                path(points.iter().map(|p| (x(p), y(p.mean))))
            );
        }
        for (i, v) in values.iter().enumerate() {
            for value in *v {
                put!(
                    out,
                    "<circle class=\"run\" cx=\"{:.1}\" cy=\"{:.1}\" r=\"2.5\"/>",
                    area.x(i as f64 + 1.0),
                    y(*value)
                );
            }
        }
        for p in &points {
            let name = format!(
                "{}: {} ± {}",
                labels[p.at],
                m.format(p.mean),
                m.format(p.sd)
            );
            out.push_str(&mark(0, x(p), y(p.mean), &name));
        }
        // Only the ends carry a number; the table has the rest.
        let mut ends: Vec<&P> = points.first().into_iter().collect();
        if points.len() > 1 {
            ends.extend(points.last());
        }
        for p in ends {
            let top = values[p.at].iter().copied().fold(p.mean + p.sd, f64::max);
            put!(
                out,
                "<text class=\"v\" x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\">{}</text>",
                x(p).clamp(area.x0 + 18.0, area.x1 - 18.0),
                (y(top) - 9.0).max(area.y0 - 2.0),
                value_text(p.mean / scale.div)
            );
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_are_round_and_inside_the_range() {
        let (t, d) = ticks(107.3, 118.9, 5);
        assert_eq!(t, vec![107.5, 110.0, 112.5, 115.0, 117.5]);
        assert_eq!(d, 1);
        let (t, d) = ticks(0.0, 1.0, 5);
        assert_eq!((t.len(), d), (6, 1));
        assert_eq!(tick_text(12_500.0, 0), "12.5K");
        assert_eq!(tick_text(1_000_000.0, 0), "1M");
    }

    #[test]
    fn hitches_do_not_stretch_the_frametime_axis() {
        let c = [(8.0, 0.0), (9.0, 0.5), (10.0, 0.9), (40.0, 1.0)];
        assert_eq!(cdf_end(&c, &[]), 18.0);
        let cut = cut_at(&c, 18.0);
        assert_eq!(cut.len(), 4);
        assert_eq!(cut[3].0, 18.0);
        assert!(cut[3].1 > 0.9 && cut[3].1 < 1.0);
        assert!(cut_at(&[], 0.0).is_empty());
    }

    #[test]
    fn a_range_is_never_empty() {
        for v in [vec![], vec![0.0], vec![5.0, 5.0], vec![0.0, 1e-9]] {
            let (lo, hi) = padded(v.iter().copied());
            assert!(hi > lo && lo >= 0.0, "{v:?}");
        }
    }

    #[test]
    fn separate_sessions_are_recognised_by_repeated_positions() {
        let side = |orders: [u32; 2]| {
            orders
                .iter()
                .enumerate()
                .map(|(i, o)| Dot {
                    order: *o,
                    run: i + 1,
                    value: 10.0,
                    text: "10".into(),
                    outlier: i == 0,
                })
                .collect::<Vec<_>>()
        };
        assert!(runs(Metric::AvgFps, &[side([2, 5]), side([3, 4])], "").1);
        let (svg, shared) = runs(Metric::AvgFps, &[side([1, 2]), side([1, 2])], "");
        assert!(!shared && svg.contains("outlier") && !svg.contains("NaN"));
    }
}
