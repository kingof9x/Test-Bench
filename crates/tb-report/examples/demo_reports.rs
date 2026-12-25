//! Writes every kind of report from made-up data, for looking at.
//! cargo run -p tb-report --example demo_reports -- <folder>

use std::path::{Path, PathBuf};

use anyhow::Result;
use tb_core::{CompareInput, Comparison, Metric, compare, demo};
use tb_report::TrendPoint;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .init();
    let dir = PathBuf::from(
        std::env::args()
            .nth(1)
            .unwrap_or_else(|| "target/demo-reports".into()),
    );
    std::fs::create_dir_all(&dir)?;

    let (gw, ga, gb) = demo::game();
    let game = compare(&gw, &ga, &gb);
    save(&dir, "game", &game)?;
    let (aw, aa, ab) = demo::app();
    save(&dir, "app", &compare(&aw, &aa, &ab))?;

    let one = |x: &CompareInput| CompareInput {
        runs: x
            .runs
            .iter()
            .filter(|r| !r.meta.warmup)
            .take(1)
            .cloned()
            .collect(),
        ..x.clone()
    };
    save(&dir, "one-run", &compare(&gw, &one(&ga), &one(&gb)))?;

    // Long names, one side without frames, zero baseline, an outlier, other hardware, two sessions.
    let (mut a, mut b) = (ga.clone(), gb.clone());
    a.label = "Example Game Definitive Edition build 2026.12.24-nightly+abcdef0123456789 <b>debug</b> & \"assertions\"".into();
    b.label = "x".repeat(140);
    b.fingerprint.hash = "0123456789".into();
    for (i, r) in b.runs.iter_mut().enumerate() {
        r.frames = None;
        r.meta.order = i as u32;
        r.meta
            .metrics
            .0
            .retain(|m, _| !matches!(m, Metric::Low1Fps | Metric::FrametimeP99));
        if i == 3 {
            r.meta.metrics.set(Metric::AvgFps, 80.0);
        }
    }
    for (i, r) in a.runs.iter_mut().enumerate() {
        r.meta.order = i as u32;
        r.meta.metrics.set(Metric::LoadFirstFrame, 0.0);
    }
    let mut odd = gw.clone();
    odd.name = "A workload with a remarkably long name that has to wrap somewhere: Example Game, Built-in Benchmark, Ultra preset".into();
    save(&dir, "odd", &compare(&odd, &a, &b))?;

    let versions = [
        "1.0",
        "1.1",
        "1.2-beta",
        "1.2",
        "GE-Proton-experimental-2026-12-20",
    ];
    let points: Vec<TrendPoint> = versions
        .iter()
        .enumerate()
        .map(|(i, v)| point(&game, v, i, 1.0 + [0.0, 0.004, -0.06, 0.05, 0.09][i]))
        .collect();
    let trend = dir.join("trend.html");
    std::fs::write(&trend, tb_report::trend_html("Example Game", None, &points))?;
    tb_report::html_to_pdf(&trend, &dir.join("trend.pdf"))?;
    let many: Vec<TrendPoint> = (0..24)
        .map(|i| point(&game, &format!("2026.{i}.0"), i, 1.0 + 0.01 * i as f64))
        .collect();
    std::fs::write(
        dir.join("trend-many.html"),
        tb_report::trend_html("Example Game", None, &many),
    )?;
    std::fs::write(
        dir.join("trend-one.html"),
        tb_report::trend_html("Example Game", None, &points[..1]),
    )?;
    std::fs::write(
        dir.join("trend-none.html"),
        tb_report::trend_html("Example Game", None, &[]),
    )?;
    println!("{}", dir.display());
    Ok(())
}

fn save(dir: &Path, name: &str, c: &Comparison) -> Result<()> {
    let html = dir.join(format!("{name}.html"));
    std::fs::write(&html, tb_report::html(c))?;
    std::fs::write(dir.join(format!("{name}.csv")), tb_report::csv(c))?;
    std::fs::write(dir.join(format!("{name}-runs.csv")), tb_report::runs_csv(c))?;
    std::fs::write(dir.join(format!("{name}.json")), tb_report::json(c)?)?;
    tb_report::html_to_pdf(&html, &dir.join(format!("{name}.pdf")))
}

/// Side A of a comparison, made `speed` times as fast.
fn point(c: &Comparison, label: &str, i: usize, speed: f64) -> TrendPoint {
    TrendPoint {
        label: label.into(),
        date: format!("2026-{:02}-10", i % 12 + 1),
        values: c
            .metrics
            .iter()
            .map(|m| {
                let k = if m.metric.higher_is_better() == Some(true) {
                    speed
                } else {
                    1.0 / speed
                };
                let v = c.a.runs.iter().filter_map(|r| r.metrics.get(m.metric));
                (m.metric, v.map(|v| v * k).collect())
            })
            .collect(),
    }
}
