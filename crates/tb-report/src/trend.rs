//! Progress over several versions of one program.

use crate::page::{esc, page, put, runs_text, sd_text, today};
use crate::{TrendPoint, chart};
use tb_core::{Metric, MetricComparison, ThroughputRule, Verdict, compare_metric, stats};

/// The metrics worth a chart, most important first.
const SHOWN: [Metric; 9] = [
    Metric::AvgFps,
    Metric::Low1Fps,
    Metric::FrametimeP99,
    Metric::WallClock,
    Metric::Throughput,
    Metric::LoadFirstFrame,
    Metric::CpuTime,
    Metric::MemPeak,
    Metric::GpuPower,
];

fn values(p: &TrendPoint, m: Metric) -> &[f64] {
    p.values
        .iter()
        .find(|(x, _)| *x == m)
        .map_or(&[], |(_, v)| v.as_slice())
}

fn better(m: Metric, rule: Option<&ThroughputRule>) -> Option<bool> {
    match rule {
        Some(rule) if m == Metric::Throughput => Some(rule.higher_is_better),
        _ => m.higher_is_better(),
    }
}

fn title(m: Metric, rule: Option<&ThroughputRule>) -> String {
    match rule {
        Some(rule) if m == Metric::Throughput && !rule.unit.is_empty() => {
            format!("{} ({})", m.label(), esc(&rule.unit))
        }
        _ => m.label().into(),
    }
}

fn change(
    m: Metric,
    rule: Option<&ThroughputRule>,
    from: &[f64],
    to: &[f64],
) -> Option<MetricComparison> {
    (!from.is_empty() && !to.is_empty()).then(|| compare_metric(m, better(m, rule), from, to))
}

/// Class and words for a change between two versions.
fn words(v: Verdict) -> (&'static str, &'static str) {
    match v {
        Verdict::BBetter => ("good", "✓ better"),
        Verdict::BWorse => ("bad", "✗ worse"),
        Verdict::BHigher => ("plain", "↑ higher"),
        Verdict::BLower => ("plain", "↓ lower"),
        Verdict::NoRealDifference => ("unsure", "= no real difference"),
        Verdict::TooNoisy => ("unsure", "? too noisy to tell"),
        Verdict::NeedMoreRuns => ("unsure", "? not enough runs"),
        Verdict::NotComparable => ("unsure", "—"),
    }
}

fn change_cell(label: &str, c: Option<MetricComparison>) -> String {
    let Some(c) = c else {
        return format!("<td class=\"num\" data-l=\"{label}\">—</td>");
    };
    let (class, text) = words(c.verdict);
    format!(
        "<td class=\"num\" data-l=\"{label}\">{}<small><span class=\"verdict {class}\">{text}</span></small></td>",
        esc(&c.delta_text())
    )
}

/// How a workload's results developed over several versions. `rule` says what its throughput means.
pub fn trend_html(workload: &str, rule: Option<&ThroughputRule>, points: &[TrendPoint]) -> String {
    let mut metrics: Vec<Metric> = SHOWN
        .into_iter()
        .filter(|m| points.iter().any(|p| !values(p, *m).is_empty()))
        .collect();
    // A game's run length is chosen by the tester, so it says nothing about the game.
    if metrics.contains(&Metric::AvgFps) {
        metrics.retain(|m| *m != Metric::WallClock);
    }

    let mut out = String::new();
    put!(
        out,
        "<header><div class=\"eyebrow\">TestIng-bench progress over versions</div><h1>{}</h1>\
         <div class=\"facts\" style=\"margin-top:8px\"><span>{} version{}</span>",
        esc(workload),
        points.len(),
        if points.len() == 1 { "" } else { "s" },
    );
    if let [first, .., last] = points {
        put!(
            out,
            "<span>{} to {}</span>",
            esc(&first.label),
            esc(&last.label)
        );
    }
    put!(out, "<span>Report made {}</span></div></header>\n", today());

    if metrics.is_empty() {
        out.push_str(
            "<div class=\"card answer\"><strong>Nothing to show yet</strong>\
             <p>No finished runs with measurements were found for these versions.</p></div>\n",
        );
        return page(&format!("{workload}: progress"), &out);
    }
    summary(&mut out, points, metrics[0], rule);

    let labels: Vec<&str> = points.iter().map(|p| p.label.as_str()).collect();
    out.push_str("<div class=\"charts\">\n");
    for m in &metrics {
        let v: Vec<&[f64]> = points.iter().map(|p| values(p, *m)).collect();
        put!(
            out,
            "<section class=\"card chart\"><h3>{}</h3><p class=\"sub\">{}</p>{}</section>\n",
            title(*m, rule),
            match better(*m, rule) {
                Some(true) => "Higher is better",
                Some(false) => "Lower is better",
                None => "Neither direction is better in itself",
            },
            chart::trend(*m, &labels, &v)
        );
    }
    out.push_str(
        "</div>\n<p class=\"muted\" style=\"margin-top:8px\">Large dots are the mean of each version, small dots its runs. \
         The band is one standard deviation either side.</p>\n",
    );

    for m in &metrics {
        table(&mut out, points, *m, rule);
    }
    put!(
        out,
        "<div class=\"keep\"><h2>How to read this</h2><div class=\"card notes\"><ul>\
         <li>Better and worse are only claimed when the 95% interval of the change does not include 0 (10,000 resamples). \
         That needs at least {} runs of both versions.</li>\
         <li>Versions tested on different days can also differ because of driver or system updates.</li></ul></div></div>\n",
        stats::MIN_RUNS
    );
    page(&format!("{workload}: progress"), &out)
}

/// Newest against first, for the most important metric.
fn summary(out: &mut String, points: &[TrendPoint], m: Metric, rule: Option<&ThroughputRule>) {
    let measured: Vec<&TrendPoint> = points.iter().filter(|p| !values(p, m).is_empty()).collect();
    let [first, .., last] = measured[..] else {
        return;
    };
    let Some(c) = change(m, rule, values(first, m), values(last, m)) else {
        return;
    };
    let (class, text) = words(c.verdict);
    put!(
        out,
        "<div class=\"card answer {class}\"><strong>{}: {} since {}</strong><p>{} compared with {}: {}, {}.</p></div>\n",
        m.label(),
        esc(&c.delta_text()),
        esc(&first.label),
        esc(&last.label),
        esc(&first.label),
        text,
        if c.ci.is_some() {
            format!("95% {}", esc(&c.ci_text()))
        } else {
            c.ci_text()
        }
    );
}

fn table(out: &mut String, points: &[TrendPoint], m: Metric, rule: Option<&ThroughputRule>) {
    put!(
        out,
        "<div class=\"keep\"><h2>{}</h2><div class=\"card tablecard\"><table class=\"versions stack\"><thead><tr>\
         <th>Version</th><th>Date</th><th class=\"num\">Mean ± SD</th><th class=\"num\">Runs</th>\
         <th class=\"num\">vs previous</th><th class=\"num\">vs first</th></tr></thead><tbody>\n",
        title(m, rule)
    );
    let mut first: Option<&[f64]> = None;
    let mut previous: Option<&[f64]> = None;
    for p in points {
        let v = values(p, m);
        let mean = match v.len() {
            0 => "not measured".to_string(),
            1 => esc(&m.format(v[0])),
            _ => esc(&format!(
                "{} ± {}",
                m.format(stats::mean(v)),
                sd_text(m, stats::std_dev(v))
            )),
        };
        put!(
            out,
            "<tr><td>{}</td><td data-l=\"Date\">{}</td><td class=\"num\" data-l=\"Mean ± SD\">{mean}</td>\
             <td class=\"num\" data-l=\"Runs\" title=\"{}\">{}</td>{}{}</tr>\n",
            esc(&p.label),
            esc(&p.date),
            runs_text(v.len()),
            v.len(),
            change_cell("vs previous", previous.and_then(|x| change(m, rule, x, v))),
            change_cell("vs first", first.and_then(|x| change(m, rule, x, v))),
        );
        if !v.is_empty() {
            first.get_or_insert(v);
            previous = Some(v);
        }
    }
    out.push_str("</tbody></table></div></div>\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(label: &str, fps: &[f64]) -> TrendPoint {
        TrendPoint {
            label: label.into(),
            date: "2026-12-24".into(),
            values: vec![(Metric::AvgFps, fps.to_vec())],
        }
    }

    #[test]
    fn changes_are_against_the_previous_and_the_first_version() {
        let page = trend_html(
            "Game & co",
            None,
            &[
                point("1.0", &[100.0, 100.5, 99.5]),
                point("1.1", &[90.0, 90.5, 89.5]),
                point("<1.2>", &[]),
                point("1.3", &[108.0, 108.5, 107.5]),
            ],
        );
        assert!(page.contains("Game &amp; co") && page.contains("&lt;1.2&gt;"));
        assert!(page.contains("Avg FPS: +8.0% since 1.0"));
        // 1.2 was not measured, so 1.3 is compared with 1.1.
        assert!(page.contains("−10.0%") && page.contains("+20.0%"));
        assert!(!page.contains("://") && !page.contains("NaN"));
    }

    #[test]
    fn empty_and_single_versions_do_not_break() {
        assert!(trend_html("x", None, &[]).contains("Nothing to show yet"));
        let one = trend_html("x", None, &[point("1.0", &[60.0])]);
        assert!(one.contains("60.0") && !one.contains("NaN"));
    }

    #[test]
    fn throughput_uses_the_workloads_own_unit_and_direction() {
        let rule = ThroughputRule {
            pattern: String::new(),
            unit: "s/frame".into(),
            higher_is_better: false,
        };
        let mut points = [point("1", &[]), point("2", &[])];
        points[0].values = vec![(Metric::Throughput, vec![2.0, 2.01, 1.99])];
        points[1].values = vec![(Metric::Throughput, vec![3.0, 3.01, 2.99])];
        let page = trend_html("x", Some(&rule), &points);
        assert!(page.contains("Throughput (s/frame)") && page.contains("✗ worse"));
        assert!(!page.contains("✓ better"));
    }
}
