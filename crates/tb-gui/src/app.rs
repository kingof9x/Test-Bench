//! The window around the screens: navigation, background work, messages and confirmations.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use eframe::egui::{
    self, Align, CentralPanel, Context, Frame, Id, Layout, Margin, Modal, Panel, RichText,
    ScrollArea, Sense, Stroke, Ui, ViewportCommand, vec2,
};
use tb_core::{SessionSource, Workload};
use tb_runner::session::SessionRequest;
use tb_store::SessionEntry;

use crate::VERSION;
use crate::backend::{Backend, FileDialog, Machine, SharedBackend};
use crate::live::{Live, Outcome};
use crate::screens::{compare, history, library, setup};
use crate::theme::{self, muted, small};

/// Redrawing costs CPU that the measured program could have used, so a running session gets about
/// 12 frames a second and nothing else animates.
const LIVE_REDRAW: Duration = Duration::from_millis(80);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Library,
    Setup,
    Live,
    Compare,
    History,
}

impl Screen {
    pub const ALL: [Self; 5] = [
        Self::Library,
        Self::Setup,
        Self::Live,
        Self::Compare,
        Self::History,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Setup => "New comparison",
            Self::Live => "Live run",
            Self::Compare => "Compare",
            Self::History => "History",
        }
    }
}

struct Job {
    label: &'static str,
    result: Receiver<Action>,
}

pub struct Notice {
    pub text: String,
    pub problem: bool,
    /// Offers to open this file or folder.
    pub path: Option<PathBuf>,
}

type Action = Box<dyn FnOnce(&mut App, &Context) + Send>;

pub struct Confirm {
    pub title: String,
    pub text: String,
    pub button: &'static str,
    pub action: Action,
}

pub struct App {
    pub(crate) backend: SharedBackend,
    pub screen: Screen,
    pub(crate) machine: Machine,
    pub workloads: Vec<Workload>,
    pub sessions: Vec<SessionEntry>,
    pub(crate) loaded: bool,
    jobs: Vec<Job>,
    pub notice: Option<Notice>,
    pub(crate) confirm: Option<Confirm>,
    help: bool,
    pub library: library::State,
    pub setup: setup::State,
    pub live: Option<Live>,
    pub compare: compare::State,
    pub history: history::State,
    window_title: String,
}

pub fn date(at: DateTime<Utc>) -> String {
    let local = at.with_timezone(&Local);
    let format = if local.format("%Y").to_string() == Local::now().format("%Y").to_string() {
        "%b %-d"
    } else {
        "%b %-d, %Y"
    };
    local.format(format).to_string()
}

impl App {
    /// Call [`theme::install`] on the context first.
    pub fn new(ctx: &Context, backend: Arc<dyn Backend>) -> Self {
        let mut app = Self {
            backend,
            screen: Screen::Library,
            machine: Machine::default(),
            workloads: Vec::new(),
            sessions: Vec::new(),
            loaded: false,
            jobs: Vec::new(),
            notice: None,
            confirm: None,
            help: false,
            library: library::State::default(),
            setup: setup::State::default(),
            live: None,
            compare: compare::State::default(),
            history: history::State::default(),
            window_title: String::new(),
        };
        app.reload(ctx);
        app.load_machine(ctx);
        app
    }

    /// Runs `work` on a thread of its own, then `then` back on the UI thread. An error, or a
    /// panic, becomes a message on screen.
    pub(crate) fn spawn<T: Send + 'static>(
        &mut self,
        ctx: &Context,
        label: &'static str,
        work: impl FnOnce(&dyn Backend) -> Result<T> + Send + 'static,
        then: impl FnOnce(&mut App, &Context, T) + Send + 'static,
    ) {
        self.spawn_or(ctx, label, work, then, |_| {});
    }

    /// Like `spawn`, with something to tidy up when it fails.
    pub(crate) fn spawn_or<T: Send + 'static>(
        &mut self,
        ctx: &Context,
        label: &'static str,
        work: impl FnOnce(&dyn Backend) -> Result<T> + Send + 'static,
        then: impl FnOnce(&mut App, &Context, T) + Send + 'static,
        failed: impl FnOnce(&mut App) + Send + 'static,
    ) {
        let (sender, result) = mpsc::channel::<Action>();
        let (backend, ctx) = (self.backend.clone(), ctx.clone());
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let result = catch_unwind(AssertUnwindSafe(|| work(&*backend)));
            tracing::debug!(label, ms = started.elapsed().as_millis() as u64, "job done");
            let done: Action = match result {
                Ok(Ok(value)) => Box::new(move |app, ctx| then(app, ctx, value)),
                Ok(Err(error)) => {
                    tracing::error!(label, "failed: {error:#}");
                    Box::new(move |app, _| {
                        failed(app);
                        app.problem(format!("{error:#}"));
                    })
                }
                Err(_) => Box::new(move |app, _| {
                    failed(app);
                    app.problem(format!(
                        "Something went wrong inside TestIng-bench ({label}). The details are in the log: Help > Save diagnostics."
                    ));
                }),
            };
            let _ = sender.send(done);
            ctx.request_repaint();
        });
        self.jobs.push(Job { label, result });
    }

    pub fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub(crate) fn problem(&mut self, text: impl Into<String>) {
        let text = text.into();
        tracing::warn!("shown to the user: {text}");
        self.notice = Some(Notice {
            text,
            problem: true,
            path: None,
        });
    }

    pub(crate) fn info(&mut self, text: impl Into<String>, path: Option<PathBuf>) {
        self.notice = Some(Notice {
            text: text.into(),
            problem: false,
            path,
        });
    }

    pub(crate) fn reload(&mut self, ctx: &Context) {
        self.spawn(
            ctx,
            "Loading the library",
            |backend| Ok((backend.workloads()?, backend.sessions()?)),
            |app, _, (workloads, sessions)| {
                app.workloads = workloads;
                app.sessions = sessions;
                app.loaded = true;
            },
        );
    }

    fn load_machine(&mut self, ctx: &Context) {
        self.spawn(
            ctx,
            "Checking this machine",
            |backend| backend.machine(),
            |app, _, machine| app.machine = machine,
        );
    }

    pub(crate) fn save_workload(&mut self, ctx: &Context, workload: Workload) {
        // Shown at once; the reload afterwards has the last word.
        match self.workloads.iter_mut().find(|w| w.id == workload.id) {
            Some(existing) => *existing = workload.clone(),
            None => self.workloads.push(workload.clone()),
        }
        self.spawn(
            ctx,
            "Saving",
            move |backend| backend.save_workload(&workload),
            |app, ctx, ()| app.reload(ctx),
        );
    }

    pub(crate) fn open(&mut self, ctx: &Context, path: PathBuf) {
        self.spawn(
            ctx,
            "Opening",
            move |backend| backend.open_path(&path),
            |_, _, ()| {},
        );
    }

    /// Starts measuring and shows it. Does nothing while another session is running.
    pub(crate) fn start(&mut self, ctx: &Context, request: SessionRequest) {
        if self.live.as_ref().is_some_and(Live::running) {
            self.problem("A session is already running. Wait for it to finish, or abort it first.");
            return;
        }
        if let Some(commands) = self.unknown_commands(&request) {
            self.confirm = Some(Confirm {
                title: "Run commands from an imported file?".into(),
                text: format!(
                    "This workload came from an imported file and has not run on this computer yet. Only continue if you trust whoever made it. It will run:\n\n{commands}"
                ),
                button: "Run it",
                action: Box::new(move |app, ctx| app.start_now(ctx, request)),
            });
            return;
        }
        self.start_now(ctx, request);
    }

    /// What a request would run, if that came from someone else's file and never ran here.
    fn unknown_commands(&self, request: &SessionRequest) -> Option<String> {
        let same = |s: &&SessionEntry| s.session.workload_id == request.workload.id;
        let sessions = || self.sessions.iter().filter(same).map(|e| &e.session);
        if !sessions().any(|s| s.source == SessionSource::Imported) {
            return None;
        }
        let variants = [Some(&request.variant_a), request.variant_b.as_ref()];
        let unknown: Vec<String> = variants
            .into_iter()
            .flatten()
            .filter_map(|id| request.workload.variant(id))
            // Known is what already ran here in exactly this form.
            .filter(|variant| {
                !sessions()
                    .filter(|s| s.source == SessionSource::Local)
                    .filter_map(|s| s.workload.variant(&variant.id))
                    .any(|ran| ran.launch == variant.launch && ran.env == variant.env)
            })
            .map(|variant| {
                let env: Vec<_> = variant
                    .env
                    .iter()
                    .map(|(k, v)| format!("{k}={v} "))
                    .collect();
                format!("{}{}", env.concat(), variant.launch.describe())
            })
            .collect();
        (!unknown.is_empty()).then(|| unknown.join("\n"))
    }

    fn start_now(&mut self, ctx: &Context, request: SessionRequest) {
        let wake_ctx = ctx.clone();
        let wake = Arc::new(move || wake_ctx.request_repaint_after(LIVE_REDRAW));
        match self.backend.start(&request, wake) {
            Ok(handle) => {
                self.notice = None;
                self.live = Some(Live::new(request, handle, self.machine.logical_cpus));
                self.screen = Screen::Live;
            }
            Err(error) => self.problem(format!("The session could not be started: {error:#}")),
        }
    }

    pub(crate) fn poll(&mut self, ctx: &Context) {
        let mut done = Vec::new();
        self.jobs.retain(|job| match job.result.try_recv() {
            Ok(then) => {
                done.push(then);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        for then in done {
            then(self, ctx);
        }
        if self.live.as_mut().is_some_and(Live::poll) {
            self.session_ended(ctx);
        }
    }

    fn session_ended(&mut self, ctx: &Context) {
        self.reload(ctx);
        if self.machine.fingerprint.is_none() {
            self.load_machine(ctx);
        }
        let Some(live) = &self.live else { return };
        tracing::info!(outcome = ?live.outcome, runs = live.done.len(), "session ended");
        // Results of a finished comparison are what the user has been waiting for.
        if live.outcome == Some(Outcome::Finished)
            && self.screen == Screen::Live
            && let Some(pair) = self.live_result()
        {
            self.open_compare(ctx, pair);
        }
    }

    /// The comparison the last session produced, together with the runs it was meant to add to.
    pub(crate) fn live_result(&self) -> Option<compare::Pair> {
        let live = self.live.as_ref()?;
        let session = live.session.as_ref()?;
        let pair = compare::Pair::of_session(session)?;
        Some(match &self.setup.add_to {
            Some(earlier) if earlier.same_variants(&pair) => earlier.with_sessions_of(&pair),
            _ => pair,
        })
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 2.0;
        for screen in Screen::ALL {
            let active = self.screen == screen;
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, active, screen.label())
            });
            if active || response.hovered() {
                let fill = if active { theme::ACTIVE } else { theme::CARD };
                ui.painter().rect_filled(rect, 6, fill);
            }
            let color = if active {
                egui::Color32::WHITE
            } else {
                theme::PILL_TEXT
            };
            ui.painter().text(
                rect.left_center() + vec2(10.0, 0.0),
                egui::Align2::LEFT_CENTER,
                screen.label(),
                egui::TextStyle::Body.resolve(ui.style()),
                color,
            );
            if screen == Screen::Live && self.live.as_ref().is_some_and(Live::running) {
                ui.painter()
                    .circle_filled(rect.right_center() - vec2(14.0, 0.0), 4.0, theme::A);
            }
            if response.clicked() {
                self.go(screen);
            }
        }

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            let size = vec2(ui.available_width(), 28.0);
            let centered = Layout::centered_and_justified(egui::Direction::LeftToRight);
            ui.allocate_ui_with_layout(size, centered, |ui| {
                if ui.add(theme::secondary("Help & diagnostics")).clicked() {
                    self.help = true;
                }
            });
            ui.add_space(8.0);
            Frame::new()
                .inner_margin(Margin::symmetric(10, 0))
                .show(ui, |ui| {
                    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                        theme::line(ui, RichText::new(&self.machine.platform).size(12.5));
                        ui.label(small("Platform"));
                        ui.add_space(6.0);
                        let fingerprint = match &self.machine.fingerprint {
                            Some(f) => format!("fp {}", f.short()),
                            None => "fp set by the first run".into(),
                        };
                        theme::line(ui, small(fingerprint)).on_hover_text(
                            match &self.machine.fingerprint {
                                Some(f) => format!(
                                    "Hardware fingerprint: {} · GPU {} · {} GB · {}",
                                    f.cpu, f.gpu, f.ram_gb, f.board
                                ),
                                None => {
                                    "The hardware fingerprint is recorded with the first session."
                                        .into()
                                }
                            },
                        );
                        theme::line(ui, RichText::new(&self.machine.name).size(12.5));
                        ui.label(small("Machine"));
                        if let Some(job) = self.jobs.first() {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                // A spinner redraws all the time, which a measurement should not suffer.
                                if !self.live.as_ref().is_some_and(Live::running) {
                                    ui.add(egui::Spinner::new().size(13.0));
                                }
                                theme::line(ui, small(format!("{}…", job.label)));
                            });
                        }
                    });
                });
        });
    }

    pub(crate) fn go(&mut self, screen: Screen) {
        self.screen = screen;
        self.notice = None;
    }

    fn banner(&mut self, ui: &mut Ui) {
        let Some(notice) = &self.notice else { return };
        let color = if notice.problem {
            theme::BAD
        } else {
            theme::GOOD
        };
        let (mut close, mut open) = (false, None);
        Frame::new()
            .fill(theme::CARD)
            .stroke(Stroke::new(1.0, color))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    close = theme::link(ui, "Dismiss").clicked();
                    if let Some(path) = &notice.path
                        && theme::link(ui, "Open").clicked()
                    {
                        open = Some(path.clone());
                    }
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                            theme::paragraph(ui, RichText::new(&notice.text).color(color));
                        });
                    });
                });
            });
        ui.add_space(8.0);
        if let Some(path) = open {
            self.open(ui.ctx(), path);
        }
        if close {
            self.notice = None;
        }
    }

    fn confirm_dialog(&mut self, ctx: &Context) {
        let Some(confirm) = &self.confirm else { return };
        let mut answer = None;
        let modal = Modal::new(Id::unique("confirm")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(theme::bold(&confirm.title, 16.0));
            ui.add_space(4.0);
            theme::paragraph(ui, &confirm.text);
            ui.add_space(10.0);
            theme::from_right(ui, 32.0, |ui| {
                if ui.add(theme::danger(confirm.button)).clicked() {
                    answer = Some(true);
                }
                if ui.add(theme::secondary("Cancel")).clicked() {
                    answer = Some(false);
                }
            });
        });
        if modal.should_close() {
            answer = answer.or(Some(false));
        }
        if let Some(yes) = answer
            && let Some(confirm) = self.confirm.take()
            && yes
        {
            (confirm.action)(self, ctx);
        }
    }

    fn help_dialog(&mut self, ctx: &Context) {
        if !self.help {
            return;
        }
        let (mut close, mut logs, mut save) = (false, false, false);
        let modal = Modal::new(Id::unique("help")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(theme::bold("Help & diagnostics", 16.0));
            ui.label(muted(format!("TestIng-bench {VERSION}")));
            ui.add_space(6.0);
            theme::paragraph(ui, "If something does not work, save the diagnostics file. It holds the log files, the checks of this machine and the recent sessions, which is what is needed to find out why.");
            theme::paragraph(ui, small("Look through it before sharing it: it contains file paths and program names from this computer."));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                save = ui.add(theme::primary("Save diagnostics…")).clicked();
                logs = ui.add(theme::secondary("Open log folder")).clicked();
                close = ui.add(theme::secondary("Close")).clicked();
            });
        });
        if logs {
            match self.backend.log_dir() {
                Ok(folder) => self.open(ctx, folder),
                Err(error) => self.problem(format!("{error:#}")),
            }
        }
        if save {
            self.spawn(
                ctx,
                "Collecting diagnostics",
                |backend| {
                    let dialog = FileDialog::Save {
                        title: "Save diagnostics",
                        name: format!(
                            "testing-bench-diagnostics-{}.zip",
                            Local::now().format("%Y-%m-%d-%H%M")
                        ),
                        extension: "zip",
                    };
                    let Some(file) = backend.choose_file(dialog) else {
                        return Ok(None);
                    };
                    backend.write_diagnostics(&file)?;
                    Ok(Some(file))
                },
                |app, _, file| {
                    if let Some(file) = file {
                        let folder = file.parent().map(Into::into);
                        app.info(format!("Diagnostics saved to {}", file.display()), folder);
                    }
                },
            );
        }
        if close || logs || save || modal.should_close() {
            self.help = false;
        }
    }

    fn guard_close(&mut self, ctx: &Context) {
        if !ctx.input(|i| i.viewport().close_requested())
            || !self.live.as_ref().is_some_and(Live::running)
        {
            return;
        }
        ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        self.confirm = Some(Confirm {
            title: "Stop the running session?".into(),
            text: "A session is still being measured. Closing the app stops it. Runs that have finished are kept.".into(),
            button: "Stop and close",
            action: Box::new(|app, ctx| {
                // Dropping it also closes the pipe, which tells the session program we are gone.
                if let Some(mut live) = app.live.take() {
                    live.abort();
                }
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }),
        });
    }

    /// The whole window.
    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        self.guard_close(&ctx);
        let title = format!("TestIng-bench — {}", self.screen.label());
        if title != self.window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }

        Panel::left("sidebar")
            .exact_size(200.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(theme::SIDEBAR)
                    .inner_margin(Margin::symmetric(8, 12)),
            )
            .show(ui, |ui| self.sidebar(ui));
        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(theme::BODY)
                    .inner_margin(Margin::symmetric(22, 16)),
            )
            .show(ui, |ui| {
                self.banner(ui);
                match self.screen {
                    Screen::Library => self.library_screen(ui),
                    Screen::Setup => self.setup_screen(ui),
                    Screen::Live => self.live_screen(ui),
                    Screen::Compare => self.compare_screen(ui),
                    Screen::History => self.history_screen(ui),
                }
            });
        self.help_dialog(&ctx);
        self.confirm_dialog(&ctx);
    }
}

impl eframe::App for App {
    /// Also runs while the window is minimised, so a session's events never pile up.
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.poll(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.show(ui);
    }
}

/// Scrolls the rest of a screen when the window is too small for it.
pub(crate) fn scroll(ui: &mut Ui, name: &str, contents: impl FnOnce(&mut Ui)) {
    // The bar goes into the window's margin, next to the contents instead of on top of them.
    const BAR: f32 = 14.0;
    let mut room = ui.available_rect_before_wrap();
    let width = room.width();
    room.max.x += BAR;
    ui.scope_builder(egui::UiBuilder::new().max_rect(room), |ui| {
        ScrollArea::vertical()
            .id_salt(name)
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.set_max_width(width);
                contents(ui);
            });
    });
}
