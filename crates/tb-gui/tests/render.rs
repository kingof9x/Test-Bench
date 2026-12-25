//! Pictures of every screen, to look at after a change:
//! `cargo test -p tb-gui --test render -- --ignored`, then open `target/gui-screens`.

mod common;

use std::sync::Arc;

use common::Window;
use egui_kittest::kittest::Queryable;
use tb_gui::app::Screen;
use tb_gui::{demo::DemoBackend, theme};

fn save(window: &mut Window, name: &str) {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/gui-screens");
    std::fs::create_dir_all(folder).unwrap();
    window.0.run_steps(4);
    match window.0.render() {
        Ok(image) => image.save(format!("{folder}/{name}.png")).unwrap(),
        Err(error) => eprintln!("skipped {name}, nothing to draw with: {error}"),
    }
}

#[test]
#[ignore = "writes pictures for a person to look at"]
fn pictures() {
    for (w, h) in [(1180.0, 760.0), (1000.0, 640.0), (1600.0, 1000.0)] {
        let shot = |name: &str| format!("{name}-{w}");
        let mut empty = Window::open(Arc::new(DemoBackend::empty(1.0)), (w, h), theme::install);
        save(&mut empty, &shot("0-empty"));

        let mut window = Window::open(Arc::new(DemoBackend::new(1.0)), (w, h), theme::install);
        save(&mut window, &shot("1-library"));
        window.0.get_all_by_label("Edit").last().unwrap().click();
        window.0.run_steps(3);
        save(&mut window, &shot("1b-variant"));
        window.0.get_by_label("Cancel").click();
        window.0.run_steps(3);
        window.0.get_by_label("+ Add workload").click();
        window.0.run_steps(3);
        save(&mut window, &shot("1c-workload"));
        window.app().library.editing = None;

        window.app().screen = Screen::Setup;
        window.0.run_steps(2);
        window.settle();
        save(&mut window, &shot("2-setup"));

        for (name, workload) in [("3-live", 0), ("3b-live-app", 1)] {
            let mut live = Window::open(Arc::new(DemoBackend::new(8.0)), (w, h), theme::install);
            let chosen = live.app().workloads[workload].clone();
            live.app().library.workload = Some(chosen.id);
            live.app().screen = Screen::Setup;
            live.0.run_steps(2);
            live.settle();
            live.0.get_by_label("Start comparison").click();
            live.until("the fourth run", |app| {
                app.live.as_ref().is_some_and(|l| {
                    l.done.len() >= 3 && l.current.as_ref().is_some_and(|c| c.sample.at() > 7.0)
                })
            });
            save(&mut live, &shot(name));
            live.until("a cooldown", |app| {
                app.live.as_ref().is_some_and(|l| l.cooldown.is_some())
            });
            save(&mut live, &format!("{name}-cooldown-{w}"));
        }

        window.app().screen = Screen::History;
        save(&mut window, &shot("5-history"));
        window.app().history.progress = true;
        window.app().history.trend.workload = Some("demo-app".into());
        save(&mut window, &shot("5b-progress"));

        for (name, nth) in [("4-compare", 0), ("4b-compare-app", 1)] {
            let session = window.app().sessions[nth].session.clone();
            let ctx = window.0.ctx.clone();
            let pair = tb_gui::screens::compare::Pair::of_session(&session).unwrap();
            window.app().open_compare(&ctx, pair);
            window.settle();
            save(&mut window, &shot(name));
        }
    }
}
