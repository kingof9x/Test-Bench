//! Desktop app: a thin layer over the same crates the CLI uses.
//!
//! Everything that touches the store, files or other processes goes through [`backend::Backend`],
//! so the screens can be tested, and shown in demo mode, with made-up data.

pub mod app;
pub mod backend;
pub mod demo;
pub mod live;
pub mod runner;
pub mod screens;
pub mod text;
pub mod theme;

pub use app::App;

/// CI sets `TESTING_BENCH_VERSION` so a test build says which commit it came from.
pub const VERSION: &str = match option_env!("TESTING_BENCH_VERSION") {
    Some(version) => version,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};
