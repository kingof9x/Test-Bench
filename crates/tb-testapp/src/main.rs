//! A predictable program to measure, for tests and for trying TestIng-bench out.

mod frames;
mod load;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "tb-testapp",
    version,
    about = "A predictable program to measure"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Burn CPU, hold memory and write to disk, optionally in child processes.
    Load(load::Args),
    /// Open a small window and present frames at a steady rate (Windows only).
    Frames(frames::Args),
}

fn main() -> std::process::ExitCode {
    match Cli::parse().command {
        Command::Load(a) => load::run(&a),
        Command::Frames(a) => frames::run(&a),
    }
}
