//! `mark`: markers from another terminal.

use std::path::PathBuf;

use anyhow::Result;

/// Where `mark` leaves its requests for the running session.
pub fn marker_folder() -> Result<PathBuf> {
    let data = tb_store::files::data_dir().map_err(anyhow::Error::from_boxed)?;
    Ok(data.join("markers"))
}

pub fn mark(label: &str) -> Result<()> {
    tb_runner::hotkey::request_marker(&marker_folder()?, label)
}
