//! Whole comparisons through the real `testing-bench` binary.

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Output, Stdio},
};

const BINARY: &str = env!("CARGO_BIN_EXE_testing-bench");

fn command(data: &Path) -> Command {
    let mut command = Command::new(BINARY);
    command.env("TESTING_BENCH_DATA", data);
    command
}

fn run(data: &Path, args: &[&str]) -> (bool, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = command(data).args(args).output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    (status.success(), text)
}

/// A command line that takes about this long and prints a number.
fn wait(ms: u32) -> String {
    if cfg!(windows) {
        format!("powershell -NoProfile -Command \"Start-Sleep -Milliseconds {ms}; 'speed: {ms}'\"")
    } else {
        format!("sleep {}; echo speed: {ms}", f64::from(ms) / 1000.0)
    }
}

#[test]
fn a_quick_comparison_ends_in_a_verdict_and_reports() {
    let folder = tempfile::tempdir().unwrap();
    let data = folder.path();
    let (ok, text) = run(
        data,
        &[
            "compare",
            "--cmd-a",
            &wait(300),
            "--cmd-b",
            &wait(2000),
            "--throughput",
            r"speed: (\d+)",
            "--runs",
            "3",
            "--warmup",
            "1",
            "--cooldown",
            "0",
        ],
    );
    assert!(ok, "{text}");
    let row = |name: &str| {
        text.lines()
            .find(|l| l.trim_start().starts_with(name))
            .unwrap_or_else(|| panic!("no {name}: {text}"))
    };
    assert!(row("Wall-clock time").ends_with("B is slower"), "{text}");
    assert!(row("Throughput").ends_with("B is faster"), "{text}");
    assert!(
        text.contains("(warmup)") && text.contains("(3 runs)"),
        "{text}"
    );

    for (file, start) in [("r.html", "<!"), ("r.csv", ""), ("r.json", "{")] {
        let path = data.join(file);
        let (ok, text) = run(data, &["report", "-o", path.to_str().unwrap()]);
        assert!(ok, "{text}");
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(
            written.len() > 500 && written.to_lowercase().starts_with(start),
            "{file}"
        );
    }
    let (_, history) = run(data, &["history"]);
    assert!(
        history.contains("Quick comparison") && history.contains("3+3"),
        "{history}"
    );
}

#[test]
fn library_round_trip_and_repeated_failure() {
    let folder = tempfile::tempdir().unwrap();
    let data = folder.path();
    let steps: [&[&str]; 3] = [
        &["workload", "add", "Broken", "--note", "always fails"],
        &[
            "workload",
            "add-variant",
            "broken",
            "one",
            "--command",
            "exit 3",
        ],
        &[
            "workload",
            "add-variant",
            "broken",
            "two",
            "--command",
            "exit 0",
            "--env",
            "X=1",
        ],
    ];
    for step in steps {
        let (ok, text) = run(data, step);
        assert!(ok, "{text}");
    }
    let (_, list) = run(data, &["workload", "list"]);
    assert!(list.contains("Broken") && list.contains("exit 3"), "{list}");

    let (ok, text) = run(
        data,
        &["compare", "Broken", "--cooldown", "0", "--runs", "3"],
    );
    assert!(!ok);
    assert!(
        text.contains("exit code 3") && text.contains("failed twice in a row"),
        "{text}"
    );
}

#[test]
fn the_window_protocol_reports_events_and_obeys_commands() {
    let folder = tempfile::tempdir().unwrap();
    let data = folder.path();
    run(data, &["workload", "add", "Long"]);
    let long = if cfg!(windows) {
        "ping -n 60 127.0.0.1"
    } else {
        "sleep 60"
    };
    run(
        data,
        &["workload", "add-variant", "Long", "v", "--command", long],
    );
    let (_, workload) = run(data, &["workload", "show", "Long"]);
    let workload: serde_json::Value = serde_json::from_str(&workload).unwrap();
    let request = serde_json::json!({
        "variant_a": workload["variants"][0]["id"],
        "variant_b": null,
        "workload": workload,
        "protocol": {
            "measured_runs": 2, "warmup_runs": 0, "sample_hz": 10.0,
            "cooldown": { "seconds": 0.0, "temp_margin_c": null },
        },
    });
    let file = data.join("request.json");
    std::fs::write(&file, request.to_string()).unwrap();

    let started = std::time::Instant::now();
    let mut child = command(data)
        .args(["session", "--json", "--request"])
        .arg(&file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut seen = Vec::new();
    let mut ticks = 0;
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let event: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
        let name = event["event"].as_str().unwrap().to_string();
        match name.as_str() {
            "tick" => {
                ticks += 1;
                if ticks == 3 {
                    writeln!(stdin, r#"{{"command":"marker","label":"here"}}"#).unwrap();
                }
            }
            "marker" => {
                assert_eq!(event["marker"]["label"], "here");
                writeln!(stdin, r#"{{"command":"abort"}}"#).unwrap();
            }
            "run_finished" => assert_eq!(event["run"]["status"], "aborted"),
            "session_finished" => assert_eq!(event["session"]["status"], "aborted"),
            _ => {}
        }
        if name != "tick" {
            seen.push(name);
        }
    }
    child.wait().unwrap();
    for expected in [
        "session_started",
        "preflight",
        "run_started",
        "marker",
        "run_finished",
        "session_finished",
    ] {
        assert!(
            seen.iter().any(|name| name == expected),
            "no {expected} in {seen:?}"
        );
    }
    assert!(
        started.elapsed().as_secs() < 30,
        "the program was not stopped"
    );
}
