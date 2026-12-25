//! Markers from another terminal.

use std::{path::Path, process::Command, thread, time::Duration};

fn command(data: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_testing-bench"));
    command.args(args).env("TESTING_BENCH_DATA", data);
    command
}

#[track_caller]
fn run(data: &Path, args: &[&str]) -> String {
    let output = command(data, args).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {text}");
    text.into_owned()
}

#[test]
fn a_marker_from_another_terminal_reaches_the_session() {
    let folder = tempfile::tempdir().unwrap();
    let data = folder.path();
    run(data, &["workload", "add", "Long", "--seconds", "4"]);
    let long = if cfg!(windows) {
        "ping -n 60 127.0.0.1"
    } else {
        "sleep 60"
    };
    run(
        data,
        &["workload", "add-variant", "Long", "v", "--command", long],
    );
    let session = command(
        data,
        &[
            "compare", "Long", "--single", "--warmup", "0", "--runs", "1",
        ],
    )
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .spawn()
    .unwrap();
    // The session takes a moment to start; markers from before a run don't count.
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(700));
        run(data, &["mark", "scene"]);
    }
    let output = session.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}");
    assert!(text.contains(" s: scene"), "{text}");
}
