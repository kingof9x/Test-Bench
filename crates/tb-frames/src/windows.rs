//! Runs PresentMon next to the measured program and reads its output as it comes.

use std::{
    collections::BTreeSet,
    env, fs,
    io::{BufWriter, Read, Write},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{self, Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use tb_core::{Frame, FrameLog, FrameSource};
use windows::Win32::{
    Foundation::HANDLE,
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        Threading::CREATE_NO_WINDOW,
    },
};

use crate::{
    CaptureRequest, FrameCapture, Started, find_presentmon,
    presentmon::{Clock, Lines, Live, Recording},
};

mod etw;

/// How long PresentMon may take until it is capturing. Usually well under half a second.
const START_LIMIT: Duration = Duration::from_secs(5);
/// How long it may take to write out the last frames.
const STOP_LIMIT: Duration = Duration::from_secs(8);
/// Between asking Windows for the events and PresentMon noting that it is recording.
const SETTLE: Duration = Duration::from_millis(50);

pub fn check() -> Result<String> {
    let path = find()?;
    let version = version(&path)?;
    Ok(format!("{version} ({})", path.display()))
}

pub fn start(request: &CaptureRequest) -> Result<Started> {
    let path = find()?;
    let source = version(&path)?;
    for session in etw::stop_abandoned() {
        tracing::info!(session, "stopped a capture left over from an earlier crash");
    }
    let monitor = Monitor::start(&path, &request.work_dir)?;
    tracing::info!(?path, source, session = monitor.session, "capturing frames");
    Ok(Started {
        capture: Box::new(Capture {
            clock: Clock {
                launch: counter(),
                per_second: counts_per_second(),
            },
            monitor,
            version: source.strip_prefix("PresentMon ").map(str::to_owned),
            pids: BTreeSet::new(),
            live: Live::default(),
        }),
        env: Vec::new(),
        source,
    })
}

fn find() -> Result<PathBuf> {
    find_presentmon().context(
        "PresentMon was not found, and frame times need it. Put PresentMon-2.6.1-x64.exe in the same folder as TestIng-bench. It is a free download from github.com/GameTechDev/PresentMon/releases.",
    )
}

/// For example "PresentMon 2.6.1".
fn version(path: &Path) -> Result<String> {
    let output = Command::new(path)
        .arg("--help")
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("PresentMon could not be started from {}", path.display()))?;
    let mut first = None;
    for bytes in [&output.stdout, &output.stderr] {
        let mut lines = Lines::default();
        lines.push(bytes, |line| {
            if first.is_none() && line.starts_with("PresentMon ") {
                first = Some(line.trim().to_owned());
            }
        });
    }
    Ok(first.unwrap_or_else(|| {
        tracing::warn!(?path, "PresentMon did not say which version it is");
        "PresentMon".into()
    }))
}

struct Capture {
    monitor: Monitor,
    clock: Clock,
    version: Option<String>,
    pids: BTreeSet<u32>,
    live: Live,
}

impl FrameCapture for Capture {
    fn launched(&mut self) {
        self.clock.launch = counter();
    }

    fn launched_at(&mut self, started: Instant) {
        let ago = started.elapsed().as_secs_f64();
        self.clock.launch = counter() - (ago * self.clock.per_second) as i64;
    }

    fn poll(&mut self, pids: &[u32]) -> Vec<Frame> {
        self.pids.extend(pids);
        let recording = lock(&self.monitor.recording);
        self.live.next(&recording, &self.pids, self.clock)
    }

    fn finish(mut self: Box<Self>) -> Result<FrameLog> {
        let messages = self.monitor.stop();
        let recording = lock(&self.monitor.recording);
        tracing::info!(
            rows = recording.rows(),
            unreadable = recording.bad_lines,
            pids = ?self.pids,
            messages,
            "frame capture ended"
        );
        if messages.contains("were lost") || messages.contains("overflowed") {
            tracing::warn!(
                messages,
                "PresentMon could not keep up, so some frames are missing"
            );
        }
        let Some(picked) = recording.pick(&self.pids, self.clock) else {
            bail!(self.nothing_captured(&recording, &messages));
        };
        tracing::info!(
            pid = picked.pid,
            app = picked.app,
            frames = picked.frames.len(),
            not_displayed = picked.dropped,
            mode = picked.present_mode,
            "picked the program's frames"
        );
        Ok(FrameLog {
            source: FrameSource::PresentMon,
            source_version: self.version.take(),
            app: picked.app,
            present_mode: picked.present_mode,
            frames: picked.frames,
        })
    }
}

impl Capture {
    fn nothing_captured(&self, recording: &Recording, messages: &str) -> String {
        let mut text = String::from("No frames were recorded for the program. ");
        if self.pids.is_empty() {
            text += "It ended before TestIng-bench could see which processes belong to it. ";
        }
        let others = recording.who_presented(self.clock.launch);
        if others.is_empty() {
            text += "No other program showed any either. Either nothing was drawn on screen, or PresentMon stopped working";
            let messages = messages.trim();
            if messages.is_empty() {
                text += ".";
            } else {
                text += &format!(" (it said: {messages}).");
            }
        } else {
            let shown = others.len().min(5);
            text += &format!(
                "It may not draw with DirectX, OpenGL or Vulkan, may have ended before showing anything, or another program may show the picture, as a launcher does. Meanwhile frames came from: {}.",
                others[..shown].join(", ")
            );
        }
        text
    }
}

/// A running PresentMon. It is closed, along with its trace session, when this is dropped.
struct Monitor {
    child: Child,
    /// Windows closes PresentMon when the last handle to this job is gone, even if we crash.
    _job: Option<OwnedHandle>,
    session: String,
    recording: Arc<Mutex<Recording>>,
    output: Option<JoinHandle<()>>,
    messages: Option<JoinHandle<String>>,
    stopped: bool,
}

impl Monitor {
    fn start(path: &Path, work_dir: &Path) -> Result<Self> {
        let csv = work_dir.join("presentmon.csv");
        let csv = fs::File::create(&csv)
            .with_context(|| format!("The capture file {} could not be made", csv.display()))?;
        let log = work_dir.join("presentmon.log");

        let session = etw::session_name();
        let mut child = Command::new(path)
            .args(["--session_name", &session])
            // The 1.x columns are written as soon as a frame is done. The newer ones wait for the
            // next frame that reaches the screen, which may never come.
            .args(["--output_stdout", "--v1_metrics", "--qpc_time"])
            .args(["--no_track_gpu", "--no_track_input"])
            // Room for programs that run at thousands of frames per second.
            .args(["--set_circular_buffer_size", "8192"])
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("PresentMon could not be started from {}", path.display()))?;
        let job = close_with_us(&child)
            .inspect_err(|error| tracing::warn!(%error, "PresentMon could not be tied to us"))
            .ok();

        let recording = Arc::new(Mutex::new(Recording::default()));
        let output = child.stdout.take().map(|pipe| {
            let recording = Arc::clone(&recording);
            thread::spawn(move || read_output(pipe, csv, &recording))
        });
        let messages = child
            .stderr
            .take()
            .map(|pipe| thread::spawn(move || read_messages(pipe, &log)));
        let mut monitor = Self {
            child,
            _job: job,
            session,
            recording,
            output,
            messages,
            stopped: false,
        };
        monitor.wait_until_capturing()?;
        Ok(monitor)
    }

    fn wait_until_capturing(&mut self) -> Result<()> {
        let started = Instant::now();
        while !etw::capturing(&self.session) {
            if let Some(status) = self.child.try_wait()? {
                self.stopped = true;
                let messages = self.join();
                tracing::warn!(%status, messages, "PresentMon did not start capturing");
                bail!(explain_failure(&messages));
            }
            if started.elapsed() > START_LIMIT {
                let messages = self.stop();
                tracing::warn!(messages, "PresentMon took too long to start");
                bail!(
                    "PresentMon started but was not recording after {} seconds. Try again, and restart the PC if it keeps happening.",
                    START_LIMIT.as_secs()
                );
            }
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(SETTLE);
        tracing::debug!(took = ?started.elapsed(), "PresentMon is capturing");
        Ok(())
    }

    /// Lets PresentMon write what it still has and exit. Returns what it said.
    fn stop(&mut self) -> String {
        if self.stopped {
            return String::new();
        }
        self.stopped = true;
        let started = Instant::now();
        // PresentMon exits by itself once its session has ended.
        let mut asked = etw::stop(&self.session);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    tracing::debug!(%status, took = ?started.elapsed(), "PresentMon exited");
                    break;
                }
                Ok(None) if started.elapsed() < STOP_LIMIT => {
                    thread::sleep(Duration::from_millis(5));
                    // It may not have opened the session yet the first time.
                    asked = asked || etw::stop(&self.session);
                }
                state => {
                    tracing::warn!(?state, "PresentMon did not exit by itself, closing it");
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        self.join()
    }

    fn join(&mut self) -> String {
        if let Some(output) = self.output.take() {
            let _ = output.join();
        }
        let messages = self.messages.take().and_then(|m| m.join().ok());
        messages.unwrap_or_default()
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn explain_failure(messages: &str) -> String {
    if messages.contains("access denied") {
        let user = match (env::var("USERDOMAIN"), env::var("USERNAME")) {
            (Ok(domain), Ok(name)) => format!("{domain}\\{name}"),
            _ => "your-user-name".into(),
        };
        // The group has a different name on Windows in other languages, but always this SID.
        return format!(
            "Windows did not allow PresentMon to record frames. Your account has to be in the \"Performance Log Users\" group. To add it, right-click the Start button, choose \"Terminal (Admin)\", run: Add-LocalGroupMember -SID S-1-5-32-559 -Member \"{user}\" and then sign out of Windows and back in. Running TestIng-bench as administrator works too."
        );
    }
    // Leaves out the warning about not being an administrator, which is always there.
    let error = messages
        .lines()
        .skip_while(|line| !line.starts_with("error"))
        .collect::<Vec<_>>()
        .join(" ");
    let said = if error.is_empty() { messages } else { &error };
    match said.trim() {
        "" => "PresentMon stopped right after starting, without saying why.".into(),
        said => format!("PresentMon could not record frames. It said: {said}"),
    }
}

fn read_output(mut pipe: impl Read, csv: fs::File, recording: &Mutex<Recording>) {
    let mut csv = BufWriter::new(csv);
    let mut lines = Lines::default();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => {
                let mut recording = lock(recording);
                lines.push(&buffer[..length], |line| {
                    recording.line(line);
                    let _ = writeln!(csv, "{line}");
                });
            }
            Err(error) => {
                tracing::warn!(%error, "PresentMon's output could not be read");
                break;
            }
        }
    }
    if let Some(line) = lines.finish() {
        tracing::debug!(line, "PresentMon's last line was cut off");
    }
    if let Err(error) = csv.flush() {
        tracing::warn!(%error, "the raw frame capture could not be saved");
    }
}

fn read_messages(mut pipe: impl Read, log: &Path) -> String {
    let mut bytes = Vec::new();
    let _ = pipe.read_to_end(&mut bytes);
    let mut messages = String::new();
    let mut lines = Lines::default();
    lines.push(&bytes, |line| {
        messages += line;
        messages.push('\n');
    });
    messages += &lines.finish().unwrap_or_default();
    if let Err(error) = fs::write(log, &messages) {
        tracing::warn!(%error, "PresentMon's messages could not be saved");
    }
    messages
}

fn close_with_us(child: &Child) -> windows::core::Result<OwnedHandle> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The new handle is owned by nothing else. The limits have the given size and outlive
    // the call, and the child's handle stays open while `child` is borrowed.
    unsafe {
        let handle = CreateJobObjectW(None, None)?;
        let job = OwnedHandle::from_raw_handle(handle.0);
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        AssignProcessToJobObject(handle, HANDLE(child.as_raw_handle()))?;
        Ok(job)
    }
}

/// The clock that PresentMon's times are on.
fn counter() -> i64 {
    let mut now = 0;
    // SAFETY: Writes to a valid pointer. It cannot fail on any Windows that runs this.
    let _ = unsafe { QueryPerformanceCounter(&mut now) };
    now
}

fn counts_per_second() -> f64 {
    let mut frequency = 0;
    // SAFETY: As above.
    let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
    if frequency > 0 { frequency as f64 } else { 1e7 }
}

fn lock(recording: &Mutex<Recording>) -> MutexGuard<'_, Recording> {
    recording.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Tells captures of the same process apart.
fn next_number() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn our_pid() -> u32 {
    process::id()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_explained() {
        let warning = "warning: PresentMon requires elevated privilege in order to query\n         short-running processes.\n";
        let denied = explain_failure(&format!(
            "{warning}error: failed to start trace session: access denied.\n"
        ));
        assert!(denied.contains("S-1-5-32-559"), "{denied}");
        let other = explain_failure(&format!(
            "{warning}error: failed to start trace session: error code 1450.\n"
        ));
        assert!(other.ends_with("It said: error: failed to start trace session: error code 1450."));
        assert!(explain_failure("").contains("without saying why"));
    }

    #[test]
    fn the_clock_matches_instant() {
        let (before, started) = (counter(), Instant::now());
        thread::sleep(Duration::from_millis(20));
        let counted = (counter() - before) as f64 / counts_per_second();
        assert!((counted - started.elapsed().as_secs_f64()).abs() < 0.002);
    }

    /// A developer's copy is in target/tools.
    fn start_monitor(work_dir: &Path) -> Option<Monitor> {
        let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tools");
        let tool = Some(tools.join("PresentMon-2.6.1-x64.exe")).filter(|tool| tool.is_file());
        let started = find_presentmon()
            .or(tool)
            .context("PresentMon was not found")
            .and_then(|path| Monitor::start(&path, work_dir));
        match started {
            Ok(monitor) => Some(monitor),
            Err(error) => {
                let required = env::var("TESTING_BENCH_REQUIRE_FRAMES").is_ok_and(|v| v == "1");
                assert!(!required, "{error:#}");
                println!("skipped: {error:#}");
                None
            }
        }
    }

    /// Not a test: the crash in the one below.
    #[test]
    #[ignore = "only for cleans_up_after_a_crash"]
    fn crash_while_capturing() {
        let Some(work_dir) = env::var_os("TESTING_BENCH_CRASH_IN") else {
            return;
        };
        if let Some(monitor) = start_monitor(Path::new(&work_dir)) {
            println!("PresentMon is process {}.", monitor.child.id());
            process::abort();
        }
    }

    #[test]
    fn cleans_up_after_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let Some(monitor) = start_monitor(dir.path()) else {
            return;
        };
        let session = monitor.session.clone();
        assert!(etw::sessions().contains(&session));
        drop(monitor);
        assert!(!etw::sessions().contains(&session));

        let mut crash = Command::new(env::current_exe().unwrap());
        let output = crash
            .args(["--ignored", "--nocapture", "crash_while_capturing"])
            .env("TESTING_BENCH_CRASH_IN", dir.path())
            .stderr(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success());
        let output = String::from_utf8(output.stdout).unwrap();
        let (_, pid) = output.split_once("PresentMon is process ").unwrap();
        let (pid, _) = pid.split_once('.').unwrap();

        // PresentMon was closed along with it, but its session is still there.
        let deadline = Instant::now() + Duration::from_secs(5);
        let running = || {
            let list = Command::new("tasklist")
                .args(["/nh", "/fi", &format!("PID eq {pid}")])
                .output();
            String::from_utf8_lossy(&list.unwrap().stdout).contains("PresentMon")
        };
        while running() {
            assert!(Instant::now() < deadline, "PresentMon is still running");
        }
        let stopped = etw::stop_abandoned();
        assert!(!stopped.is_empty());
        assert!(stopped.iter().all(|name| !etw::sessions().contains(name)));
    }
}
