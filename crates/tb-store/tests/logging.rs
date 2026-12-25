//! Logging is set up once per process, so it is tested in a child process.

use std::{env, fs, process::Command};

use tb_store::files;

/// Not a test by itself: the child process.
#[test]
#[ignore = "helper"]
fn helper_that_logs_and_panics() {
    let first = files::start_logging("my program", "1.2.3").unwrap();
    let second = files::start_logging("other", "1.2.3").unwrap();
    assert_eq!(first, second);
    tracing::debug!(target: "tb_runner::session", "detail of ours");
    tracing::debug!(target: "some_library", "detail of theirs");
    tracing::info!(target: "some_library", "news of theirs");
    let _ = std::thread::Builder::new()
        .name("worker".into())
        .spawn(|| panic!("something broke"))
        .unwrap()
        .join();
    // No destructors, like a crash.
    std::process::exit(3);
}

fn run(level: Option<&str>) -> (String, String) {
    let data = tempfile::tempdir().unwrap();
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args(["--exact", "helper_that_logs_and_panics"])
        .args(["--ignored", "--nocapture"])
        .env("TESTING_BENCH_DATA", data.path())
        .env_remove("TESTING_BENCH_LOG");
    if let Some(level) = level {
        child.env("TESTING_BENCH_LOG", level);
    }
    let output = child.output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let logs: Vec<_> = fs::read_dir(data.path().join("logs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(logs.len(), 1);
    let name = logs[0].file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("my_program-2") && name.ends_with(".log"));
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (fs::read_to_string(&logs[0]).unwrap(), stderr)
}

#[test]
fn a_log_explains_what_happened_even_after_a_crash() {
    let (log, stderr) = run(None);
    println!("{log}");
    let mut lines = log.lines();
    assert!(lines.next().unwrap().starts_with("my program 1.2.3 on "));
    assert!(
        lines
            .next()
            .unwrap()
            .contains("helper_that_logs_and_panics")
    );
    assert!(lines.next().unwrap().starts_with("data folder: "));
    let detail = log.lines().find(|l| l.contains("detail of ours")).unwrap();
    let time = detail.split_whitespace().next().unwrap();
    assert!(time.len() == "2026-01-01T00:00:00.000Z".len() && time.ends_with('Z'));
    assert!(log.contains("news of theirs") && !log.contains("detail of theirs"));
    for part in ["ERROR", "worker", "logging.rs", "something broke", "0: "] {
        assert!(log.contains(part), "no {part}");
    }
    assert!(stderr.contains("something broke"));
}

#[test]
fn the_level_can_be_changed() {
    let (log, _) = run(Some("error"));
    assert!(!log.contains("news") && log.contains("something broke"));
    let (log, _) = run(Some("debug"));
    assert!(log.contains("detail of theirs"));
    let (log, _) = run(Some("tb_runner=nonsense"));
    assert!(log.contains("TESTING_BENCH_LOG is not valid") && log.contains("detail of ours"));
}
