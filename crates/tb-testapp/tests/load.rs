//! Runs the real program.

use std::process::{Command, Output};

fn load(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tb-testapp"))
        .arg("load")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn reports_the_work_of_the_whole_tree() {
    let output = load(&["--work", "10", "--threads", "2", "--children", "2"]);
    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("done: 30 units"), "{text}");
    let last = text.lines().last().unwrap();
    let number = last
        .strip_prefix("throughput: ")
        .and_then(|rest| rest.strip_suffix(" units/s"))
        .unwrap_or_else(|| panic!("{text}"));
    assert_eq!(number.split_once('.').unwrap().1.len(), 2);
    assert!(number.parse::<f64>().unwrap() > 0.0);
}

#[test]
fn holds_memory_writes_and_passes_the_exit_code_on() {
    let args = [
        "--work",
        "1",
        "--mem-mb",
        "20",
        "--write-mb",
        "5",
        "--exit-code",
        "7",
    ];
    let output = load(&args);
    assert_eq!(output.status.code(), Some(7), "{output:?}");
}

#[test]
fn bad_input_is_an_error_not_a_crash() {
    let output = load(&["--seconds=-1"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--seconds"));
}
