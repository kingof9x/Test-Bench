//! Sharing results between machines, progress over time, markers and diagnostics.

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

/// A workload "Short" with one variant per software version.
fn library(data: &Path) {
    run(data, &["workload", "add", "Short"]);
    for version in ["1.9", "1.10"] {
        let command = format!("echo {version}");
        run(
            data,
            &[
                "workload",
                "add-variant",
                "Short",
                version,
                "--command",
                &command,
                "--software-version",
                version,
            ],
        );
    }
}

#[test]
fn sessions_travel_between_machines_and_build_a_trend() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (here, there) = (here.path(), there.path());
    library(here);
    for variant in ["1.10", "1.9"] {
        run(
            here,
            &[
                "compare",
                "Short",
                "-a",
                variant,
                "--single",
                "--cooldown",
                "0",
                "--runs",
                "3",
                "--warmup",
                "0",
            ],
        );
    }
    let history = run(here, &["history"]);
    let ids: Vec<&str> = history
        .lines()
        .skip(1)
        .map(|line| line.split(' ').next().unwrap())
        .collect();
    let [newest, oldest] = ids[..] else {
        panic!("{history}")
    };

    let file = here.join("both.tbrun");
    let file = file.to_str().unwrap();
    run(here, &["export", oldest, newest, "-o", file]);
    let imported = run(there, &["import", file]);
    assert_eq!(imported.matches("same hardware").count(), 2, "{imported}");
    let results = run(there, &["results", oldest, "--against", newest]);
    assert!(
        results.contains("A  1.10") && results.contains("B  1.9"),
        "{results}"
    );

    let page = there.join("trend.html");
    let trend = run(
        there,
        &[
            "trend",
            "short",
            "--by-version",
            "-o",
            page.to_str().unwrap(),
        ],
    );
    let at = |version: &str| trend.find(&format!("  {version} ")).expect(&trend);
    assert!(at("1.9") < at("1.10"), "{trend}");
    let page = std::fs::read_to_string(page).unwrap();
    assert!(page.contains("1.10") && page.contains("Short"));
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

#[test]
fn diagnostics_are_a_zip_file() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("d.zip");
    run(
        folder.path(),
        &["diagnostics", "-o", file.to_str().unwrap()],
    );
    let bytes = std::fs::read(file).unwrap();
    assert!(bytes.starts_with(b"PK") && bytes.len() > 500);
}
