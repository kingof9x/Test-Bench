//! A fixed amount of CPU work, optionally with threads, children, memory and disk writes.

use std::{
    env, fs,
    hint::black_box,
    io::{self, Write},
    path::PathBuf,
    process::{Child, Command, ExitCode, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

const MIB: usize = 1 << 20;
/// Small enough to touch every page on any system.
const PAGE: usize = 4096;
/// Starts the line that tells a parent how much its child has done.
const DONE: &str = "done: ";

#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    /// Amount of CPU work in arbitrary units (roughly 100 = one second on one core). The time taken depends on the machine. Threads share it.
    #[arg(long, default_value_t = 100)]
    pub work: u32,
    /// Instead of a fixed amount of work, keep busy for this many seconds.
    #[arg(long)]
    pub seconds: Option<f64>,
    /// Threads per process.
    #[arg(long, default_value_t = 1)]
    pub threads: u32,
    /// Child processes that each do the same work.
    #[arg(long, default_value_t = 0)]
    pub children: u32,
    /// Memory to allocate and touch, in MB, per process.
    #[arg(long, default_value_t = 0)]
    pub mem_mb: u64,
    /// Data to write to a temporary file, in MB, per process.
    #[arg(long, default_value_t = 0)]
    pub write_mb: u64,
    /// Exit code to finish with.
    #[arg(long, default_value_t = 0)]
    pub exit_code: u8,
}

/// Prints "throughput: <number> units/s" at the end. Units done by children count too.
pub fn run(args: &Args) -> ExitCode {
    match work(args) {
        Ok(()) => ExitCode::from(args.exit_code),
        Err(error) => {
            eprintln!("tb-testapp: {error}");
            ExitCode::FAILURE
        }
    }
}

fn work(args: &Args) -> io::Result<()> {
    let start = Instant::now();
    let limit = match args.seconds {
        Some(seconds) => {
            let time = Duration::try_from_secs_f64(seconds)
                .map_err(|_| io::Error::other("--seconds must be zero or more"))?;
            Limit::Until(start.checked_add(time).unwrap_or(start))
        }
        None => Limit::Units(args.work.into()),
    };
    let threads = args.threads.max(1);
    say(&match args.seconds {
        Some(seconds) => format!("working for {seconds} s on {threads} thread(s)"),
        None => format!("working on {} units with {threads} thread(s)", args.work),
    })?;

    let children: Vec<Child> = (0..args.children)
        .map(|_| start_child(args))
        .collect::<io::Result<_>>()?;
    let memory = touch_memory(args.mem_mb)?;
    write_file(args.write_mb)?;
    let mut units = burn(&limit, threads);
    for child in children {
        units += units_of(child)?;
    }
    // Held until here.
    drop(black_box(memory));

    say(&format!("{DONE}{units} units"))?;
    let elapsed = start.elapsed().as_secs_f64().max(1e-6);
    say(&format!(
        "throughput: {:.2} units/s",
        units as f64 / elapsed
    ))
}

/// Unlike `println!`, does not panic if nobody reads the output any more.
fn say(line: &str) -> io::Result<()> {
    match writeln!(io::stdout().lock(), "{line}") {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error),
        _ => Ok(()),
    }
}

fn start_child(args: &Args) -> io::Result<Child> {
    let mut command = Command::new(env::current_exe()?);
    command.arg("load");
    if let Some(seconds) = args.seconds {
        command.args(["--seconds", &seconds.to_string()]);
    }
    command
        .args(["--work", &args.work.to_string()])
        .args(["--threads", &args.threads.to_string()])
        .args(["--children", "0"])
        .args(["--mem-mb", &args.mem_mb.to_string()])
        .args(["--write-mb", &args.write_mb.to_string()])
        .stdout(Stdio::piped())
        .spawn()
}

fn units_of(child: Child) -> io::Result<u64> {
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "a child failed: {}",
            output.status
        )));
    }
    parse_units(&String::from_utf8_lossy(&output.stdout))
        .ok_or_else(|| io::Error::other("a child did not say how much it did"))
}

fn parse_units(output: &str) -> Option<u64> {
    let line = output.lines().find_map(|line| line.strip_prefix(DONE))?;
    line.split(' ').next()?.parse().ok()
}

fn touch_memory(mb: u64) -> io::Result<Vec<u8>> {
    let bytes = usize::try_from(mb)
        .ok()
        .and_then(|mb| mb.checked_mul(MIB))
        .ok_or_else(|| io::Error::other("--mem-mb is too large"))?;
    let mut memory = Vec::new();
    memory
        .try_reserve_exact(bytes)
        .map_err(|_| io::Error::other(format!("there is not enough memory for {mb} MB")))?;
    memory.resize(bytes, 0u8);
    for page in memory.chunks_mut(PAGE) {
        page[0] = 1;
    }
    Ok(memory)
}

/// Removes the file however the function that made it ends.
struct Removed(PathBuf);

impl Drop for Removed {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn write_file(mb: u64) -> io::Result<()> {
    if mb == 0 {
        return Ok(());
    }
    let path = env::temp_dir().join(format!("tb-testapp-{}.tmp", std::process::id()));
    let mut file = fs::File::create(&path)?;
    let removed = Removed(path);
    let block: Vec<u8> = (0..MIB).map(|i| (i % 251) as u8).collect();
    let result = (0..mb).try_for_each(|_| file.write_all(&block));
    drop(file);
    drop(removed);
    result
}

enum Limit {
    Units(u64),
    Until(Instant),
}

/// Returns the units done by all threads together.
fn burn(limit: &Limit, threads: u32) -> u64 {
    let next = AtomicU64::new(0);
    let done = AtomicU64::new(0);
    let busy = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let more = match limit {
                Limit::Units(units) => index < *units,
                Limit::Until(end) => Instant::now() < *end,
            };
            if !more {
                return;
            }
            black_box(unit(index));
            let done = done.fetch_add(1, Ordering::Relaxed) + 1;
            if let Limit::Units(units) = limit
                && done < *units
                && done * 4 / units != (done - 1) * 4 / units
            {
                let _ = say(&format!("progress: {}%", done * 100 / units));
            }
        }
    };
    thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(busy);
        }
        busy();
    });
    done.into_inner()
}

/// One unit: a chain of multiplications in which each needs the previous result, so the CPU can
/// neither skip nor overlap any. 48 million clock cycles on current CPUs, about 10 ms.
///
/// Written in assembly so that a debug build takes as long as an optimized one.
#[cfg(target_arch = "x86_64")]
fn unit(seed: u64) -> u64 {
    let mut value = seed | 1;
    // SAFETY: works on two registers only and ends once the counter is zero.
    unsafe {
        std::arch::asm!(
            "2:",
            "imul {value}, {value}",
            "imul {value}, {value}",
            "imul {value}, {value}",
            "imul {value}, {value}",
            "dec {count}",
            "jnz 2b",
            value = inout(reg) value,
            count = inout(reg) 4_000_000u64 => _,
            options(nomem, nostack),
        );
    }
    value
}

#[cfg(not(target_arch = "x86_64"))]
fn unit(seed: u64) -> u64 {
    let mut value = seed | 1;
    for _ in 0..4_000_000 {
        value = black_box(value).wrapping_mul(value);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_share_the_units() {
        assert_eq!(burn(&Limit::Units(7), 3), 7);
        assert_eq!(burn(&Limit::Units(0), 2), 0);
    }

    #[test]
    fn stops_in_time() {
        let start = Instant::now();
        let units = burn(&Limit::Until(start + Duration::from_millis(100)), 2);
        assert!(units > 0);
        assert!(start.elapsed() >= Duration::from_millis(100));
    }

    #[test]
    fn reads_what_a_child_did() {
        let output = "progress: 25%\ndone: 40 units\nthroughput: 9.00 units/s\n";
        assert_eq!(parse_units(output), Some(40));
        assert_eq!(parse_units("progress: 25%\n"), None);
    }
}
