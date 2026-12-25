//! Runs the real `testing-bench` binary.

use std::{
    path::Path,
    process::{Command, Output},
};

const BINARY: &str = env!("CARGO_BIN_EXE_testing-bench");

fn testing_bench(db: &Path, command: &[&str]) -> Output {
    Command::new(BINARY)
        .env("TESTING_BENCH_DATA", db.parent().unwrap())
        .args(["run", "--db"])
        .arg(db)
        .arg("--")
        .args(command)
        .output()
        .unwrap()
}

#[test]
fn saves_each_run_and_passes_output_and_exit_code_through() {
    let folder = tempfile::tempdir().unwrap();
    let db = folder.path().join("runs.db");

    let first = testing_bench(&db, &[BINARY, "doctor"]);
    let stderr = String::from_utf8(first.stderr).unwrap();
    assert!(first.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&first.stdout).contains("Kernel"));
    assert!(stderr.contains("CPU time"), "{stderr}");
    assert!(stderr.contains("Saved as run 1"), "{stderr}");

    // clap exits with 2 when it does not know the command.
    let second = testing_bench(&db, &[BINARY, "no-such-command"]);
    let stderr = String::from_utf8(second.stderr).unwrap();
    assert_eq!(second.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("Saved as run 2"), "{stderr}");
}

#[test]
fn says_which_program_could_not_be_started() {
    let folder = tempfile::tempdir().unwrap();
    let output = testing_bench(&folder.path().join("runs.db"), &["no-such-program"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("could not run no-such-program"));
}
