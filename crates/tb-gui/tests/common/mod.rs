use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{Context, Vec2};
use egui_kittest::Harness;
use tb_gui::{App, backend::Backend};

pub struct Window(pub Harness<'static, Option<App>>);

impl Window {
    /// `fonts` is one of the two functions in `tb_gui::theme` that set up the look.
    pub fn open(backend: Arc<dyn Backend>, size: impl Into<Vec2>, fonts: fn(&Context)) -> Self {
        let harness = Harness::builder()
            .with_size(size)
            .with_max_steps(20)
            .with_context_setup(fonts)
            .build_ui_state(
                move |ui, app: &mut Option<App>| {
                    app.get_or_insert_with(|| App::new(ui.ctx(), backend.clone()))
                        .show(ui);
                },
                None,
            );
        let mut window = Self(harness);
        window.settle();
        window
    }

    pub fn app(&mut self) -> &mut App {
        self.0.state_mut().as_mut().expect("shown at least once")
    }

    /// Draws until `done`, which must happen within ten seconds.
    #[track_caller]
    pub fn until(&mut self, what: &str, mut done: impl FnMut(&mut App) -> bool) {
        let start = Instant::now();
        while !done(self.app()) {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(5));
            self.0.step();
        }
        self.0.run_steps(3);
    }

    /// Draws until nothing is loading any more.
    #[track_caller]
    pub fn settle(&mut self) {
        self.0.run_steps(3);
        self.until("background work", |app| !app.busy());
    }
}
