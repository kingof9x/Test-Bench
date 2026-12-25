//! The A/B comparison report.

use crate::chart;
use crate::page::{esc, page, put, runs_text, sd_text, shorten, today};
use tb_core::stats::{BOOTSTRAP_RESAMPLES, MAX_CI_HALF_WIDTH_PCT, MIN_RUNS, NOISY_CV_PCT};
use tb_core::{
    Comparison, Group, LOWS_DEFINITION, Metric, MetricComparison, Side, Unit, Verdict, format_bytes,
};

/// One comparison as a self-contained page: no network access, prints cleanly to PDF.
pub fn html(c: &Comparison) -> String {
    let mut out = String::new();
    header(&mut out, c);
    answer(&mut out, c);
    cards(&mut out, c);
    warnings(&mut out, c);
    charts(&mut out, c);
    metric_table(&mut out, c);
    environment(&mut out, c);
    notes(&mut out, c);
    page(
        &format!("{}: {} vs {}", c.workload, c.a.label, c.b.label),
        &out,
    )
}

fn header(out: &mut String, c: &Comparison) {
    put!(
        out,
        "<header><div class=\"eyebrow\">TestIng-bench comparison</div><h1>{}</h1><div class=\"versus\">\
         <span class=\"chip a\">A <small>{}</small></span><span class=\"muted\">vs</span>\
         <span class=\"chip b\">B <small>{}</small></span></div><div class=\"facts\">",
        esc(&c.workload),
        esc(&c.a.label),
        esc(&c.b.label),
    );
    let (na, nb) = (c.a.runs.len(), c.b.runs.len());
    if na == nb {
        put!(out, "<span>{} per side</span>", runs_text(na));
    } else {
        put!(
            out,
            "<span>A: {}, B: {}</span>",
            runs_text(na),
            runs_text(nb)
        );
    }
    out.push_str(if c.same_hardware {
        "<span class=\"ok\">Same hardware ✓</span>"
    } else {
        "<span class=\"caution\">⚠ Different hardware</span>"
    });
    let mut dates: Vec<String> = [&c.a, &c.b]
        .into_iter()
        .filter_map(|side| Some(side.tested_at?.format("%Y-%m-%d").to_string()))
        .collect();
    dates.dedup();
    if !dates.is_empty() {
        put!(out, "<span>Tested {}</span>", dates.join(" and "));
    }
    put!(out, "<span>Report made {}</span></div></header>\n", today());
}

fn tone(v: Verdict) -> &'static str {
    match v {
        Verdict::BBetter => "good",
        Verdict::BWorse => "bad",
        Verdict::BHigher | Verdict::BLower => "plain",
        _ => "unsure",
    }
}

fn icon(v: Verdict) -> &'static str {
    match v {
        Verdict::BBetter => "✓ ",
        Verdict::BWorse => "✗ ",
        Verdict::BHigher => "↑ ",
        Verdict::BLower => "↓ ",
        Verdict::NoRealDifference => "= ",
        _ => "? ",
    }
}

fn interval(m: &MetricComparison) -> String {
    let t = m.ci_text();
    t.strip_prefix("CI ").map(str::to_string).unwrap_or(t)
}

fn headline(c: &Comparison) -> Vec<&MetricComparison> {
    c.headline.iter().filter_map(|m| c.metric(*m)).collect()
}

/// The answer in one sentence, then how the other headline numbers fall.
fn answer(out: &mut String, c: &Comparison) {
    let list = headline(c);
    let Some(first) = list.first() else {
        out.push_str(
            "<div class=\"card answer\"><strong>Nothing to compare yet</strong>\
             <p>No finished runs with measurements were found.</p></div>\n",
        );
        return;
    };
    let title = match first.verdict {
        Verdict::NoRealDifference => format!("No real difference in {}", lower(first.metric)),
        Verdict::TooNoisy => format!("Too noisy to tell: {}", lower(first.metric)),
        Verdict::NeedMoreRuns => "Not enough runs for a verdict".to_string(),
        Verdict::NotComparable => format!("Only one side has {}", lower(first.metric)),
        _ => format!(
            "{}: {} {}",
            first.verdict_text(),
            first.delta_text(),
            lower(first.metric)
        ),
    };
    let mut rest = Vec::new();
    for (what, pick) in [
        ("Better", &[Verdict::BBetter][..]),
        ("Worse", &[Verdict::BWorse]),
        ("Higher", &[Verdict::BHigher]),
        ("Lower", &[Verdict::BLower]),
        ("No real difference", &[Verdict::NoRealDifference]),
        (
            "Can't tell yet",
            &[Verdict::TooNoisy, Verdict::NeedMoreRuns],
        ),
    ] {
        let names: Vec<String> = list
            .iter()
            .filter(|m| pick.contains(&m.verdict))
            .map(|m| lower(m.metric))
            .collect();
        if !names.is_empty() {
            rest.push(format!("{what}: {}.", names.join(", ")));
        }
    }
    put!(
        out,
        "<div class=\"card answer {}\"><strong>{}</strong><p>B compared with A. {}</p></div>\n",
        tone(first.verdict),
        esc(&title),
        esc(&rest.join(" "))
    );
}

/// Metric name inside a sentence: "avg FPS", but still "CPU time".
fn lower(m: Metric) -> String {
    let l = m.label();
    let mut c = l.chars();
    match (c.next(), c.clone().next()) {
        (Some(a), Some(b)) if a.is_uppercase() && b.is_lowercase() && m != Metric::SelfCpu => {
            a.to_lowercase().chain(c).collect()
        }
        _ => l.into(),
    }
}

fn mean_text(c: &Comparison, m: Metric, g: Option<&Group>) -> String {
    g.map_or("—".into(), |g| c.format(m, g.mean))
}

/// The workload's own unit goes last: "999.48 ± 5.80 samples/s".
fn mean_sd(c: &Comparison, m: Metric, g: &Group) -> String {
    let unit = if m == Metric::Throughput {
        c.throughput_unit.as_str()
    } else {
        ""
    };
    format!("{} ± {} {unit}", m.format(g.mean), sd_text(m, g.sd))
        .trim_end()
        .to_string()
}

fn cards(out: &mut String, c: &Comparison) {
    let list = headline(c);
    if list.is_empty() {
        return;
    }
    out.push_str("<div class=\"kpis\">\n");
    for m in list {
        put!(
            out,
            "<div class=\"card kpi {t}\"><div class=\"name\">{}</div><div class=\"value\">{}</div>\
             <div class=\"verdict {t}\">{}{}</div><div class=\"ci\">{}</div><div class=\"sides\">\
             <div><span class=\"key a\">A</span> {}</div><div style=\"margin-top:3px\"><span class=\"key b\">B</span> {}</div></div></div>\n",
            m.metric.label(),
            esc(&m.delta_text()),
            icon(m.verdict),
            m.verdict_text(),
            if m.ci.is_some() {
                format!("95% {}", m.ci_text())
            } else {
                m.ci_text()
            },
            esc(&mean_text(c, m.metric, m.a.as_ref())),
            esc(&mean_text(c, m.metric, m.b.as_ref())),
            t = tone(m.verdict),
        );
    }
    out.push_str("</div>\n");
}

fn warnings(out: &mut String, c: &Comparison) {
    if c.warnings.is_empty() {
        return;
    }
    out.push_str("<section class=\"card warnings\"><h2>⚠ Before you trust this</h2><ul>");
    for w in &c.warnings {
        put!(out, "<li>{}</li>", esc(w));
    }
    out.push_str("</ul></section>\n");
}

fn dots(c: &Comparison, side: &Side, m: Metric, g: Option<&Group>) -> Vec<chart::Dot> {
    side.runs
        .iter()
        .enumerate()
        .filter_map(|(i, r)| r.metrics.get(m).map(|v| (i, r, v)))
        .enumerate()
        // Outliers are numbered among the runs that have this metric.
        .map(|(nth, (i, r, value))| chart::Dot {
            order: r.order,
            run: i + 1,
            value,
            text: c.format(m, value),
            outlier: g.is_some_and(|g| g.outliers.contains(&nth)),
        })
        .collect()
}

fn legend(c: &Comparison, line: bool) -> String {
    let mut out = String::from("<div class=\"legend\">");
    for (i, s) in [&c.a, &c.b].into_iter().enumerate() {
        let key = if line {
            format!(
                "<line class=\"line {}\" x1=\"1\" x2=\"13\" y1=\"6\" y2=\"6\"/>",
                ["a", "b"][i]
            )
        } else {
            chart::mark(i, 7.0, 6.0, "")
        };
        put!(
            out,
            "<span><svg viewBox=\"0 0 14 12\" aria-hidden=\"true\">{key}</svg>{} · {}</span>",
            ["A", "B"][i],
            esc(&shorten(&s.label, 34))
        );
    }
    out.push_str("</div>");
    out
}

fn charts(out: &mut String, c: &Comparison) {
    let mut cards = Vec::new();
    if !c.a.cdf.is_empty() || !c.b.cdf.is_empty() {
        let longest = |s: &Side| {
            s.cdf
                .last()
                .map_or("no frames".into(), |p| format!("{:.1} ms", p.0))
        };
        cards.push(format!(
            "<h3>How fast each frame was</h3><p class=\"sub\">A curve further left has faster frames; a steeper curve is smoother. \
             Frames slower than {:.0} ms are off the chart (longest: A {}, B {}).</p>{}{}",
            chart::cdf_end(&c.a.cdf, &c.b.cdf),
            longest(&c.a),
            longest(&c.b),
            legend(c, true),
            chart::cdf(&c.a.cdf, &c.b.cdf)
        ));
    }
    // The first headline metric; without one, the first metric there is.
    if let Some(m) = headline(c).first().copied().or(c.metrics.first()) {
        let sides = [
            dots(c, &c.a, m.metric, m.a.as_ref()),
            dots(c, &c.b, m.metric, m.b.as_ref()),
        ];
        if sides.iter().any(|s| !s.is_empty()) {
            let (svg, shared) = chart::runs(m.metric, &sides, &c.throughput_unit);
            cards.push(format!(
                "<h3>{}, run by run</h3><p class=\"sub\">{} Lines show the mean of each side.</p>{}{svg}",
                m.metric.label(),
                if shared {
                    "Both sides sloping the same way means the machine drifted, for example by heating up."
                } else {
                    "The sides come from separate sessions, so each keeps its own run order."
                },
                legend(c, false),
            ));
        }
    }
    if cards.is_empty() {
        return;
    }
    out.push_str("<div class=\"charts\">\n");
    for card in cards {
        put!(out, "<section class=\"card chart\">{card}</section>\n");
    }
    out.push_str("</div>\n");
}

fn metric_table(out: &mut String, c: &Comparison) {
    if c.metrics.is_empty() {
        return;
    }
    out.push_str(
        "<div class=\"keep\"><h2>All measurements</h2><div class=\"card tablecard\"><table class=\"metrics stack\"><thead><tr>\
         <th>Metric</th><th class=\"num\"><span class=\"key a\">A</span> mean ± SD</th>\
         <th class=\"num\"><span class=\"key b\">B</span> mean ± SD</th><th class=\"num\">Difference</th>\
         <th class=\"num\">95% interval</th><th class=\"num\">p</th><th>Verdict</th></tr></thead><tbody>\n",
    );
    for m in &c.metrics {
        let side = |g: Option<&Group>| {
            let Some(g) = g else { return "—".to_string() };
            let mut s = if g.n > 1 {
                format!(
                    "{}<small{}>varies {:.1}%{}</small>",
                    esc(&mean_sd(c, m.metric, g)),
                    if g.noisy { " class=\"noisy\"" } else { "" },
                    g.cv_pct,
                    if g.noisy { " ⚠ noisy" } else { "" }
                )
            } else {
                format!("{}<small>1 run</small>", esc(&c.format(m.metric, g.mean)))
            };
            if !g.outliers.is_empty() {
                put!(
                    s,
                    "<small class=\"noisy\">{} outlier{}</small>",
                    g.outliers.len(),
                    if g.outliers.len() == 1 { "" } else { "s" }
                );
            }
            s
        };
        put!(
            out,
            "<tr><td>{}</td><td class=\"num\" data-l=\"A\">{}</td><td class=\"num\" data-l=\"B\">{}</td>\
             <td class=\"num\" data-l=\"Difference\">{}</td><td class=\"num\" data-l=\"95% interval\">{}</td>\
             <td class=\"num\" data-l=\"p\">{}</td><td data-l=\"Verdict\"><span class=\"verdict {}\">{}{}</span>{}</td></tr>\n",
            m.metric.label(),
            side(m.a.as_ref()),
            side(m.b.as_ref()),
            esc(&m.delta_text()),
            if m.ci.is_some() {
                esc(&interval(m))
            } else {
                "—".into()
            },
            m.mann_whitney_p.map_or("—".into(), p_text),
            tone(m.verdict),
            icon(m.verdict),
            m.verdict_text(),
            if m.second_check_disagrees() {
                "<small class=\"noisy\">second check disagrees</small>"
            } else {
                ""
            }
        );
    }
    out.push_str("</tbody></table></div></div>\n");
}

fn p_text(p: f64) -> String {
    if p < 0.001 {
        "&lt;0.001".into()
    } else {
        format!("{p:.3}")
    }
}

fn environment(out: &mut String, c: &Comparison) {
    let head = "<table class=\"fields stack\"><thead><tr><th></th><th><span class=\"key a\">A</span></th><th><span class=\"key b\">B</span></th></tr></thead><tbody>\n";
    let row = |out: &mut String, name: &str, a: &str, b: &str| {
        put!(
            out,
            "<tr><td>{}</td><td data-l=\"A\">{}</td><td data-l=\"B\">{}</td></tr>\n",
            esc(name),
            esc(a),
            esc(b)
        );
    };
    out.push_str("<div class=\"keep\"><h2>What differed between the two sides</h2>");
    if c.env_diff.is_empty() {
        out.push_str("<p class=\"muted\">Nothing that TestIng-bench recorded.</p></div>\n");
    } else {
        put!(out, "<div class=\"card tablecard\">{head}");
        for d in &c.env_diff {
            row(out, &d.field, &d.a, &d.b);
        }
        out.push_str("</tbody></table></div></div>\n");
    }

    let facts = |s: &Side| -> Vec<(&'static str, String)> {
        let (e, f) = (&s.env, &s.fingerprint);
        let opt = |v: &Option<String>| v.clone().unwrap_or_default();
        let gpu = if e.gpus.is_empty() {
            f.gpu.clone()
        } else {
            e.gpus.join(" + ")
        };
        vec![
            ("CPU", e.cpu.clone().unwrap_or_else(|| f.cpu.clone())),
            (
                "Logical CPUs",
                e.logical_cpus.map(|n| n.to_string()).unwrap_or_default(),
            ),
            ("GPU", gpu),
            (
                "RAM",
                match (f.ram_gb, e.ram_bytes) {
                    (0, Some(b)) => format_bytes(b as f64),
                    (0, None) => String::new(),
                    (gb, _) => format!("{gb} GB"),
                },
            ),
            ("Board", f.board.clone()),
            ("Hardware fingerprint", f.short()),
            ("OS", opt(&e.os)),
            ("Kernel / build", opt(&e.kernel)),
            ("GPU driver", opt(&e.gpu_driver)),
            ("Runtime", opt(&e.runtime)),
            ("DXVK", opt(&e.dxvk)),
            ("VKD3D-Proton", opt(&e.vkd3d)),
            ("Power profile", opt(&e.power_profile)),
            ("Resolution", opt(&e.resolution)),
            (
                "Refresh rate",
                e.refresh_hz
                    .map(|v| format!("{v:.0} Hz"))
                    .unwrap_or_default(),
            ),
            ("Compositor", opt(&e.compositor)),
            ("Launch", opt(&e.launch)),
            ("Busy in the background", e.background.join(", ")),
        ]
    };
    out.push_str("<div class=\"keep\"><h2>Hardware and system</h2><div class=\"card tablecard\">");
    out.push_str(head);
    let show = |s: &str| {
        if s.is_empty() {
            "—".to_string()
        } else {
            s.to_string()
        }
    };
    for ((name, a), (_, b)) in facts(&c.a).into_iter().zip(facts(&c.b)) {
        let already_shown = c.env_diff.iter().any(|d| d.field == name);
        if already_shown || (a.is_empty() && b.is_empty()) {
            continue;
        }
        if a == b {
            put!(
                out,
                "<tr><td>{name}</td><td colspan=\"2\" data-l=\"Both\">{}</td></tr>\n",
                esc(&a)
            );
        } else {
            row(out, name, &show(&a), &show(&b));
        }
    }
    out.push_str("</tbody></table></div></div>\n");
}

fn notes(out: &mut String, c: &Comparison) {
    out.push_str("<div class=\"keep\"><h2>How to read this</h2><div class=\"card notes\"><ul>\n");
    put!(
        out,
        "<li>The difference is always B minus A. Its 95% interval comes from resampling the runs {} times. \
         If the interval includes 0 there is no real difference, and if it is also wider than ±{:.0}% the result is too noisy to tell. \
         At least {} runs per side are needed.</li>",
        thousands(BOOTSTRAP_RESAMPLES),
        MAX_CI_HALF_WIDTH_PCT,
        MIN_RUNS
    );
    put!(
        out,
        "<li>p is a second, independent check (Mann-Whitney U). Above 0.05 it does not confirm a difference.</li>\
         <li>SD is how much the runs of one side spread around their mean. More than {NOISY_CV_PCT:.0}% of the mean is marked as noisy. \
         Outlier runs are marked, never left out.</li>"
    );
    let has = |m: Metric| c.metric(m).is_some();
    if has(Metric::Low1Fps) || has(Metric::Low01Fps) {
        put!(out, "<li>{}</li>", esc(LOWS_DEFINITION));
    }
    if c.metrics.iter().any(|m| m.metric.unit() == Unit::Bytes) {
        out.push_str(
            "<li>CPU, memory and data numbers cover the program and everything it started.</li>",
        );
    }
    if let Some(m) = c.metric(Metric::SelfCpu) {
        put!(
            out,
            "<li>TestIng-bench itself used {} of the CPU during A and {} during B.</li>",
            mean_text(c, m.metric, m.a.as_ref()),
            mean_text(c, m.metric, m.b.as_ref())
        );
    }
    let source = |s: &Side| {
        s.env
            .frame_source
            .clone()
            .or(s.frame_source.map(|f| f.label().to_string()))
    };
    let (fa, fb) = (source(&c.a), source(&c.b));
    if fa.is_some() || fb.is_some() {
        let none = || "nothing".to_string();
        put!(
            out,
            "<li>Frames were recorded with {} for A and {} for B.</li>",
            esc(&fa.unwrap_or_else(none)),
            esc(&fb.unwrap_or_else(none))
        );
    }
    out.push_str("</ul></div></div>\n");
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tb_core::{CompareInput, compare, demo};

    /// Anything a browser would fetch or run.
    fn assert_self_contained(page: &str) {
        for bad in [
            "http://", "https://", "src=", "href=", "url(", "@import", "<script", "NaN", "inf",
        ] {
            // Tags and styles only: text such as "info" is fine.
            let found = page.split('<').any(|t| {
                let tag = t.split('>').next().unwrap_or("");
                format!("<{tag}").contains(bad) && !(bad == "inf" && tag.contains("content="))
            });
            assert!(!found, "{bad} in the page");
        }
        assert!(!include_str!("page.css").contains("url("));
    }

    #[test]
    fn shows_the_answer_and_the_numbers_behind_it() {
        let (w, a, b) = demo::game();
        let c = compare(&w, &a, &b);
        let page = html(&c);
        assert_self_contained(&page);
        let fps = c.metric(Metric::AvgFps).unwrap();
        for text in [
            format!("B is slower: {} avg FPS", fps.delta_text()),
            fps.ci_text(),
            c.format(Metric::AvgFps, fps.a.as_ref().unwrap().mean),
            "Same hardware".into(),
            "10,000 times".into(),
            "MangoHud".into(),
            "How fast each frame was".into(),
            LOWS_DEFINITION.into(),
        ] {
            assert!(page.contains(&text), "missing: {text}");
        }
        for w in &c.warnings {
            assert!(page.contains(&esc(w)));
        }
    }

    #[test]
    fn names_cannot_inject_markup() {
        let (mut w, mut a, mut b) = demo::app();
        let evil = "<script>alert('x')</script>\"&";
        w.name = evil.into();
        a.label = evil.into();
        b.label = evil.into();
        w.throughput.as_mut().unwrap().unit = evil.into();
        for r in &mut a.runs {
            r.run.env.launch = Some(evil.into());
            r.run.env.background = vec![evil.into()];
        }
        let page = html(&compare(&w, &a, &b));
        assert_self_contained(&page);
        assert!(page.contains("&lt;script&gt;alert(&#39;x&#39;)"));
    }

    #[test]
    fn thin_or_missing_data_still_makes_a_page() {
        let (w, a, b) = demo::app();
        let take = |x: &CompareInput, n: usize| CompareInput {
            runs: x
                .runs
                .iter()
                .filter(|r| !r.meta.warmup)
                .take(n)
                .cloned()
                .collect(),
            ..x.clone()
        };
        let one = html(&compare(&w, &take(&a, 1), &take(&b, 1)));
        assert_self_contained(&one);
        assert!(one.contains("Not enough runs for a verdict"));
        assert!(!one.contains("How fast each frame was"));
        assert!(html(&compare(&w, &take(&a, 5), &take(&b, 0))).contains("Only one side has"));
        assert!(html(&compare(&w, &take(&a, 0), &take(&b, 0))).contains("Nothing to compare yet"));
    }

    #[test]
    fn metric_names_read_well_in_a_sentence() {
        assert_eq!(lower(Metric::AvgFps), "avg FPS");
        assert_eq!(lower(Metric::CpuTime), "CPU time");
        assert_eq!(lower(Metric::Low1Fps), "1% low");
        assert_eq!(thousands(10_000), "10,000");
    }
}
