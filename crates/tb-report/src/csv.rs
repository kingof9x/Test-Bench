//! CSV exports with raw, unrounded numbers (RFC 4180).

use std::borrow::Cow;

use tb_core::{Comparison, Group, Metric, Unit};

fn field(s: &str) -> Cow<'_, str> {
    if s.contains(['"', ',', '\n', '\r']) || s.starts_with(' ') || s.ends_with(' ') {
        Cow::Owned(format!("\"{}\"", s.replace('"', "\"\"")))
    } else {
        Cow::Borrowed(s)
    }
}

fn line(out: &mut String, fields: &[String]) {
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&field(f));
    }
    out.push_str("\r\n");
}

/// The name used in JSON, for example "avg_fps".
fn key<T: serde::Serialize>(v: T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn unit(m: Metric, c: &Comparison) -> &str {
    match m.unit() {
        Unit::Fps => "fps",
        Unit::Ms => "ms",
        Unit::Seconds => "s",
        Unit::Percent => "%",
        Unit::Bytes => "bytes",
        Unit::Watts => "W",
        Unit::Celsius => "degC",
        Unit::PerMinute => "per minute",
        Unit::Count => "count",
        Unit::Custom => &c.throughput_unit,
    }
}

fn number(v: Option<f64>) -> String {
    v.map(|v| v.to_string()).unwrap_or_default()
}

/// One row per metric.
pub fn csv(c: &Comparison) -> String {
    let mut out = String::new();
    let head = "metric,name,unit,a_runs,a_mean,a_sd,a_cv_pct,b_runs,b_mean,b_sd,b_cv_pct,\
                difference,difference_pct,ci95_low,ci95_high,ci95_low_pct,ci95_high_pct,\
                mann_whitney_p,verdict,verdict_text,workload,a_label,b_label";
    line(
        &mut out,
        &head.split(',').map(String::from).collect::<Vec<_>>(),
    );
    let side = |g: Option<&Group>| {
        [
            g.map_or("0".into(), |g| g.n.to_string()),
            number(g.map(|g| g.mean)),
            // One run has no spread to report.
            number(g.filter(|g| g.n > 1).map(|g| g.sd)),
            number(g.filter(|g| g.n > 1).map(|g| g.cv_pct)),
        ]
    };
    for m in &c.metrics {
        let mut row = vec![
            key(m.metric),
            m.metric.label().into(),
            unit(m.metric, c).into(),
        ];
        row.extend(side(m.a.as_ref()));
        row.extend(side(m.b.as_ref()));
        row.extend([
            number(m.delta),
            number(m.delta_pct),
            number(m.ci.map(|i| i.lo)),
            number(m.ci.map(|i| i.hi)),
            number(m.ci_pct.map(|i| i.lo)),
            number(m.ci_pct.map(|i| i.hi)),
            number(m.mann_whitney_p),
            key(m.verdict),
            m.verdict_text().into(),
            c.workload.clone(),
            c.a.label.clone(),
            c.b.label.clone(),
        ]);
        line(&mut out, &row);
    }
    out
}

/// One row per measured run, with every metric that any run has.
pub fn runs_csv(c: &Comparison) -> String {
    let used: Vec<Metric> = c.metrics.iter().map(|m| m.metric).collect();
    let mut out = String::new();
    let mut head: Vec<String> = ["side", "label", "run", "position_in_session", "run_id"]
        .map(String::from)
        .into();
    head.extend(used.iter().map(|m| match unit(*m, c) {
        "" => key(m),
        u => format!("{} ({u})", key(m)),
    }));
    line(&mut out, &head);
    for (name, side) in [("A", &c.a), ("B", &c.b)] {
        for (i, r) in side.runs.iter().enumerate() {
            let mut row = vec![
                name.into(),
                side.label.clone(),
                (i + 1).to_string(),
                r.order.to_string(),
                r.run_id.clone(),
            ];
            row.extend(used.iter().map(|m| number(r.metrics.get(*m))));
            line(&mut out, &row);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_follows_rfc_4180() {
        assert_eq!(field("plain"), "plain");
        assert_eq!(field("a,b"), "\"a,b\"");
        assert_eq!(field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(field("two\nlines"), "\"two\nlines\"");
    }

    #[test]
    fn rows_have_one_field_per_column_and_raw_numbers() {
        let (w, mut a, b) = tb_core::demo::app();
        a.label = "4.3.1, \"nightly\"".into();
        let c = tb_core::compare(&w, &a, &b);
        let text = csv(&c);
        assert_eq!(text.lines().count(), c.metrics.len() + 1);
        assert!(text.contains(",\"4.3.1, \"\"nightly\"\"\",4.3.2\r\n"));
        let wall = c.metric(Metric::WallClock).unwrap();
        let row = text.lines().find(|l| l.starts_with("wall_clock,")).unwrap();
        assert!(row.contains(&wall.a.as_ref().unwrap().mean.to_string()));
        assert!(row.contains(",b_better,B is faster,"), "{row}");

        let runs = runs_csv(&c);
        assert_eq!(runs.lines().count(), 11);
        let head = runs.lines().next().unwrap();
        assert!(head.contains("throughput (samples/s)"), "{head}");
        let last = runs.lines().last().unwrap();
        assert!(last.starts_with("B,4.3.2,5,11,"), "{last}");
        assert_eq!(last.split(',').count(), head.split(',').count());
    }
}
