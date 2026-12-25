//! `testing-bench`: the command-line face of TestIng-bench.

use anyhow::Result;
use clap::{Parser, Subcommand};
use tb_collect::platform::PlatformInfo;
use tb_core::format_bytes;

#[derive(Parser)]
#[command(name = "testing-bench", version, about = "A/B performance testing with verdicts you can trust")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what this machine is, and check that everything needed is available.
    Doctor {
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Doctor { json } => doctor(json),
    }
}

fn doctor(json: bool) -> Result<()> {
    let p = PlatformInfo::gather();
    if json {
        println!("{}", serde_json::to_string_pretty(&p)?);
        return Ok(());
    }
    println!("TestIng-bench {}", env!("CARGO_PKG_VERSION"));
    println!("  OS           {} ({})", p.os_name, p.kernel);
    println!("  CPU          {} ({} cores, {} threads)", p.cpu, p.physical_cores, p.logical_cores);
    println!("  RAM          {}", format_bytes(p.ram_bytes as f64));
    if p.gpus.is_empty() {
        println!("  GPU          none found");
    }
    for g in &p.gpus {
        println!("  GPU          {} [{}] driver {}", g.name, g.pci_id, if g.driver.is_empty() { "unknown" } else { &g.driver });
    }
    println!("  Board        {}", if p.board.is_empty() { "unknown" } else { &p.board });
    println!("  Fingerprint  {}", p.fingerprint.short());
    Ok(())
}
