//! `export`, `import` and `mark`.

use std::path::{Path, PathBuf};

use anyhow::Result;
use tb_collect::platform::PlatformInfo;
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

/// Where `mark` leaves its requests for the running session.
pub fn marker_folder() -> Result<PathBuf> {
    let data = tb_store::files::data_dir().map_err(anyhow::Error::from_boxed)?;
    Ok(data.join("markers"))
}

pub fn mark(label: &str) -> Result<()> {
    tb_runner::hotkey::request_marker(&marker_folder()?, label)
}
