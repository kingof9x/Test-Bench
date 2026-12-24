//! Launchers, interleaved scheduling, warmup, cooldown and markers.

use std::{
    io,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant, SystemTime},
};

use tb_collect::{
    Collector,
    tree::{self, Launcher, ProcessTree},
};
use tb_core::{EnvSnapshot, Run, Sample};

pub const DEFAULT_SAMPLE_HZ: u32 = 10;

/// How often to check whether the rest of the tree has exited, once the launched program has.
const TREE_POLL: Duration = Duration::from_millis(5);
/// How long the rest of the tree may take before `Options::on_waiting` is called. Helpers often
/// need a moment to shut down.
const WAITING_AFTER: Duration = Duration::from_secs(1);

pub struct Options<'a> {
    pub sample_hz: u32,
    /// Stop measuring when the launched program exits, even if processes it started are running.
    pub stop_at_exit: bool,
    /// Set this to stop waiting for processes that outlive the launched program.
    pub interrupted: &'a AtomicBool,
    /// Called once if the run goes on well after the launched program exited.
    pub on_waiting: &'a dyn Fn(),
}

/// Launches `command` and samples its process tree until every process in it has exited. Nothing
/// is ever killed: processes that are still running when measuring stops early are left alone and
/// counted in `Run::left_running`.
pub fn run(
    launcher: &mut Launcher,
    command: &mut Command,
    options: &Options,
    env: EnvSnapshot,
) -> io::Result<Run> {
    let words = std::iter::once(command.get_program()).chain(command.get_args());
    let words = words
        .map(|word| word.to_string_lossy().into_owned())
        .collect();

    let own_cpu_before = tree::own_cpu_time()?;
    let started_at = SystemTime::now();
    let start = Instant::now();
    let mut tree = launcher.launch(command)?;
    let source = tree.source();

    let interval = Duration::from_secs(1) / options.sample_hz;
    let mut samples = vec![take_sample(&mut tree, Duration::ZERO)?];
    let mut due = interval;
    let mut program_time = None;
    let mut told = false;
    let wall_time = loop {
        let until_due = due.saturating_sub(start.elapsed());
        if let Some(program_time) = program_time {
            let now = start.elapsed();
            if tree.is_empty()? || options.interrupted.load(Ordering::Relaxed) {
                break now;
            }
            if !told && now >= program_time + WAITING_AFTER {
                told = true;
                (options.on_waiting)();
            }
            thread::sleep(until_due.min(TREE_POLL));
        } else if tree.wait(until_due)? {
            let now = start.elapsed();
            program_time = Some(now);
            if options.stop_at_exit || tree.is_empty()? {
                break now;
            }
        }
        let now = start.elapsed();
        if now >= due {
            samples.push(take_sample(&mut tree, now)?);
            // Skip the ticks we were too late for rather than bunching them up.
            while due <= start.elapsed() {
                due += interval;
            }
        }
    };
    samples.push(take_sample(&mut tree, wall_time)?);

    let exit = tree.finish()?;
    Ok(Run {
        started_at,
        command: words,
        wall_time,
        program_time: program_time.unwrap_or(wall_time),
        exit_code: exit.code,
        source,
        sample_hz: options.sample_hz,
        samples,
        cgroup_peak_bytes: exit.cgroup_peak_bytes,
        left_running: exit.left_running,
        own_cpu_time: tree::own_cpu_time()?.saturating_sub(own_cpu_before),
        env,
    })
}

fn take_sample(tree: &mut ProcessTree, at: Duration) -> io::Result<Sample> {
    let mut sample = Sample {
        at_us: at.as_micros() as u64,
        ..Sample::default()
    };
    tree.collect(&mut sample)?;
    Ok(sample)
}
