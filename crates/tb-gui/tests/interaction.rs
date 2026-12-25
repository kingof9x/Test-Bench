//! Clicks through the screens with made-up data. Nothing is drawn, so no graphics card is needed.
//! Only the bundled fonts are used, which also proves that they have every character we show.

mod common;

use std::sync::{Arc, mpsc};

use common::Window;
use egui_kittest::kittest::{NodeT, Queryable};
use tb_core::compare::Verdict;
use tb_core::{LaunchSpec, Metric, Protocol, Slot, demo};
use tb_gui::app::Screen;
use tb_gui::backend::Backend;
use tb_gui::demo::DemoBackend;
use tb_gui::live::{Live, Outcome};
use tb_gui::runner::{LiveHandle, LiveMsg};
use tb_gui::theme;
use tb_runner::session::{Command, Event, PlannedRun, SessionRequest};

const SIZE: [f32; 2] = [1180.0, 760.0];

fn open(backend: &Arc<DemoBackend>) -> Window {
    Window::open(backend.clone(), SIZE, theme::install_bundled)
}

impl Window {
    #[track_caller]
    fn click(&mut self, label: &str) {
        self.0
            .get_all_by_label(label)
            .next()
            .unwrap_or_else(|| panic!("no {label}"))
            .click();
        self.0.run_steps(3);
    }

    #[track_caller]
    fn fill(&mut self, label: &str, text: &str) {
        let field = self
            .0
            .get_all_by_label(label)
            .find(|node| node.accesskit_node().is_text_input())
            .unwrap_or_else(|| panic!("no field {label}"));
        field.focus();
        field.type_text(text);
        self.0.run_steps(2);
    }

    fn shows(&self, text: &str) -> bool {
        self.0.query_all_by_label_contains(text).next().is_some()
    }
}

#[test]
fn a_workload_with_two_variants_can_be_made_from_nothing() {
    let backend = Arc::new(DemoBackend::empty(1.0));
    let mut window = open(&backend);
    assert!(window.shows("Welcome"));
    window.click("+ Add workload");
    window.click("Save");
    assert!(window.shows("Give the workload a name"));
    window.fill("Name", "My game");
    window.click("Save");
    window.settle();
    assert_eq!(backend.workloads().unwrap()[0].name, "My game");

    for (name, path) in [("One", "one.exe"), ("Two", "two.exe")] {
        window.click("+ Add variant");
        window.fill("Name", name);
        window.click("Save");
        assert!(window.shows("Choose the program to run"));
        window.fill("Program", path);
        window.fill("Arguments", "--fast \"a b\"");
        window.click("Save");
        window.settle();
    }
    let saved = backend.workloads().unwrap().remove(0);
    assert_eq!(saved.variants.len(), 2);
    assert_eq!(
        saved.variants[1].launch,
        LaunchSpec::Exe {
            path: "two.exe".into(),
            args: vec!["--fast".into(), "a b".into()],
            cwd: None,
        }
    );

    window.click("Delete");
    assert!(window.shows("Delete My game?"));
    window.click("Cancel");
    assert_eq!(backend.workloads().unwrap().len(), 1);
}

#[test]
fn the_demo_workload_is_ready_to_compare() {
    let backend = Arc::new(DemoBackend::empty(1.0));
    let mut window = open(&backend);
    window.click("Add the demo workload");
    window.settle();
    let load = backend
        .workloads()
        .unwrap()
        .into_iter()
        .find(|w| w.throughput.is_some())
        .unwrap();
    let rule = load.throughput.as_ref().unwrap();
    let found = tb_core::stats::throughput(&rule.pattern, "throughput: 12.5 units/s");
    assert_eq!(found, Ok(Some(12.5)));
    assert_eq!(
        load.variants[1].launch.describe().split(' ').next_back(),
        Some("200")
    );
}

#[test]
fn a_session_runs_and_ends_on_the_verdict() {
    let backend = Arc::new(DemoBackend::new(200.0));
    let mut window = open(&backend);
    window.click("Compare variants…");
    window.settle();
    assert!(window.shows("VRR is on"));
    window.click("Start comparison");
    assert_eq!(window.app().screen, Screen::Live);
    window.until("the verdict", |app| app.compare.comparison.is_some());
    window.settle();
    assert_eq!(window.app().screen, Screen::Compare);
    let result = window.app().compare.comparison.clone().unwrap();
    assert_eq!((result.a.runs.len(), result.b.runs.len()), (5, 5));
    let fps = result.metric(Metric::AvgFps).unwrap();
    assert_eq!(fps.verdict, Verdict::BWorse);
    assert_eq!(window.app().sessions.len(), 9, "the new session is listed");

    // More runs of the same pair are pooled with these.
    window.click("Add runs");
    window.settle();
    assert!(window.shows("added to 1 earlier session"));
    window.click("Start comparison");
    window.until("more runs", |app| {
        let result = app.compare.comparison.as_ref();
        result.is_some_and(|c| c.a.runs.len() == 10)
    });
}

#[test]
fn one_variant_can_be_measured_alone() {
    let mut window = open(&Arc::new(DemoBackend::new(200.0)));
    window.click("Compare variants\u{2026}");
    window.settle();
    let setup = &mut window.app().setup;
    (setup.alone, setup.b) = (true, None);
    window.settle();
    window.click("Start measuring");
    window.until("the end", |app| {
        app.live.as_ref().is_some_and(|live| live.outcome.is_some())
    });
    let app = window.app();
    let live = app.live.as_ref().unwrap();
    assert_eq!(live.outcome, Some(Outcome::Finished));
    assert!(live.session.as_ref().unwrap().variant_b.is_none());
}

#[test]
fn commands_from_an_imported_file_are_shown_before_they_run() {
    let mut window = open(&Arc::new(DemoBackend::new(200.0)));
    window.click("Compare variants\u{2026}");
    window.settle();
    for entry in &mut window.app().sessions {
        entry.session.source = tb_core::SessionSource::Imported;
    }
    window.click("Start comparison");
    assert!(window.shows("Only continue if you trust"));
    assert!(window.app().live.is_none());
    window.click("Cancel");
    assert!(window.app().live.is_none());
    window.click("Start comparison");
    window.click("Run it");
    assert_eq!(window.app().screen, Screen::Live);
}

struct Script {
    events: mpsc::Sender<LiveMsg>,
    commands: mpsc::Receiver<Command>,
}

/// A window on the live screen, with a session that does what the test says.
fn scripted() -> (Window, Script) {
    let mut window = open(&Arc::new(DemoBackend::new(1.0)));
    let (events, receiver) = mpsc::channel();
    let (sender, commands) = mpsc::channel();
    let workload = demo::app().0;
    let request = SessionRequest {
        variant_a: workload.variants[0].id.clone(),
        variant_b: Some(workload.variants[1].id.clone()),
        workload,
        protocol: Protocol::default(),
    };
    let handle = LiveHandle {
        events: receiver,
        commands: sender,
        force_stop: Box::new(|| {}),
    };
    let app = window.app();
    app.live = Some(Live::new(request, handle, Some(8)));
    app.screen = Screen::Live;
    (window, Script { events, commands })
}

impl Script {
    fn send(&self, event: Event) {
        self.events.send(LiveMsg::Event(Box::new(event))).unwrap();
    }

    fn start_run(&self) {
        self.send(Event::RunStarted {
            planned: PlannedRun {
                order: 0,
                slot: Slot::A,
                warmup: true,
                variant_id: "demo-r1".into(),
                variant_name: "4.3.1".into(),
            },
            total: 12,
        });
        for i in 1..=20 {
            self.send(Event::Tick {
                sample: Box::new(tb_core::Sample {
                    at_us: i * 100_000,
                    processes: 2,
                    resident_bytes: 3 << 30,
                    own_cpu_us: Some(i * 8_000),
                    ..Default::default()
                }),
                cpu_pct: 42.0,
                processes: vec![],
                frames: vec![],
            });
        }
    }
}

#[test]
fn markers_and_abort_reach_the_session() {
    let (mut window, script) = scripted();
    script.start_run();
    window.0.run_steps(3);
    assert!(window.shows("4.3.1 · run 1 of"));
    assert!(window.shows("42%") && window.shows("3.00 GB"));
    // 8 ms of CPU time in every 100 ms, on 8 logical CPUs.
    assert!(window.shows("1.0%"));

    window.click("Drop marker");
    let marker = Command::Marker {
        label: "marker 1".into(),
    };
    assert_eq!(script.commands.try_recv(), Ok(marker));

    // The first "Abort session" asks, the one in the dialog does it.
    window.click("Abort session");
    assert!(script.commands.try_recv().is_err());
    window
        .0
        .get_all_by_label("Abort session")
        .last()
        .unwrap()
        .click();
    window.0.run_steps(3);
    assert_eq!(script.commands.try_recv(), Ok(Command::Abort));
    assert!(window.shows("Stopping"));
}

#[test]
fn a_crash_of_the_session_is_explained() {
    let (mut window, script) = scripted();
    script.start_run();
    let problem = Some("It stopped: exit code 3".to_owned());
    script.events.send(LiveMsg::Ended { problem }).unwrap();
    window.0.run_steps(3);
    window.settle();
    assert!(matches!(
        window.app().live.as_ref().unwrap().outcome,
        Some(Outcome::Problem(_))
    ));
    assert!(window.shows("The session failed") && window.shows("exit code 3"));
    assert!(window.shows("Open log folder"));
}

#[test]
fn sessions_ticked_in_history_are_compared() {
    let backend = Arc::new(DemoBackend::new(1.0));
    let mut window = open(&backend);
    window.click("History");
    let singles: Vec<_> = window
        .app()
        .sessions
        .iter()
        .filter(|e| e.session.workload_id == "demo-game" && e.session.variant_b.is_none())
        .map(|e| e.session.id.clone())
        .collect();
    let boxes: Vec<_> = window
        .0
        .get_all_by_label_contains("Select Example Game")
        .map(|node| node.accesskit_node().bounding_box().unwrap())
        .collect();
    assert_eq!((singles.len(), boxes.len()), (2, 3));
    for i in [1, 2] {
        window
            .0
            .get_all_by_label_contains("Select Example Game")
            .nth(i)
            .unwrap()
            .click();
        window.0.run_steps(2);
    }
    assert_eq!(window.app().history.selected, singles);
    window.click("Compare selected");
    window.settle();
    let result = window.app().compare.comparison.clone().unwrap();
    assert_eq!((result.a.runs.len(), result.b.runs.len()), (5, 5));
    assert_eq!(result.a.label, "Native (Windows)");
}

#[test]
fn every_screen_draws_with_the_bundled_fonts_at_any_size() {
    for size in [[900.0, 560.0], [1600.0, 1000.0]] {
        let backend = Arc::new(DemoBackend::new(1.0));
        let mut window = Window::open(backend, size, theme::install_bundled);
        for screen in Screen::ALL {
            window.app().screen = screen;
            window.0.run_steps(2);
            window.settle();
        }
        window.app().history.progress = true;
        window.0.run_steps(2);
        let ctx = window.0.ctx.clone();
        for entry in window.app().sessions.clone() {
            if let Some(pair) = tb_gui::screens::compare::Pair::of_session(&entry.session) {
                window.app().open_compare(&ctx, pair);
                window.settle();
                assert!(window.app().compare.comparison.is_some());
            }
        }
        window.click("Help & diagnostics");
        assert!(window.shows("Save diagnostics"));
    }
}
