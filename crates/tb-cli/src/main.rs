mod doctor;
mod library;
mod results;
mod run;
mod session;
mod share;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tb_store::Store;

/// CI sets `TESTING_BENCH_VERSION` so a test build says which commit it came from.
const VERSION: &str = match option_env!("TESTING_BENCH_VERSION") {
    Some(version) => version,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

/// A/B performance testing for software on the same hardware.
#[derive(Parser)]
#[command(name = "testing-bench", version = VERSION)]
struct Cli {
    /// Database file to use, instead of the one in your user data folder
    #[arg(long, value_name = "FILE", global = true)]
    db: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what TestIng-bench detects on this machine, and which tools or permissions are missing
    Doctor,
    /// Run a program once and measure its CPU, memory and I/O, including every process it starts
    Run(run::Args),
    /// Manage the library of things to test
    #[command(subcommand)]
    Workload(library::WorkloadCommand),
    /// Run an A/B comparison and give a verdict
    Compare(session::CompareArgs),
    /// Show the verdicts of a finished comparison again
    Results(results::ResultsArgs),
    /// Save a comparison as an HTML, PDF, CSV or JSON file
    Report(results::ReportArgs),
    /// List every session
    History,
    /// Save sessions to a .tbrun file, to compare them on another machine or system
    Export(share::ExportArgs),
    /// Add the sessions of a .tbrun file to the results here
    Import { file: PathBuf },
    /// Show how the results of a workload changed over time or from version to version
    Trend(share::TrendArgs),
    /// Drop a marker in the session that is running now. Bind a key to this on Linux
    Mark {
        #[arg(default_value = "")]
        label: String,
    },
    /// Collect logs and machine details in a zip file, for finding out why something failed
    Diagnostics {
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Run a session described by a file. Used by the TestIng-bench window
    Session(session::SessionArgs),
}

fn main() {
    let cli = Cli::parse();
    match tb_store::files::start_logging("testing-bench", VERSION) {
        Ok(file) => tracing::debug!(file = %file.display(), "log file"),
        Err(error) => eprintln!("Note: no log file for this session: {error}"),
    }
    let code = execute(cli).unwrap_or_else(|error| {
        tracing::error!("{error:#}");
        eprintln!("Error: {error:#}");
        1
    });
    std::process::exit(code);
}

fn doctor_text() -> String {
    let info = tb_collect::platform::PlatformInfo::detect();
    let checks = tb_collect::checks::all();
    let (sensors, notes) = tb_collect::sensors::Sensors::open();
    doctor::render(VERSION, &info, &checks) + &doctor::render_sensors(&sensors.sources(), &notes)
}

/// Returns the exit code.
fn execute(cli: Cli) -> Result<i32> {
    let db = cli.db;
    let open = || -> Result<Store> {
        let path = match &db {
            Some(path) => path.clone(),
            None => tb_store::files::default_db().map_err(anyhow::Error::from_boxed)?,
        };
        let store = Store::open(&path)
            .map_err(anyhow::Error::from_boxed)
            .with_context(|| format!("could not open the database {}", path.display()))?;
        match store.close_stale_sessions() {
            Ok(0) => {}
            Ok(count) => tracing::warn!(count, "sessions were cut off by a crash or shutdown"),
            Err(error) => tracing::warn!(%error, "could not look for cut-off sessions"),
        }
        Ok(store)
    };
    match cli.command {
        Command::Doctor => {
            print!("{}", doctor_text());
            Ok(0)
        }
        Command::Run(args) => run::run(args, db.clone()).map_err(anyhow::Error::from_boxed),
        Command::Workload(command) => library::run(&open()?, command).map(|()| 0),
        Command::Compare(args) => session::compare(&open()?, args),
        Command::Results(args) => results::results(&open()?, &args).map(|()| 0),
        Command::Report(args) => results::report(&open()?, &args).map(|()| 0),
        Command::History => results::history(&open()?).map(|()| 0),
        Command::Export(args) => share::export(&open()?, &args).map(|()| 0),
        Command::Import { file } => share::import(&open()?, &file).map(|()| 0),
        Command::Trend(args) => share::trend(&open()?, &args).map(|()| 0),
        Command::Mark { label } => share::mark(&label).map(|()| 0),
        Command::Diagnostics { output } => share::diagnostics(output, &doctor_text()).map(|()| 0),
        Command::Session(args) => session::session(&open()?, &args),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
