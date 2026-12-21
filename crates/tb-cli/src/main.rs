mod doctor;

use clap::{Parser, Subcommand};

/// CI sets `TESTING_BENCH_VERSION` so a test build says which commit it came from.
const VERSION: &str = match option_env!("TESTING_BENCH_VERSION") {
    Some(version) => version,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

/// A/B performance testing for software on the same hardware.
#[derive(Parser)]
#[command(name = "testing-bench", version = VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show the OS, CPU and GPU that TestIng-bench detects on this machine
    Doctor,
}

fn main() {
    match Cli::parse().command {
        Command::Doctor => print!(
            "{}",
            doctor::render(VERSION, &tb_collect::platform::PlatformInfo::detect())
        ),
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
