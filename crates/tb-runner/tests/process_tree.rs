//! Launches real process trees and checks the totals. The programs in the tree are this test
//! binary again: `program` below does nothing unless `ROLE` is set.

use std::{
    env, fs,
    hint::black_box,
    process::{Child, Command, Stdio},
    sync::{LazyLock, Mutex, PoisonError, atomic::AtomicBool},
    thread,
    time::Duration,
};

use tb_collect::tree::{Launcher, OwnCpuMeter, own_cpu_time};
use tb_core::{EnvSnapshot, Run, Summary, TreeSource};
use tb_runner::Options;

const ROLE: &str = "TB_TEST_ROLE";
const BURN: Duration = Duration::from_secs(1);
const MIB: usize = 1 << 20;
const MEMORY: usize = 64 * MIB;
const FILE: usize = 8 * MIB;

fn play(role: &str) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--exact", "program", "--quiet"])
        .env(ROLE, role)
        .stdout(Stdio::null());
    command
}

fn start(role: &str) -> Child {
    play(role).spawn().unwrap()
}

#[test]
fn program() {
    let Ok(role) = env::var(ROLE) else { return };
    match role.as_str() {
        "worker" => {
            let memory = black_box(vec![1u8; MEMORY]);
            let file = tempfile::NamedTempFile::new().unwrap();
            fs::write(file.path(), &memory[..FILE]).unwrap();
            assert_eq!(fs::read(file.path()).unwrap().len(), FILE);
            while own_cpu_time().unwrap() < BURN {
                black_box((0..10_000u64).sum::<u64>());
            }
            black_box(&memory);
        }
        // Between two readings at 10 Hz, most of the time.
        "spike" => {
            thread::sleep(Duration::from_millis(30));
            drop(black_box(vec![1u8; MEMORY]));
            thread::sleep(Duration::from_millis(150));
        }
        "parent" => assert!(start("worker").wait().unwrap().success()),
        // The worker's own parent exits at once, so nothing below this process waits for it.
        "grandparent" => {
            assert!(start("abandon").wait().unwrap().success());
            thread::sleep(BURN * 3);
        }
        "abandon" => drop(start("worker")),
        "leave" => drop(start("sleep")),
        "sleep" => thread::sleep(Duration::from_secs(2)),
        "fail" => std::process::exit(7),
        _ => panic!("unknown role {role}"),
    }
}

/// Launchers expect to be the only thing in the process that starts children.
fn run(role: &str, stop_at_exit: bool) -> Run {
    run_at(role, stop_at_exit, tb_runner::DEFAULT_SAMPLE_HZ)
}

fn run_at(role: &str, stop_at_exit: bool, sample_hz: u32) -> Run {
    static LAUNCHER: LazyLock<Mutex<Launcher>> =
        LazyLock::new(|| Mutex::new(Launcher::new().unwrap()));
    let mut launcher = LAUNCHER.lock().unwrap_or_else(PoisonError::into_inner);
    let run = tb_runner::run(
        &mut launcher,
        &mut play(role),
        &Options {
            sample_hz,
            stop_at_exit,
            interrupted: &AtomicBool::new(false),
            on_waiting: &|| {},
        },
        EnvSnapshot::default(),
    )
    .unwrap();

    println!("{role}: {:?} {:?}", run.source, Summary::of(&run));
    if let Some(reason) = launcher.limitation() {
        println!("no cgroup: {reason}");
        assert!(env::var_os("TESTING_BENCH_EXPECT_CGROUP").is_none());
    }
    for pair in run.samples.windows(2) {
        assert!(pair[0].at_us <= pair[1].at_us);
        assert!(pair[0].cpu_user_us <= pair[1].cpu_user_us);
        assert!(pair[0].cpu_system_us <= pair[1].cpu_system_us);
        assert!(pair[0].io_read_bytes <= pair[1].io_read_bytes);
        assert!(pair[0].io_write_bytes <= pair[1].io_write_bytes);
    }
    run
}

fn assert_includes_worker(run: &Run) {
    let summary = Summary::of(run);
    let cpu = (summary.cpu_user + summary.cpu_system).as_secs_f64();
    assert!((0.95..1.6).contains(&cpu), "CPU time was {cpu} s");
    assert!(summary.resident_peak >= MEMORY as u64);
    assert!(summary.io_read >= FILE as u64);
    assert!(summary.io_write >= FILE as u64);
    assert!(summary.io_write < 2 * FILE as u64, "counted twice");
    if run.source == TreeSource::JobObject {
        assert!(summary.private_peak.unwrap() >= MEMORY as u64);
    } else {
        assert!(summary.pss_peak.unwrap() >= MEMORY as u64);
    }
    assert_eq!(run.exit_code, 0);
    assert_eq!(run.left_running, 0);
}

#[test]
fn totals_include_a_child() {
    let run = run("parent", false);
    assert_includes_worker(&run);
    assert_eq!(Summary::of(&run).processes_peak, 2);
}

#[test]
fn totals_include_an_orphan() {
    let run = run("grandparent", false);
    assert_includes_worker(&run);
    assert!(run.wall_time >= BURN * 3);
}

#[test]
fn keeps_measuring_after_a_launcher_exits() {
    let run = run("abandon", false);
    assert_includes_worker(&run);
    assert!(run.program_time < BURN);
    // The worker stops by CPU time, which Windows counts in steps of 15.6 ms. It can reach BURN
    // that much early.
    assert!(run.wall_time >= BURN - Duration::from_millis(32));
}

#[test]
fn can_stop_when_the_launched_program_exits() {
    let run = run("leave", true);
    assert!(run.wall_time < Duration::from_secs(2));
    assert_eq!(run.left_running, 1);

    // What is left over from one run must not count towards the next.
    let next = self::run("fail", false);
    assert_eq!(next.exit_code, 7);
    assert!(next.wall_time < Duration::from_secs(1));
}

#[test]
fn the_os_remembers_a_short_memory_spike() {
    let run = run("spike", false);
    if run.source != TreeSource::Proc {
        assert!(run.os_peak_bytes.unwrap() >= MEMORY as u64);
    }
}

#[test]
fn keeps_up_with_the_highest_rate() {
    let rate = Summary::of(&run_at("sleep", false, 100))
        .sample_rate
        .unwrap();
    assert!((90.0..=101.0).contains(&rate), "{rate} Hz");
}

#[test]
fn meters_its_own_cpu_time() {
    let meter = OwnCpuMeter::start().unwrap();
    let end = own_cpu_time().unwrap() + Duration::from_millis(500);
    while own_cpu_time().unwrap() < end {
        black_box((0..10_000u64).sum::<u64>());
    }
    let used = meter.elapsed().unwrap().as_secs_f64();
    assert!((0.45..0.7).contains(&used), "{used} s");
}

#[test]
fn passes_the_exit_code_on() {
    assert_eq!(run("fail", false).exit_code, 7);
}
