//! Captures a real window through PresentMon. Without PresentMon, or without the right to use it,
//! these say so and pass, unless TESTING_BENCH_REQUIRE_FRAMES=1.
#![cfg(windows)]

use std::{
    env,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, SystemTime},
};

use tb_core::{Frame, FrameLog, FrameSource};
use tb_frames::{CaptureRequest, Started};

/// One window at a time, so that the tests do not disturb each other's frame times.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn start(work_dir: &Path) -> Option<Started> {
    static SETUP: OnceLock<()> = OnceLock::new();
    SETUP.get_or_init(|| {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing_subscriber::filter::LevelFilter::DEBUG)
            .with_test_writer()
            .try_init();
        // Where a developer's copy goes.
        let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tools");
        let tool = tools.join("PresentMon-2.6.1-x64.exe");
        if tb_frames::find_presentmon().is_none() && tool.is_file() {
            // SAFETY: Runs once, before any test has started a thread that reads the environment.
            unsafe { env::set_var("TESTING_BENCH_PRESENTMON", tool) };
        }
    });
    let request = CaptureRequest {
        work_dir: work_dir.to_owned(),
    };
    match tb_frames::start(&request) {
        Ok(started) => Some(started),
        Err(error) => {
            let required = env::var("TESTING_BENCH_REQUIRE_FRAMES").is_ok_and(|v| v == "1");
            assert!(!required, "{error:#}");
            println!("skipped: {error:#}");
            None
        }
    }
}

/// Builds the test program and returns where it is.
fn testapp() -> PathBuf {
    let output = Command::new(env!("CARGO"))
        .args(["build", "-p", "tb-testapp", "--message-format=json"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|message| Some(message["executable"].as_str()?.into()))
        .expect("cargo did not say where tb-testapp is")
}

fn launch(app: &Path, args: &str) -> Child {
    Command::new(app)
        .arg("frames")
        .args(args.split(' '))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

fn seconds_since_1970() -> f64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.unwrap().as_secs_f64()
}

fn number(output: &str, label: &str) -> f64 {
    let line = output.lines().find_map(|line| line.strip_prefix(label));
    line.unwrap_or_else(|| panic!("no {label:?} in {output:?}"))
        .trim()
        .parse()
        .unwrap()
}

fn average_fps(log: &FrameLog) -> f64 {
    let total: f64 = log.frames.iter().map(|f| f.ms).sum();
    log.frames.len() as f64 / total * 1000.0
}

#[test]
fn captures_a_window_from_its_first_frame() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let app = testapp();
    let dir = tempfile::tempdir().unwrap();
    let Some(mut started) = start(dir.path()) else {
        return;
    };

    let mut child = launch(
        &app,
        "--fps 60 --seconds 4 --load-seconds 1 --hitch-every 100",
    );
    started.capture.launched();
    let launched = seconds_since_1970();
    let mut live: Vec<Frame> = Vec::new();
    while child.try_wait().unwrap().is_none() {
        live.extend(started.capture.poll(&[child.id()]));
        thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    let live_during_run = live.len();
    let log = started.capture.finish().unwrap();

    let presented = number(&output, "frames presented:");
    let first = number(&output, "first frame at:") - launched;
    // The log starts at the second present, which is the first that has a frame time.
    let recorded_first = log.frames[0].t - log.frames[0].ms / 1000.0;
    let hitches = log.frames.iter().filter(|f| f.ms > 60.0).count();
    println!(
        "{}: {} of {presented} frames, {:.2} FPS, {:?}, {live_during_run} live, {hitches} hitches",
        started.source,
        log.frames.len(),
        average_fps(&log),
        log.present_mode
    );
    println!(
        "first frame: {first:.4} s by the program's clock, {recorded_first:.4} s recorded, {:.2} ms apart",
        (recorded_first - first).abs() * 1000.0
    );

    assert_eq!(log.source, FrameSource::PresentMon);
    assert!(log.app.starts_with("tb-testapp"), "{}", log.app);
    assert!(log.source_version.is_some());
    assert!(log.present_mode.is_some());
    assert!((presented - log.frames.len() as f64).abs() <= 3.0);
    // Two hitches of five frames in four seconds make it slightly less than 60.
    assert!(
        (45.0..=61.0).contains(&average_fps(&log)),
        "{}",
        average_fps(&log)
    );
    assert!(hitches >= 2, "{hitches}");
    assert!(
        (0.99..2.5).contains(&log.frames[0].t),
        "{:?}",
        log.frames[0]
    );
    assert!((recorded_first - first).abs() < 0.025);
    assert!(log.frames.is_sorted_by(|a, b| a.t < b.t));
    // Frames must show up while the program runs, and none may be made up.
    assert!(live_during_run > log.frames.len() / 4, "{live_during_run}");
    assert!(live.iter().all(|f| log.frames.contains(f)));
    assert!(dir.path().join("presentmon.csv").metadata().unwrap().len() > 1000);
}

#[test]
fn says_whose_frames_came_instead() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let app = testapp();
    let dir = tempfile::tempdir().unwrap();
    let Some(mut started) = start(dir.path()) else {
        return;
    };
    let mut child = launch(&app, "--fps 100 --seconds 2 --software");
    started.capture.launched();
    child.wait().unwrap();
    started.capture.poll(&[std::process::id()]);
    let error = started.capture.finish().unwrap_err().to_string();
    println!("{error}");
    assert!(error.contains("tb-testapp.exe ("), "{error}");
}
