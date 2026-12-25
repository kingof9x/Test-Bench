//! `export`, `import`, `trend`, `mark` and `diagnostics`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use tb_collect::platform::PlatformInfo;
use tb_core::{Metric, stats};
use tb_report::{TrendFilter, TrendPoint};
use tb_store::Store;

use crate::results;

#[derive(clap::Args)]
pub struct ExportArgs {
    /// Session ids, or their first characters. Defaults to the latest
    sessions: Vec<String>,
    /// File to make, ending in .tbrun
    #[arg(short, long, value_name = "FILE")]
    output: PathBuf,
}

pub fn export(store: &Store, args: &ExportArgs) -> Result<()> {
    let ids = if args.sessions.is_empty() {
        vec![results::entry(store, None)?.session.id]
    } else {
        let ids = args.sessions.iter();
        ids.map(|id| Ok(results::entry(store, Some(id))?.session.id))
            .collect::<Result<_>>()?
    };
    tb_store::bundle::export(store, &ids, &args.output).map_err(anyhow::Error::from_boxed)?;
    println!(
        "Saved {} session(s) to {}",
        ids.len(),
        args.output.display()
    );
    Ok(())
}

pub fn import(store: &Store, file: &Path) -> Result<()> {
    let sessions = tb_store::bundle::import(store, file).map_err(anyhow::Error::from_boxed)?;
    let here = PlatformInfo::detect().fingerprint;
    for session in &sessions {
        let hardware = if session.fingerprint.hash == here.hash {
            "same hardware as this machine"
        } else {
            "different hardware"
        };
        println!(
            "Imported {}  {}  {}  ({hardware})",
            &session.id[..8],
            session.workload_name,
            session.os.label()
        );
    }
    if sessions.is_empty() {
        println!("Nothing new in this file.");
    } else {
        println!("\nCompare two sessions with: testing-bench results SESSION --against SESSION");
    }
    Ok(())
}

#[derive(clap::Args)]
pub struct TrendArgs {
    workload: String,
    /// Only this variant
    #[arg(long)]
    variant: Option<String>,
    /// Combine sessions of the same software version (set with --software-version on a variant)
    #[arg(long)]
    by_version: bool,
    /// Include results from other machines
    #[arg(long)]
    all_machines: bool,
    /// Save as a page or a PDF. The ending picks the format: .html or .pdf
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
}

pub fn trend(store: &Store, args: &TrendArgs) -> Result<()> {
    let sessions = store.sessions().map_err(anyhow::Error::from_boxed)?;
    // Results outlive their workload, so the name comes from the sessions.
    let latest = sessions
        .iter()
        .map(|entry| &entry.session)
        .find(|s| {
            s.workload_name.eq_ignore_ascii_case(&args.workload) || s.workload_id == args.workload
        })
        .with_context(|| format!("There are no results for \"{}\"", args.workload))?;
    let here = PlatformInfo::detect().fingerprint.hash;
    let filter = TrendFilter {
        workload: &latest.workload_id,
        fingerprint: (!args.all_machines).then_some(here.as_str()),
        variant: args.variant.as_deref(),
        by_version: args.by_version,
    };
    let points = tb_report::trend_points(
        sessions.iter().map(|e| (&e.session, e.runs.as_slice())),
        &filter,
        |at| {
            at.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
        },
    );
    if points.is_empty() {
        bail!("There are no finished runs to show. Try --all-machines, or without --by-version");
    }
    print_trend(&points);
    if let Some(file) = &args.output {
        let page = tb_report::trend_html(
            &latest.workload_name,
            latest.workload.throughput.as_ref(),
            &points,
        );
        results::write_page(&page, file)?;
        println!("\nSaved {}", file.display());
    }
    Ok(())
}

fn print_trend(points: &[TrendPoint]) {
    let has = |m: &Metric| points.iter().any(|p| p.values.iter().any(|(v, _)| v == m));
    let wanted = [
        Metric::AvgFps,
        Metric::Low1Fps,
        Metric::Throughput,
        Metric::WallClock,
        Metric::CpuTime,
        Metric::MemPeak,
    ];
    let metrics: Vec<Metric> = wanted.into_iter().filter(has).collect();
    print!("{:<12}{:<28}", "Date", "Version or variant");
    metrics.iter().for_each(|m| print!("{:>22}", m.label()));
    println!();
    for point in points {
        print!("{:<12}{:<28}", point.date, point.label);
        for metric in &metrics {
            let values = point.values.iter().find(|(m, _)| m == metric);
            let text = values.map_or("—".into(), |(m, v)| m.format(stats::mean(v)));
            print!("{text:>22}");
        }
        println!();
    }
}

/// Where `mark` leaves its requests for the running session.
pub fn marker_folder() -> Result<PathBuf> {
    let data = tb_store::files::data_dir().map_err(anyhow::Error::from_boxed)?;
    Ok(data.join("markers"))
}

pub fn mark(label: &str) -> Result<()> {
    tb_runner::hotkey::request_marker(&marker_folder()?, label)
}

pub fn diagnostics(output: Option<PathBuf>, doctor: &str) -> Result<()> {
    let file = output.unwrap_or_else(|| "testing-bench-diagnostics.zip".into());
    tb_store::files::write_diagnostics(&file, doctor).map_err(anyhow::Error::from_boxed)?;
    let shown = fs::canonicalize(&file).unwrap_or(file);
    println!("Saved {}", shown.display());
    println!(
        "It contains file paths and program names from this computer. Look through it before sharing it."
    );
    Ok(())
}
