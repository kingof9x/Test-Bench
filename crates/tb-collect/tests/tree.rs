//! Stops, lists and attaches to real processes. The programs are copies of this test binary under
//! names of their own, so tests that run at the same time do not find each other's processes:
//! `program` below does nothing unless `ROLE` is set.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

use tb_collect::{
    Collector,
    tree::{Launcher, ProcessTree, attach, attach_new, find_processes, own_cpu_time},
};
use tb_core::{Sample, TreeSource};

const ROLE: &str = "TB_TREE_ROLE";
/// Nothing may outlive the tests by much, even if one fails.
const LIFE: Duration = Duration::from_secs(20);
const SOON: Duration = Duration::from_secs(10);
const BURN: Duration = Duration::from_millis(400);
const MEMORY: usize = 32 << 20;

fn role(program: &Path, role: &str) -> Command {
    let mut command = Command::new(program);
    command
        .args(["--exact", "program", "--quiet"])
        .env(ROLE, role)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn burn(time: Duration) {
    let end = own_cpu_time().unwrap() + time;
    while own_cpu_time().unwrap() < end {
        std::hint::black_box((0..10_000u64).sum::<u64>());
    }
}

#[test]
fn program() {
    let Ok(name) = env::var(ROLE) else { return };
    let start = |name| role(&env::current_exe().unwrap(), name).spawn().unwrap();
    match name.as_str() {
        "sleep" => thread::sleep(LIFE),
        "nap" => thread::sleep(Duration::from_millis(700)),
        "family" => {
            let _ = start("parent").wait();
        }
        "parent" => {
            let _ = start("sleep").wait();
        }
        // Starts a child after a while, and exits before it does. The child is then an orphan.
        "late" => {
            thread::sleep(Duration::from_millis(500));
            let _child = start("worker");
            thread::sleep(Duration::from_millis(300));
            std::process::exit(7);
        }
        "worker" => {
            let memory = std::hint::black_box(vec![1u8; MEMORY]);
            burn(BURN);
            thread::sleep(Duration::from_millis(300));
            drop(memory);
        }
        "busy" => burn(LIFE),
        #[cfg(windows)]
        "window" => window::show(true),
        #[cfg(windows)]
        "stubborn" => window::show(false),
        _ => panic!("unknown role {name}"),
    }
}

/// A copy of this program under another name, deleted afterwards.
struct Copy(PathBuf);

impl Copy {
    fn new(name: &str) -> Self {
        let name = format!("{name}{}", std::process::id());
        let path = env::temp_dir().join(name + env::consts::EXE_SUFFIX);
        fs::copy(env::current_exe().unwrap(), &path).unwrap();
        Self(path)
    }

    /// Without `.exe`.
    fn name(&self) -> &str {
        self.0.file_stem().unwrap().to_str().unwrap()
    }

    fn command(&self, name: &str) -> Command {
        role(&self.0, name)
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        // Windows may keep the file in use for a moment after the process has ended.
        for _ in 0..50 {
            if fs::remove_file(&self.0).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// On Linux a launcher expects to be the only thing in the process that starts children, so tests
/// that start any take turns.
fn launcher() -> MutexGuard<'static, Launcher> {
    static LAUNCHER: LazyLock<Mutex<Launcher>> =
        LazyLock::new(|| Mutex::new(Launcher::new().unwrap()));
    LAUNCHER.lock().unwrap_or_else(PoisonError::into_inner)
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < deadline, "still waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn attach_to(name: &str) -> ProcessTree {
    attach(name, SOON, &AtomicBool::new(false)).unwrap()
}

/// Also waits for it, which on Linux only its parent can do.
fn end(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn stops_a_launched_tree_with_a_grandchild() {
    let mut launcher = launcher();
    let program = Copy::new("tbstop");
    let mut tree = launcher.launch(&mut program.command("family")).unwrap();
    until("three processes", || {
        tree.pids().unwrap().len() == 3 && find_processes(program.name()).len() == 3
    });

    let begin = Instant::now();
    tree.stop(Duration::from_secs(8)).unwrap();
    // On Windows nothing here has a window, and on Linux SIGTERM is enough.
    assert!(begin.elapsed() < Duration::from_secs(4));
    assert!(tree.is_empty().unwrap());
    assert!(tree.pids().unwrap().is_empty());
    assert!(tree.processes(4).unwrap().is_empty());
    until("the processes to leave the list", || {
        find_processes(program.name()).is_empty()
    });
    tree.stop(Duration::from_secs(8)).unwrap();

    let exit = tree.finish().unwrap();
    assert_eq!(exit.left_running, 0);
    assert_ne!(exit.code, 0);
}

#[test]
fn stopping_after_everything_exited_is_fine() {
    let mut launcher = launcher();
    let program = Copy::new("tbdone");
    let mut tree = launcher.launch(&mut program.command("nap")).unwrap();
    until("the end", || tree.is_empty().unwrap());
    tree.stop(Duration::from_secs(8)).unwrap();
    assert_eq!(tree.finish().unwrap().code, 0);
}

#[test]
fn lists_what_a_process_uses() {
    let mut launcher = launcher();
    let program = Copy::new("tblist");
    let mut tree = launcher.launch(&mut program.command("busy")).unwrap();
    let cpus = thread::available_parallelism().unwrap().get();
    let one_cpu = 100.0 / cpus as f64;
    let mut table = Vec::new();
    until("a busy process", || {
        thread::sleep(Duration::from_millis(300));
        table = tree.processes(cpus).unwrap();
        table.iter().any(|row| row.cpu_pct > one_cpu * 0.3)
    });
    println!("{table:?}");
    assert_eq!(table.len(), 1);
    assert!(table[0].cpu_pct <= one_cpu * 1.3, "{table:?}");
    assert!(table[0].resident_bytes > 0);
    assert!(table[0].name.starts_with(program.name()));

    let mut sample = Sample::default();
    tree.collect(&mut sample).unwrap();
    println!("{sample:?}");
    assert!(sample.page_faults.unwrap() > 0);
    assert_eq!(sample.context_switches.is_some(), cfg!(target_os = "linux"));
    tree.stop(Duration::from_secs(1)).unwrap();
}

#[test]
fn attaches_and_follows_a_child_that_starts_later() {
    let _turn = launcher();
    let program = Copy::new("TbLateChild");
    let before = Instant::now();
    let mut child = program.command("late").spawn().unwrap();
    // Any case, and `.exe` or not.
    let mut tree = attach_to(&format!("{}.EXE", program.name().to_lowercase()));
    assert_eq!(tree.source(), TreeSource::Attached);
    // Linux knows when a process was created to within 10 ms.
    assert!(tree.started() + Duration::from_millis(30) >= before);
    assert!(tree.started() <= Instant::now());
    assert_eq!(tree.pids().unwrap(), [child.id()]);

    let (mut peak, mut last, mut memory) = (0, Sample::default(), 0);
    while !tree.is_empty().unwrap() {
        let mut sample = Sample {
            at_us: tree.started().elapsed().as_micros() as u64,
            ..Sample::default()
        };
        tree.collect(&mut sample).unwrap();
        assert!(sample.cpu_us() >= last.cpu_us());
        assert!(sample.io_read_bytes >= last.io_read_bytes);
        peak = peak.max(sample.processes);
        memory = memory.max(sample.resident_bytes);
        last = sample;
        if tree.wait(Duration::from_millis(50)).unwrap() {
            // The parent waits for it, as Steam would.
            let _ = child.try_wait();
            thread::sleep(Duration::from_millis(20));
        }
        assert!(before.elapsed() < SOON);
    }
    let mut total = Sample::default();
    tree.collect(&mut total).unwrap();
    println!("{total:?}, up to {peak} processes");
    assert_eq!(peak, 2);
    assert_eq!(total.processes, 0);
    assert!(memory >= MEMORY as u64);
    // Includes the orphan, which has exited by now.
    assert!(total.cpu_us() >= BURN.as_micros() as u64 * 8 / 10);
    assert!(total.page_faults.unwrap() > 0);

    let _ = child.wait();
    let exit = tree.finish().unwrap();
    assert_eq!(exit.code, if cfg!(windows) { 7 } else { 0 });
    assert_eq!(exit.left_running, 0);
}

#[test]
fn stops_an_attached_tree_and_nothing_else() {
    let _turn = launcher();
    let program = Copy::new("tbattachstop");
    let other = program.command("sleep").spawn().unwrap();
    let child = program.command("family").spawn().unwrap();
    let cancelled = AtomicBool::new(false);
    let mut tree = attach_new(program.name(), &[other.id()], SOON, &cancelled).unwrap();
    until("three processes", || tree.pids().unwrap().len() == 3);
    assert!(tree.pids().unwrap().contains(&child.id()));
    assert_eq!(tree.processes(4).unwrap().len(), 3);

    tree.stop(Duration::from_secs(3)).unwrap();
    assert!(tree.is_empty().unwrap());
    tree.stop(Duration::from_secs(3)).unwrap();
    end(child);
    until("only the other to be left", || {
        find_processes(program.name()) == [other.id()]
    });
    end(other);
}

#[test]
fn waits_for_a_program_that_starts_later() {
    let _turn = launcher();
    let program = Copy::new("tbwait");
    let name = program.name().to_string();
    let waiting = thread::spawn(move || attach_to(&name));
    thread::sleep(Duration::from_millis(200));
    let begin = Instant::now();
    let child = program.command("sleep").spawn().unwrap();
    let mut tree = waiting.join().unwrap();
    assert!(tree.started() + Duration::from_millis(30) >= begin);
    tree.stop(Duration::from_secs(1)).unwrap();
    end(child);
}

#[test]
fn gives_up_when_told_or_out_of_time() {
    const NAME: &str = "no-such-program-tb";
    let error = |name, timeout, cancelled| {
        let result = attach(name, timeout, &AtomicBool::new(cancelled));
        result.err().unwrap()
    };
    let late = error(NAME, Duration::from_millis(120), false);
    assert_eq!(late.kind(), std::io::ErrorKind::TimedOut);
    assert!(late.to_string().contains(NAME));
    let stopped = error(NAME, SOON, true);
    assert_eq!(stopped.kind(), std::io::ErrorKind::Interrupted);
    let empty = error("  ", SOON, false);
    assert_eq!(empty.kind(), std::io::ErrorKind::InvalidInput);
    assert!(find_processes(NAME).is_empty());
}

#[cfg(windows)]
#[test]
fn asks_a_window_to_close_before_using_force() {
    let mut launcher = launcher();
    let program = Copy::new("tbwindow");
    let ready = |tree: &mut ProcessTree| {
        until("the window", || {
            tree.pids().unwrap().iter().any(|pid| window::visible(*pid))
        });
    };

    let mut tree = launcher.launch(&mut program.command("window")).unwrap();
    ready(&mut tree);
    tree.stop(SOON).unwrap();
    // It got to choose its own exit code.
    assert_eq!(tree.finish().unwrap().code, 42);

    let mut tree = launcher.launch(&mut program.command("stubborn")).unwrap();
    ready(&mut tree);
    let begin = Instant::now();
    tree.stop(Duration::from_millis(500)).unwrap();
    assert!(begin.elapsed() >= Duration::from_millis(500));
    assert_eq!(tree.finish().unwrap().code, 1);
}

#[cfg(windows)]
mod window {
    use windows::{
        Win32::{
            Foundation::{HWND, LPARAM},
            UI::WindowsAndMessaging::{
                CreateWindowExW, DispatchMessageW, EnumWindows, GetMessageW,
                GetWindowThreadProcessId, IsWindow, IsWindowVisible, MSG, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
            },
        },
        core::{BOOL, w},
    };

    /// A tiny window outside the screen that never takes the focus.
    pub fn show(closes: bool) {
        // SAFETY: a window of a class that Windows provides, used by this thread only.
        unsafe {
            let window = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("tb-collect test"),
                WS_POPUP | WS_VISIBLE,
                -30000,
                -30000,
                10,
                10,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            if !closes {
                std::thread::sleep(super::LIFE);
                return;
            }
            let mut message = MSG::default();
            while IsWindow(Some(window)).as_bool() && GetMessageW(&mut message, None, 0, 0).0 > 0 {
                DispatchMessageW(&message);
            }
        }
        std::process::exit(42);
    }

    pub fn visible(pid: u32) -> bool {
        unsafe extern "system" fn visit(window: HWND, wanted: LPARAM) -> BOOL {
            // SAFETY: `wanted` is the pair passed below.
            unsafe {
                let wanted = &mut *(wanted.0 as *mut (u32, bool));
                let mut pid = 0;
                GetWindowThreadProcessId(window, Some(&mut pid));
                wanted.1 |= pid == wanted.0 && IsWindowVisible(window).as_bool();
            }
            true.into()
        }
        let mut wanted = (pid, false);
        // SAFETY: `visit` matches what is passed to it.
        let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut wanted as isize)) };
        wanted.1
    }
}
