//! Workloads and their variants.

use eframe::egui::{
    Align, Color32, Context, Frame, Layout, Margin, RichText, ScrollArea, Sense, Ui, vec2,
};
use tb_core::{
    Cooldown, FrameSource, Id, LaunchSpec, Os, Priority, Protocol, Slot, StopCondition,
    ThroughputRule, Variant, Workload, WorkloadKind, new_id,
};
use tb_runner::session::SessionRequest;

use super::{edit_variant, edit_workload};
use crate::app::{App, Confirm, Screen, date, scroll};
use crate::text;
use crate::theme::{self, Pill, Table, muted, small};

#[derive(Default)]
pub struct State {
    pub workload: Option<Id>,
    pub variant: Option<Id>,
    pub editing: Option<Editor>,
}

pub enum Editor {
    Workload(Box<edit_workload::Form>),
    Variant(Box<edit_variant::Form>),
}

enum Action {
    AddVariant,
    EditVariant(Id),
    CopyVariant(Id),
    DeleteVariant(Id),
    EditWorkload,
    DeleteWorkload,
    Compare,
    RunOnce,
}

pub fn stop_text(stop: StopCondition) -> String {
    match stop {
        StopCondition::ProcessExit { max_s: None } => "When the program exits".into(),
        StopCondition::ProcessExit { max_s: Some(s) } => {
            format!("When the program exits, at most {}", text::about(s))
        }
        StopCondition::Duration { seconds } => format!("After {seconds:.0} s"),
    }
}

/// Workloads that use the small test program that ships with the app.
pub fn demo_workloads(test_app: &str) -> Vec<Workload> {
    let variant = |name: &str, args: &str| {
        Variant::new(
            name,
            LaunchSpec::Exe {
                path: test_app.into(),
                args: text::split_args(args),
                cwd: None,
            },
        )
    };
    let mut load = Workload::new("Demo workload", WorkloadKind::App);
    load.note = "B does a third more work than A".into();
    load.throughput = Some(ThroughputRule {
        pattern: r"throughput: ([\d.]+)".into(),
        unit: "units/s".into(),
        higher_is_better: true,
    });
    load.variants = vec![
        variant("Demo A", "load --work 150"),
        variant("Demo B", "load --work 200"),
    ];
    let mut all = vec![load];
    if cfg!(windows) {
        let mut frames = Workload::new("Demo frames", WorkloadKind::Game);
        frames.note = "A draws 60 frames a second, B 50".into();
        frames.variants = vec![
            variant("Demo 60 fps", "frames --fps 60 --seconds 8"),
            variant("Demo 50 fps", "frames --fps 50 --seconds 8"),
        ];
        all.push(frames);
    }
    all
}

impl App {
    pub(crate) fn selected_workload(&self) -> Option<&Workload> {
        self.library
            .workload
            .as_ref()
            .and_then(|id| self.workloads.iter().find(|w| w.id == *id))
            .or(self.workloads.first())
    }

    /// The last run of a variant that recorded anything.
    pub(crate) fn last_run(&self, variant: &str) -> Option<chrono::DateTime<chrono::Utc>> {
        self.sessions
            .iter()
            .filter(|entry| entry.runs.iter().any(|run| run.variant_id == variant))
            .map(|entry| entry.session.started_at)
            .max()
    }

    pub(crate) fn library_screen(&mut self, ui: &mut Ui) {
        match self.library.editing {
            Some(Editor::Workload(_)) => return self.workload_editor(ui),
            Some(Editor::Variant(_)) => return self.variant_editor(ui),
            None => {}
        }
        if !self.loaded {
            if self.busy() {
                ui.label(muted("Loading the library…"));
            } else if ui.add(theme::secondary("Try again")).clicked() {
                self.reload(ui.ctx());
            }
            return;
        }
        if self.workloads.is_empty() {
            return self.empty_library(ui);
        }
        let height = ui.available_height();
        let list = (ui.available_width() * 0.35).clamp(220.0, 330.0);
        let rest = ui.available_width() - list - 12.0;
        theme::split(ui, "library", &[list, rest], |i, ui| {
            if i == 0 {
                self.workload_list(ui, height);
            } else {
                scroll(ui, "workload", |ui| self.workload_details(ui));
            }
        });
    }

    fn empty_library(&mut self, ui: &mut Ui) {
        theme::title(ui, "Welcome to TestIng-bench");
        ui.add_space(6.0);
        let (mut demo, mut own) = (false, false);
        theme::card(ui, |ui| {
            ui.set_max_width(620.0);
            theme::paragraph(
                ui,
                "This tool runs two versions of something in turns, records what each one uses, and tells you whether the difference is real or just noise.",
            );
            ui.add_space(6.0);
            for step in [
                "1.  Add a workload: the thing you want to test, such as a game or an export.",
                "2.  Give it two variants: the two ways to run it that you want to compare.",
                "3.  Press Compare variants, and let it run.",
            ] {
                theme::paragraph(ui, step);
            }
            ui.add_space(6.0);
            theme::paragraph(
                ui,
                muted(
                    "To see how it works first, add the demo. It uses a small test program that comes with the app, and a comparison takes a few minutes.",
                ),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                demo = ui.add(theme::primary("Add the demo workload")).clicked();
                own = ui.add(theme::secondary("+ Add workload")).clicked();
            });
        });
        if demo {
            self.add_demo(ui.ctx());
        }
        if own {
            self.library.editing = Some(Editor::Workload(Box::default()));
        }
    }

    fn add_demo(&mut self, ctx: &Context) {
        let name = format!("tb-testapp{}", std::env::consts::EXE_SUFFIX);
        let path = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join(&name)))
            .unwrap_or_else(|| name.clone().into());
        if !path.is_file() {
            self.problem(format!(
                "The demo needs {name}, and it is not in the folder of this app ({}). The workload was added, but it cannot run until the file is there.",
                path.parent().unwrap_or(&path).display()
            ));
        }
        let all = demo_workloads(&path.to_string_lossy());
        self.library.workload = Some(all[0].id.clone());
        for workload in all {
            self.save_workload(ctx, workload);
        }
    }

    fn workload_list(&mut self, ui: &mut Ui, height: f32) {
        let selected = self.selected_workload().map(|w| w.id.clone());
        let mut add = false;
        Frame::new()
            .fill(theme::CARD)
            .stroke((1.0, theme::LINE))
            .corner_radius(8)
            .inner_margin(8)
            .show(ui, |ui| {
                ui.set_min_size(vec2(ui.available_width(), height - 18.0));
                ScrollArea::vertical()
                    .max_height(height - 18.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for w in &self.workloads {
                            let on = selected.as_ref() == Some(&w.id);
                            let response = Frame::new()
                                .fill(if on {
                                    theme::ACTIVE
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .corner_radius(6)
                                .inner_margin(Margin::symmetric(10, 9))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    theme::line(ui, theme::bold(&w.name, 13.5));
                                    let count = match w.variants.len() {
                                        1 => "1 variant".into(),
                                        n => format!("{n} variants"),
                                    };
                                    let note = if w.note.is_empty() {
                                        count
                                    } else {
                                        format!("{} · {count}", w.note)
                                    };
                                    theme::line(ui, small(note));
                                })
                                .response
                                .interact(Sense::click());
                            response.widget_info(|| {
                                eframe::egui::WidgetInfo::selected(
                                    eframe::egui::Role::Button,
                                    true,
                                    on,
                                    format!("Workload {}", w.name),
                                )
                            });
                            if response.clicked() {
                                self.library.workload = Some(w.id.clone());
                                self.library.variant = None;
                            }
                        }
                        ui.add_space(4.0);
                        add = ui
                            .add(
                                eframe::egui::Button::new(
                                    RichText::new("+ Add workload").color(theme::A_TINT),
                                )
                                .frame(false),
                            )
                            .clicked();
                    });
            });
        if add {
            self.library.editing = Some(Editor::Workload(Box::default()));
        }
    }

    fn workload_details(&mut self, ui: &mut Ui) {
        let Some(workload) = self.selected_workload().cloned() else {
            return;
        };
        let selected = self
            .library
            .variant
            .as_ref()
            .and_then(|id| workload.variant(id))
            .or(workload.variants.first())
            .cloned();
        let mut action = None;

        ui.horizontal(|ui| {
            theme::from_right(ui, 32.0, |ui| {
                if theme::link(ui, "Delete").clicked() {
                    action = Some(Action::DeleteWorkload);
                }
                if theme::link(ui, "Edit").clicked() {
                    action = Some(Action::EditWorkload);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    theme::title(ui, &workload.name);
                    let kind = match workload.kind {
                        WorkloadKind::Game => "game",
                        WorkloadKind::App => "app",
                    };
                    let frames = if workload.capture_frames { "on" } else { "off" };
                    theme::pill(ui, format!("{kind} · frames {frames}"), Pill::Plain);
                });
            });
        });
        ui.add_space(4.0);

        theme::card(ui, |ui| {
            if workload.variants.is_empty() {
                theme::paragraph(
                    ui,
                    muted(
                        "A variant is one way to run this workload: a version of the program, or a runtime such as Proton. Add two to compare them.",
                    ),
                );
            } else {
                let mut table = Table::new(ui, "variants", &[1.1, 1.3, 50.0, 50.0, 112.0]);
                table.header(ui, &["Variant", "Launch", "Runs on", "Last run", ""]);
                for (row, v) in workload.variants.iter().enumerate() {
                    let on = selected.as_ref().is_some_and(|s| s.id == v.id);
                    let mut pick = false;
                    table.row(ui, |i, ui| match i {
                        0 => {
                            let kind = match row {
                                0 => Pill::Side(Slot::A),
                                1 => Pill::Side(Slot::B),
                                _ => Pill::Plain,
                            };
                            if on {
                                ui.painter().vline(
                                    ui.max_rect().left() - 7.0,
                                    ui.max_rect().shrink2(vec2(0.0, 6.0)).y_range(),
                                    (2.0, theme::NEUTRAL),
                                );
                            }
                            pick |= theme::pill(ui, &v.name, kind)
                                .interact(Sense::click())
                                .clicked();
                        }
                        1 => {
                            let launch = v.launch.describe();
                            pick |= theme::line(ui, launch).interact(Sense::click()).clicked();
                        }
                        2 => {
                            let color = if self.backend.can_run(&v.launch) {
                                theme::TEXT
                            } else {
                                theme::MUTED
                            };
                            ui.label(RichText::new(text::runs_on(&v.launch)).color(color));
                        }
                        3 => {
                            let last = self.last_run(&v.id).map_or("—".into(), date);
                            theme::line(ui, last);
                        }
                        _ => {
                            ui.spacing_mut().button_padding.x = 0.0;
                            for (text, act) in [
                                ("Edit", Action::EditVariant(v.id.clone())),
                                ("Copy", Action::CopyVariant(v.id.clone())),
                                ("Delete", Action::DeleteVariant(v.id.clone())),
                            ] {
                                if theme::link(ui, text).clicked() {
                                    action = Some(act);
                                }
                            }
                        }
                    });
                    if pick {
                        self.library.variant = Some(v.id.clone());
                    }
                }
            }
            if ui
                .add(
                    eframe::egui::Button::new(RichText::new("+ Add variant").color(theme::A_TINT))
                        .frame(false),
                )
                .clicked()
            {
                action = Some(Action::AddVariant);
            }
        });
        ui.add_space(6.0);

        theme::cards(
            ui,
            "settings",
            &[1.0, 1.0],
            |_| theme::LINE,
            |i, ui| {
                if i == 0 {
                    workload_card(ui, &workload);
                } else {
                    variant_card(ui, &workload, selected.as_ref());
                }
            },
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let two = workload.variants.len() >= 2;
            if ui
                .add_enabled(two, theme::primary("Compare variants…"))
                .on_disabled_hover_text("Add a second variant first.")
                .clicked()
            {
                action = Some(Action::Compare);
            }
            let once = selected
                .as_ref()
                .map(|v| format!("Runs {} one time, without a comparison.", v.name));
            if ui
                .add_enabled(once.is_some(), theme::secondary("Run once"))
                .on_hover_text(once.unwrap_or_default())
                .clicked()
            {
                action = Some(Action::RunOnce);
            }
        });
        if let Some(action) = action {
            self.library_action(ui.ctx(), workload, selected, action);
        }
    }

    fn library_action(
        &mut self,
        ctx: &Context,
        mut workload: Workload,
        selected: Option<Variant>,
        action: Action,
    ) {
        match action {
            Action::AddVariant => {
                self.library.editing = Some(Editor::Variant(Box::new(edit_variant::Form::new(
                    &workload,
                ))));
            }
            Action::EditVariant(id) => {
                if let Some(v) = workload.variant(&id) {
                    self.library.editing = Some(Editor::Variant(Box::new(
                        edit_variant::Form::edit(&workload, v),
                    )));
                }
            }
            Action::CopyVariant(id) => {
                let Some(at) = workload.variants.iter().position(|v| v.id == id) else {
                    return;
                };
                let mut copy = workload.variants[at].clone();
                copy.id = new_id();
                let base = format!("{} copy", copy.name);
                copy.name = base.clone();
                let mut number = 2;
                while workload.variant(&copy.name).is_some() {
                    copy.name = format!("{base} {number}");
                    number += 1;
                }
                self.library.variant = Some(copy.id.clone());
                workload.variants.insert(at + 1, copy);
                self.save_workload(ctx, workload);
            }
            Action::DeleteVariant(id) => {
                let name = workload.variant(&id).map(|v| v.name.clone());
                self.confirm = Some(Confirm {
                    title: format!("Delete {}?", name.unwrap_or_default()),
                    text: "The variant's settings are removed from the library. Results you have already recorded stay in History.".into(),
                    button: "Delete variant",
                    action: Box::new(move |app, ctx| {
                        workload.variants.retain(|v| v.id != id);
                        app.save_workload(ctx, workload);
                    }),
                });
            }
            Action::EditWorkload => {
                self.library.editing = Some(Editor::Workload(Box::new(edit_workload::Form::edit(
                    &workload,
                ))));
            }
            Action::DeleteWorkload => {
                self.confirm = Some(Confirm {
                    title: format!("Delete {}?", workload.name),
                    text: "The workload and its variants are removed from the library. Results you have already recorded stay in History.".into(),
                    button: "Delete workload",
                    action: Box::new(move |app, ctx| {
                        app.workloads.retain(|w| w.id != workload.id);
                        app.library.workload = None;
                        app.spawn(
                            ctx,
                            "Deleting",
                            move |backend| backend.delete_workload(&workload.id),
                            |app, ctx, ()| app.reload(ctx),
                        );
                    }),
                });
            }
            Action::Compare => {
                self.setup.choose(&workload, None, None, &*self.backend);
                self.go(Screen::Setup);
            }
            Action::RunOnce => {
                let Some(variant) = selected else { return };
                self.setup.add_to = None;
                self.start(
                    ctx,
                    SessionRequest {
                        variant_a: variant.id,
                        variant_b: None,
                        protocol: Protocol {
                            measured_runs: 1,
                            warmup_runs: 0,
                            cooldown: Cooldown {
                                seconds: 0.0,
                                temp_margin_c: None,
                                max_seconds: None,
                            },
                            ..Protocol::default()
                        },
                        workload,
                    },
                );
            }
        }
    }
}

fn workload_card(ui: &mut Ui, workload: &Workload) {
    ui.label(muted("Stop condition"));
    theme::field(ui, "Mode", stop_text(workload.stop));
    let trim = match (workload.trim, workload.discard_first_s > 0.0) {
        (Some(t), _) => format!("Marker {} → marker {}", t.from, t.to),
        (None, true) => format!("First {:.0} s ignored", workload.discard_first_s),
        (None, false) => "Whole run counts".into(),
    };
    theme::field(ui, "Trim", trim);
    let source = match Os::current() {
        Os::Windows => FrameSource::PresentMon,
        Os::Linux => FrameSource::MangoHud,
    };
    let frames = if workload.capture_frames {
        source.label()
    } else {
        "Off"
    };
    theme::field(ui, "Frame capture", frames);
    if let Some(rule) = &workload.throughput {
        theme::field(ui, "Throughput", format!("From output, in {}", rule.unit));
    }
    if !workload.input_script.is_empty() {
        let steps = workload.input_script.len();
        theme::field(ui, "Scripted input", format!("{steps} step(s)"));
    }
}

fn variant_card(ui: &mut Ui, workload: &Workload, variant: Option<&Variant>) {
    let Some(v) = variant else {
        ui.label(muted("Environment"));
        return;
    };
    theme::line(ui, muted(format!("Environment for {}", v.name)));
    ui.add_space(2.0);
    let mono = |ui: &mut Ui, text: String| {
        theme::line(
            ui,
            RichText::new(text)
                .monospace()
                .color(Color32::from_rgb(0xcc, 0xff, 0xee)),
        );
    };
    for (name, value) in &v.env {
        mono(ui, format!("{name}={value}"));
    }
    if v.env.is_empty() {
        ui.label(small("No extra environment variables"));
    }
    if workload.capture_frames && !v.launch.runs_on(Os::Windows) {
        mono(ui, "MANGOHUD=1 (set by TestIng-bench)".into());
    }
    let cores = match v.affinity {
        Some(_) => format!("cores {}", text::format_cores(v.affinity)),
        None => "all cores".into(),
    };
    let priority = match v.priority {
        Priority::Low => "low",
        Priority::Normal => "normal",
        Priority::High => "high",
    };
    mono(ui, format!("{cores} · {priority} priority"));
    if let Some(version) = &v.software_version {
        mono(ui, format!("software version {version}"));
    }
}
