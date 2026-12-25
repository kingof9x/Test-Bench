//! The screens on top of a real library file, without the shared one of this computer.

mod common;

use std::sync::Arc;

use common::Window;
use tb_core::Metric;
use tb_gui::app::Screen;
use tb_gui::backend::{Backend, StoreBackend};
use tb_gui::demo::DemoBackend;
use tb_gui::screens::compare::Pair;
use tb_gui::theme;
use tb_store::Store;

#[test]
fn a_real_library_shows_the_same_results() {
    let folder = tempfile::tempdir().unwrap();
    let demo = DemoBackend::new(1.0);
    let database = folder.path().join("runs.db");
    let store = Store::open(&database).unwrap();
    for workload in demo.workloads().unwrap() {
        store.save_workload(&workload).unwrap();
    }
    for entry in demo.sessions().unwrap() {
        store.save_session(&entry.session).unwrap();
        for data in demo.session_data(&entry.session.id).unwrap() {
            store.save_run_data(&data).unwrap();
        }
    }
    drop(store);

    let backend = Arc::new(StoreBackend::at(database));
    let mut window = Window::open(backend.clone(), [1180.0, 760.0], theme::install_bundled);
    let ids = |b: &dyn Backend| -> Vec<_> {
        let sessions = b.sessions().unwrap();
        sessions.into_iter().map(|e| e.session.id).collect()
    };
    assert_eq!(ids(&*backend), ids(&demo));

    let ctx = window.0.ctx.clone();
    let entry = window.app().sessions[0].clone();
    let pair = Pair::of_session(&entry.session).unwrap();
    window.app().open_compare(&ctx, pair);
    window.settle();
    assert_eq!(window.app().screen, Screen::Compare);
    let c = window.app().compare.comparison.clone().unwrap();
    assert_eq!((c.a.runs.len(), c.b.runs.len()), (5, 5));
    assert!(c.metric(Metric::AvgFps).is_some());

    // To another machine and back.
    let bundle = folder.path().join("all.tbrun");
    backend.export_bundle(&ids(&demo), &bundle).unwrap();
    let other = StoreBackend::at(folder.path().join("other.db"));
    assert_eq!(other.import_bundle(&bundle).unwrap().len(), 8);
    assert_eq!(other.sessions().unwrap().len(), 8);

    backend.delete_session(&entry.session.id).unwrap();
    assert_eq!(backend.sessions().unwrap().len(), 7);
}
