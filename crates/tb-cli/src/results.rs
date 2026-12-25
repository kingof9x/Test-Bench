//! `history`, `results`, `report` and `trend`.

use std::{fs, path::Path, path::PathBuf};

use anyhow::{Context, Result, bail};
use tb_core::{CompareInput, Comparison, Metric, Slot, compare};
use tb_store::{SessionEntry, Store};

#[derive(clap::Args)]
pub struct ReportArgs {
    /// Session id, or its first characters. Defaults to the latest
    session: Option<String>,
    /// Compare variant A of the first session with variant A of this one
    #[arg(long, value_name = "SESSION")]
    against: Option<String>,
    /// Where to write it. The ending picks the format: .html, .pdf, .csv or .json
    #[arg(short, long, value_name = "FILE")]
    output: PathBuf,
}

#[derive(clap::Args)]
pub struct ResultsArgs {
    /// Session id, or its first characters. Defaults to the latest
    session: Option<String>,
    /// Compare variant A of the first session with variant A of this one
    #[arg(long, value_name = "SESSION")]
    against: Option<String>,
}

pub fn entry(store: &Store, id: Option<&str>) -> Result<SessionEntry> {
    let found = match id {
        Some(id) => store.session(id).map_err(anyhow::Error::from_boxed)?,
        None => store
            .sessions()
            .map_err(anyhow::Error::from_boxed)?
            .into_iter()
            .next(),
    };
    found.with_context(|| match id {
        Some(id) => format!("There is no session \"{id}\". See: testing-bench history"),
        None => "There are no results yet".into(),
    })
}

/// A and B of one session, or A of two sessions.
pub fn comparison(
    store: &Store,
    session: Option<&str>,
    against: Option<&str>,
) -> Result<Comparison> {
    let first = entry(store, session)?;
    let side = |entry: &SessionEntry, slot: Slot| -> Result<CompareInput> {
        let session = &entry.session;
        let id = match slot {
            Slot::A => Some(&session.variant_a),
            Slot::B => session.variant_b.as_ref(),
        };
        let id =
            id.context("This session has only one variant. Pick a second session with --against")?;
        let label = session
            .workload
            .variant(id)
            .map_or(id.as_str(), |v| v.name.as_str());
        let mut runs = store
            .session_data(&session.id)
            .map_err(anyhow::Error::from_boxed)?;
        runs.retain(|run| run.meta.slot == slot);
        Ok(CompareInput {
            label: label.into(),
            fingerprint: session.fingerprint.clone(),
            runs,
        })
    };
    let a = side(&first, Slot::A)?;
    let b = match against {
        Some(id) => side(&entry(store, Some(id))?, Slot::A)?,
        None => side(&first, Slot::B)?,
    };
    Ok(compare(&first.session.workload, &a, &b))
}

pub fn results(store: &Store, args: &ResultsArgs) -> Result<()> {
    let first = entry(store, args.session.as_deref())?;
    if args.against.is_none() {
        return print(store, &first.session.id);
    }
    print_comparison(&comparison(
        store,
        Some(&first.session.id),
        args.against.as_deref(),
    )?);
    Ok(())
}

pub fn print(store: &Store, session: &str) -> Result<()> {
    let entry = entry(store, Some(session))?;
    if entry.session.variant_b.is_some() {
        print_comparison(&comparison(store, Some(session), None)?);
        return Ok(());
    }
    println!("{}", entry.session.workload_name);
    for metric in Metric::ALL {
        let values: Vec<f64> = entry
            .runs
            .iter()
            .filter(|run| run.usable())
            .filter_map(|run| run.metrics.get(metric))
            .collect();
        if !values.is_empty() {
            println!(
                "  {:<24}{:>14}   varies by {:.1}% over {} runs",
                metric.label(),
                metric.format(tb_core::stats::mean(&values)),
                tb_core::stats::cv_pct(&values),
                values.len()
            );
        }
    }
    Ok(())
}

fn print_comparison(c: &Comparison) {
    println!("{}", c.workload);
    println!("  A  {}  ({} runs)", c.a.label, c.a.runs.len());
    println!("  B  {}  ({} runs)\n", c.b.label, c.b.runs.len());
    println!(
        "  {:<24}{:>14}{:>14}{:>12}   {:<28}Verdict",
        "", "A", "B", "B vs A", "95% interval"
    );
    let mut rows: Vec<_> = c.headline.iter().filter_map(|m| c.metric(*m)).collect();
    rows.extend(c.metrics.iter().filter(|m| !c.headline.contains(&m.metric)));
    for (i, m) in rows.iter().enumerate() {
        if i == c.headline.len() {
            println!();
        }
        let mean = |g: &Option<tb_core::Group>| {
            g.as_ref()
                .map_or_else(|| "—".into(), |g| c.format(m.metric, g.mean))
        };
        println!(
            "  {:<24}{:>14}{:>14}{:>12}   {:<28}{}",
            m.metric.label(),
            mean(&m.a),
            mean(&m.b),
            m.delta_text(),
            m.ci_text(),
            m.verdict_text()
        );
    }
    if !c.warnings.is_empty() {
        println!();
        c.warnings
            .iter()
            .for_each(|warning| println!("  ! {warning}"));
    }
}

pub fn write_report(
    store: &Store,
    session: &str,
    against: Option<&str>,
    file: &Path,
) -> Result<()> {
    let comparison = comparison(store, Some(session), against)?;
    match ending(file).as_str() {
        "csv" => fs::write(file, tb_report::csv(&comparison))?,
        "json" => fs::write(file, tb_report::json(&comparison)?)?,
        "html" | "htm" | "pdf" => write_page(&tb_report::html(&comparison), file)?,
        _ => bail!("end the file name in .html, .pdf, .csv or .json"),
    }
    Ok(())
}

fn ending(file: &Path) -> String {
    let ending = file.extension().and_then(|e| e.to_str());
    ending.unwrap_or_default().to_lowercase()
}

/// Saves a page as it is, or printed to PDF.
pub fn write_page(html: &str, file: &Path) -> Result<()> {
    match ending(file).as_str() {
        "html" | "htm" => fs::write(file, html)?,
        "pdf" => {
            let page =
                std::env::temp_dir().join(format!("testing-bench-{}.html", std::process::id()));
            fs::write(&page, html)?;
            let printed = tb_report::html_to_pdf(&page, file);
            let _ = fs::remove_file(&page);
            printed?;
        }
        _ => bail!("end the file name in .html or .pdf"),
    }
    Ok(())
}

pub fn report(store: &Store, args: &ReportArgs) -> Result<()> {
    let session = entry(store, args.session.as_deref())?.session.id;
    write_report(store, &session, args.against.as_deref(), &args.output)?;
    println!("Saved {}", args.output.display());
    Ok(())
}

pub fn history(store: &Store) -> Result<()> {
    let sessions = store.sessions().map_err(anyhow::Error::from_boxed)?;
    if sessions.is_empty() {
        println!("No results yet.");
        return Ok(());
    }
    println!(
        "{:<10}{:<18}{:<24}{:<36}{:<9}{:<10}{:<7}Status",
        "Session", "Date", "Workload", "Variants", "OS", "Hardware", "Runs"
    );
    for SessionEntry { session, runs } in sessions {
        let name = |id: &str| {
            session
                .workload
                .variant(id)
                .map_or("?", |v| v.name.as_str())
                .to_string()
        };
        let mut variants = name(&session.variant_a);
        let count = |slot| runs.iter().filter(|r| r.usable() && r.slot == slot).count();
        let mut counts = count(Slot::A).to_string();
        if let Some(b) = &session.variant_b {
            variants += &format!(" vs {}", name(b));
            counts += &format!("+{}", count(Slot::B));
        }
        let status = match &session.status {
            tb_core::SessionStatus::Failed(reason) => format!("failed: {reason}"),
            other => format!("{other:?}").to_lowercase(),
        };
        println!(
            "{:<10}{:<18}{:<24}{:<36}{:<9}{:<10}{:<7}{status}",
            &session.id[..8],
            session
                .started_at
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M"),
            cut(&session.workload_name, 23),
            cut(&variants, 35),
            session.os.label(),
            session.fingerprint.short(),
            counts,
        );
    }
    Ok(())
}

fn cut(text: &str, length: usize) -> String {
    if text.chars().count() <= length {
        return text.into();
    }
    text.chars().take(length - 1).chain(['…']).collect()
}
