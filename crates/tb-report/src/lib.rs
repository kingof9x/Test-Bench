//! Single-file HTML reports, plus CSV and JSON.

mod chart;
mod comparison;
mod csv;
mod page;
mod pdf;
mod trend;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tb_core::{Comparison, Metric};

pub use comparison::html;
pub use csv::{csv, runs_csv};
pub use pdf::{find_browser, html_to_pdf};
pub use trend::{TrendFilter, trend_html, trend_points, version_key};

pub fn json(comparison: &Comparison) -> Result<String> {
    Ok(serde_json::to_string_pretty(comparison)?)
}

/// One version of the software in the progress-over-time view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendPoint {
    /// Software version, or the variant name.
    pub label: String,
    pub date: String,
    pub values: Vec<(Metric, Vec<f64>)>,
}
