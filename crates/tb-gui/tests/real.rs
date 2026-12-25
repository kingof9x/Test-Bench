//! The window with the real database and the real measuring program, as people use it.

mod common;

use std::{env, path::PathBuf, process::Command, sync::Arc, time::Instant};

use common::Window;
use egui_kittest::kittest::Queryable;
use tb_core::{
    Cooldown, LaunchSpec, Metric, Protocol, Variant, Workload, WorkloadKind, compare::Verdict,
};
use tb_gui::app::Screen;
use tb_gui::backend::{Backend, StoreBackend};
use tb_gui::theme;

/// Builds the command line programs and returns where one of them is.
fn program(package: &str) -> PathBuf {
    let output = Command::new(env!("CARGO"))
        .args(["build", "-p", package, "--message-format=json"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|message| Some(message["executable"].as_str()?.into()))
        .unwrap()
}

#[test]
fn a_real_comparison_from_start_to_verdict() {
    let folder = tempfile::tempdir().unwrap();
    let (cli, app) = (program("tb-cli"), program("tb-testapp"));
    // SAFETY: This is the only test in this file, and nothing else is running yet.
    unsafe {
        env::set_var("TESTING_BENCH_DATA", folder.path());
        env::set_var("TESTING_BENCH_CLI", cli);
    }
    let mut workload = Workload::new("Real", WorkloadKind::App);
    workload.variants = ["50", "150"]
        .map(|work| {
            let launch = LaunchSpec::Exe {
                path: app.display().to_string(),
                args: ["load", "--work", work].map(String::from).into(),
                cwd: None,
            };
            Variant::new(work, launch)
        })
        .into();
    let backend = StoreBackend::new().unwrap();
    backend.save_workload(&workload).unwrap();

    let mut window = Window::open(Arc::new(backend), [1180.0, 760.0], theme::install_bundled);
    window.app().screen = Screen::Setup;
    window.0.run_steps(2);
    window.settle();
    window.app().setup.protocol = Protocol {
        measured_runs: 3,
        warmup_runs: 0,
        cooldown: Cooldown {
            seconds: 0.0,
            temp_margin_c: None,
            max_seconds: None,
        },
        ..Protocol::default()
    };
    window.0.run_steps(2);
    // A build server may have something to say about its power plan.
    let start = window.0.query_by_label("Start comparison");
    start.expect("a start button").click();
    window.0.run_steps(2);
    assert_eq!(window.app().screen, Screen::Live);

    let started = Instant::now();
    while window.app().compare.comparison.is_none() {
        let live = window.app().live.as_ref().unwrap();
        let state = format!("{:?} after {} runs", live.outcome, live.done.len());
        assert!(started.elapsed().as_secs() < 90, "{state}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        window.0.step();
    }
    window.settle();
    let app = window.app();
    assert_eq!(app.screen, Screen::Compare);
    assert_eq!(app.sessions.len(), 1);
    let result = app.compare.comparison.as_ref().unwrap();
    assert_eq!((result.a.runs.len(), result.b.runs.len()), (3, 3));
    let time = result.metric(Metric::WallClock).unwrap();
    assert_eq!(time.verdict, Verdict::BWorse, "{time:?}");
}
