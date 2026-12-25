//! Sends real key presses, so it only runs where nobody is typing: set TESTING_BENCH_LIVE_INPUT.
#![cfg(windows)]

use std::process::Command;

#[test]
fn a_scripted_key_reaches_the_tested_window() {
    if std::env::var_os("TESTING_BENCH_LIVE_INPUT").is_none() {
        eprintln!("skipped: TESTING_BENCH_LIVE_INPUT is not set");
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_testing-bench"))
            .args(args)
            .env("TESTING_BENCH_DATA", folder.path())
            .output()
            .unwrap();
        let text =
            String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}");
        text.into_owned()
    };
    let script = folder.path().join("input.json");
    let steps = r#"[
        {"at_s": 1.5, "action": {"type": "marker", "label": "before"}},
        {"at_s": 2.0, "action": {"type": "key", "key": "esc"}}
    ]"#;
    std::fs::write(&script, steps).unwrap();
    run(&[
        "workload",
        "add",
        "Keys",
        "--input",
        script.to_str().unwrap(),
    ]);
    let window = "tb-testapp frames --focus --seconds 20";
    run(&[
        "workload",
        "add-variant",
        "Keys",
        "window",
        "--command",
        window,
    ]);
    let text = run(&[
        "compare",
        "Keys",
        "--single",
        "--warmup",
        "0",
        "--runs",
        "1",
        "--cooldown",
        "0",
    ]);
    eprintln!("{text}");
    // Without the key press it would stay open for 20 s.
    let after = text.split("Wall-clock time ").nth(1).expect(&text);
    let seconds: f64 = after.split_whitespace().next().unwrap().parse().unwrap();
    assert!((1.9..10.0).contains(&seconds), "{text}");
    assert!(!text.contains("was not sent"), "{text}");
}
