use std::{
    env,
    error::Error,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use tb_collect::{platform::PlatformInfo, tree::Launcher};
use tb_core::{EnvSnapshot, Run, Summary, TreeSource};
use tb_runner::Options;
use tb_store::Store;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[derive(clap::Args)]
pub struct Args {
    /// Readings per second
    #[arg(long, value_name = "HZ", default_value_t = tb_runner::DEFAULT_SAMPLE_HZ,
          value_parser = clap::value_parser!(u32).range(1..=100))]
    rate: u32,

    /// Database file to save to, instead of the one in your user data folder
    #[arg(long, value_name = "FILE")]
    db: Option<PathBuf>,

    /// Stop measuring when the program itself exits, even if processes it started are still running
    #[arg(long)]
    stop_at_exit: bool,

    /// The program to run, with its arguments
    #[arg(required = true, trailing_var_arg = true, value_name = "COMMAND")]
    command: Vec<OsString>,
}

/// Returns the exit code of the program that was run.
pub fn run(args: Args) -> Result<i32, Box<dyn Error + Send + Sync>> {
    // Open the database first: a problem with it should not cost a finished run.
    let db = args.db.map_or_else(default_db, Ok)?;
    let store = Store::open(&db)
        .map_err(|error| format!("could not open the database {}: {error}", db.display()))?;

    // Ctrl+C goes to the program as well. Outlive it, so the run is still saved.
    ctrlc::set_handler(|| INTERRUPTED.store(true, Ordering::Relaxed))?;

    let env = environment();
    let mut launcher = Launcher::new()?;
    if let Some(reason) = launcher.limitation() {
        eprintln!("Note: no cgroup for this run, so the totals come from /proc. {reason}");
    }

    let (program, rest) = args.command.split_first().expect("clap requires a command");
    let mut command = Command::new(program);
    command.args(rest);
    let options = Options {
        sample_hz: args.rate,
        stop_at_exit: args.stop_at_exit,
        interrupted: &INTERRUPTED,
        on_waiting: &|| {
            eprintln!(
                "The program has exited, but processes it started are still running. Still \
                 measuring until they exit. Press Ctrl+C to stop now."
            );
        },
    };
    let run = tb_runner::run(&mut launcher, &mut command, &options, env)
        .map_err(|error| format!("could not run {}: {error}", program.to_string_lossy()))?;

    // On stderr, so that redirecting the program's output leaves the summary visible.
    eprint!("\n{}", render(&run));
    let id = store.add_run(&run)?;
    eprintln!("\nSaved as run {id} in {}", db.display());
    Ok(run.exit_code)
}

fn environment() -> EnvSnapshot {
    let info = PlatformInfo::detect();
    EnvSnapshot {
        os: info.os,
        kernel: info.kernel,
        cpu: info.cpu,
        logical_cpus: info.logical_cpus,
        gpus: info.gpus,
    }
}

fn default_db() -> Result<PathBuf, String> {
    let folder = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let data = if cfg!(windows) {
        folder("LOCALAPPDATA")
    } else {
        folder("XDG_DATA_HOME").or_else(|| Some(folder("HOME")?.join(".local/share")))
    };
    data.map(|data| data.join(Path::new("testing-bench").join("runs.db")))
        .ok_or_else(|| "could not find your user data folder; use --db to pick a file".into())
}

fn render(run: &Run) -> String {
    let summary = Summary::of(run);
    let mut out = format!("TestIng-bench run of: {}\n\n", run.command.join(" "));
    let mut row = |label: &str, value: String| out += &format!("{label:<16}{value}\n");

    row("Wall time", seconds(summary.wall_time.as_secs_f64()));
    if run.wall_time - run.program_time >= Duration::from_millis(50) {
        let program = seconds(run.program_time.as_secs_f64());
        row("", format!("{program} until the program itself exited"));
    }
    row("Exit code", exit_code(run.exit_code));
    let tracked = match run.source {
        TreeSource::Cgroup => "cgroup",
        TreeSource::Proc => "/proc",
        TreeSource::JobObject => "Job Object",
    };
    row(
        "Processes",
        format!("up to {} at once ({tracked})", summary.processes_peak),
    );

    let (user, system) = (
        summary.cpu_user.as_secs_f64(),
        summary.cpu_system.as_secs_f64(),
    );
    row(
        "CPU time",
        format!(
            "{} ({} user, {} system)",
            seconds(user + system),
            seconds(user),
            seconds(system)
        ),
    );
    let cpu = |used: f64| match run.env.logical_cpus {
        Some(count) => format!(
            "{:.1}% of the machine ({used:.2} of {count} CPUs)",
            100.0 * used / count as f64
        ),
        None => format!("{used:.2} CPUs"),
    };
    row("CPU average", cpu(summary.cpus_used));
    if let Some(peak) = summary.cpus_used_peak {
        row("CPU peak", format!("{}, busiest second", cpu(peak)));
    }

    let resident = if run.source == TreeSource::JobObject {
        "working set"
    } else {
        "RSS"
    };
    row(
        "Memory",
        format!(
            "{} peak, {} average ({resident}, sampled)",
            bytes(summary.resident_peak),
            bytes(summary.resident_average)
        ),
    );
    if let Some(peak) = summary.pss_peak {
        row(
            "",
            format!("{} peak, shared memory split (PSS)", bytes(peak)),
        );
    }
    if let Some(peak) = summary.private_peak {
        row("", format!("{} peak, private bytes", bytes(peak)));
    }
    if let Some(peak) = run.os_peak_bytes {
        let kind = if run.source == TreeSource::JobObject {
            "committed memory (Job Object)"
        } else {
            "with file cache (cgroup)"
        };
        row("", format!("{} exact peak, {kind}", bytes(peak)));
    }

    row(
        "I/O",
        format!(
            "{} read, {} written",
            bytes(summary.io_read),
            bytes(summary.io_write)
        ),
    );
    if let (Some(read), Some(written)) = (summary.disk_read, summary.disk_write) {
        row(
            "  on disk",
            format!("{} read, {} written", bytes(read), bytes(written)),
        );
    }
    if let Some(rate) = summary.sample_rate {
        row(
            "Sampled",
            format!("{rate:.1} times a second (asked for {})", run.sample_hz),
        );
    }
    row(
        "Own overhead",
        format!("{:.2}% of one CPU", 100.0 * summary.own_cpus_used),
    );

    if summary.unreadable_peak > 0 {
        let (what, why) = if run.source == TreeSource::JobObject {
            ("memory", "Windows refused access to them")
        } else {
            ("I/O", "they run as another user")
        };
        out += &format!(
            "\nWarning: the {what} of up to {} process(es) is missing, because {why}.\n",
            summary.unreadable_peak
        );
    }
    if run.left_running > 0 {
        out += &format!(
            "\nWarning: {} process(es) were still running when measuring stopped. What they did \
             after that is not included.\n",
            run.left_running
        );
    }
    out
}

/// Windows crash codes are only recognisable in hex.
fn exit_code(code: i32) -> String {
    if code < 0 {
        format!("{:#010X}", code as u32).replacen("0X", "0x", 1)
    } else {
        code.to_string()
    }
}

fn seconds(value: f64) -> String {
    format!("{value:.2} s")
}

fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = value as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let decimals = if unit == 0 { 0 } else { 1 };
    format!("{value:.decimals$} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use tb_core::Sample;

    use super::*;

    #[test]
    fn bytes_pick_a_readable_unit() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(10 << 30), "10.0 GiB");
        assert_eq!(bytes(u64::MAX), "16777216.0 TiB");
    }

    #[test]
    fn crash_codes_are_hex() {
        assert_eq!(exit_code(3), "3");
        assert_eq!(exit_code(-1073741510), "0xC000013A");
    }

    #[test]
    fn summary_reads_well() {
        let sample = |at_us, cpu_user_us, resident_bytes| Sample {
            at_us,
            cpu_user_us,
            resident_bytes,
            processes: 3,
            private_bytes: Some(resident_bytes),
            ..Sample::default()
        };
        let run = Run {
            started_at: SystemTime::UNIX_EPOCH,
            command: vec!["7z".into(), "b".into()],
            wall_time: Duration::from_secs(2),
            program_time: Duration::from_millis(500),
            exit_code: 0,
            source: TreeSource::JobObject,
            sample_hz: 1,
            samples: vec![
                sample(0, 0, 1 << 20),
                sample(1_000_000, 3_000_000, 3 << 20),
                sample(2_000_000, 4_000_000, 0),
            ],
            os_peak_bytes: Some(5 << 20),
            left_running: 1,
            own_cpu_time: Duration::from_millis(10),
            env: EnvSnapshot {
                logical_cpus: Some(4),
                ..EnvSnapshot::default()
            },
        };
        assert_eq!(
            render(&run),
            "TestIng-bench run of: 7z b\n\n\
             Wall time       2.00 s\n\
             \x20               0.50 s until the program itself exited\n\
             Exit code       0\n\
             Processes       up to 3 at once (Job Object)\n\
             CPU time        4.00 s (4.00 s user, 0.00 s system)\n\
             CPU average     50.0% of the machine (2.00 of 4 CPUs)\n\
             CPU peak        75.0% of the machine (3.00 of 4 CPUs), busiest second\n\
             Memory          3.0 MiB peak, 2.0 MiB average (working set, sampled)\n\
             \x20               3.0 MiB peak, private bytes\n\
             \x20               5.0 MiB exact peak, committed memory (Job Object)\n\
             I/O             0 B read, 0 B written\n\
             Sampled         0.5 times a second (asked for 1)\n\
             Own overhead    0.50% of one CPU\n\n\
             Warning: 1 process(es) were still running when measuring stopped. What they did \
             after that is not included.\n"
        );
    }
}
