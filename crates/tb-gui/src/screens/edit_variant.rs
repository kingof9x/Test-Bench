//! The form for one variant: how to launch the program, and under which conditions.

use std::path::Path;

use eframe::egui::{Align, ComboBox, Layout, Response, RichText, TextEdit, Ui};
use tb_core::{Id, LaunchSpec, Os, Priority, Variant, Workload, new_id};

use super::library::Editor;
use crate::app::{App, scroll};
use crate::backend::FileDialog;
use crate::text;
use crate::theme::{self, muted, small};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Exe,
    Steam,
    Umu,
    Wine,
    Attach,
    Command,
}

impl Kind {
    const ALL: [Self; 6] = [
        Self::Exe,
        Self::Steam,
        Self::Umu,
        Self::Wine,
        Self::Attach,
        Self::Command,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Exe => "Program (exe)",
            Self::Steam => "Steam game",
            Self::Umu => "Proton, through umu-run (Linux)",
            Self::Wine => "Wine (Linux)",
            Self::Attach => "Attach to a running program",
            Self::Command => "Command line",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Exe => "Starts a program directly. The most exact choice.",
            Self::Steam => {
                "Starts the game through Steam, the way you play it. On Linux, Steam decides which Proton version is used."
            }
            Self::Umu => {
                "Runs a Windows program with a Proton version of your choice, without Steam. Good for comparing Proton versions."
            }
            Self::Wine => "Runs a Windows program with Wine.",
            Self::Attach => {
                "Measures a program you start yourself. TestIng-bench waits until it appears."
            }
            Self::Command => {
                "Runs a line in the system's shell, for scripts and command line tools."
            }
        }
    }
}

/// A text field that a file dialog can fill in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathField {
    Path,
    Cwd,
    Prefix,
    Proton,
    WineBin,
}

/// Everything is kept as typed, so switching the kind back and forth loses nothing.
#[derive(Debug, Clone)]
pub struct Form {
    workload: Id,
    id: Id,
    is_new: bool,
    taken: Vec<String>,
    pub name: String,
    pub kind: Kind,
    pub path: String,
    pub args: String,
    pub cwd: String,
    pub app_id: String,
    pub process: String,
    pub proton: String,
    pub prefix: String,
    pub game_id: String,
    pub wine_bin: String,
    pub line: String,
    pub env: Vec<(String, String)>,
    pub cores: String,
    pub priority: Priority,
    pub version: String,
    tried: bool,
    /// The path that was last looked up on disk, and whether it was there.
    checked: (String, bool),
}

fn optional(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Windows' "Copy as path" puts quotes around it.
fn path_text(text: &str) -> String {
    text.trim().trim_matches('"').to_owned()
}

impl Form {
    pub fn new(workload: &Workload) -> Self {
        Self {
            workload: workload.id.clone(),
            id: new_id(),
            is_new: true,
            taken: workload.variants.iter().map(|v| v.name.clone()).collect(),
            name: String::new(),
            kind: Kind::Exe,
            path: String::new(),
            args: String::new(),
            cwd: String::new(),
            app_id: String::new(),
            process: String::new(),
            proton: String::new(),
            prefix: String::new(),
            game_id: String::new(),
            wine_bin: String::new(),
            line: String::new(),
            env: Vec::new(),
            cores: String::new(),
            priority: Priority::Normal,
            version: String::new(),
            tried: false,
            checked: (String::new(), true),
        }
    }

    pub fn edit(workload: &Workload, v: &Variant) -> Self {
        let mut f = Self::new(workload);
        f.id = v.id.clone();
        f.is_new = false;
        f.taken = workload
            .variants
            .iter()
            .filter(|other| other.id != v.id)
            .map(|other| other.name.clone())
            .collect();
        f.name = v.name.clone();
        f.env = v.env.clone().into_iter().collect();
        f.cores = text::format_cores(v.affinity);
        f.priority = v.priority;
        f.version = v.software_version.clone().unwrap_or_default();
        let open = |text: &Option<String>| text.clone().unwrap_or_default();
        match &v.launch {
            LaunchSpec::Exe { path, args, cwd } => {
                f.kind = Kind::Exe;
                (f.path, f.args, f.cwd) = (path.clone(), text::join_args(args), open(cwd));
            }
            LaunchSpec::Steam {
                app_id,
                process_name,
                args,
            } => {
                f.kind = Kind::Steam;
                f.app_id = app_id.to_string();
                (f.process, f.args) = (process_name.clone(), text::join_args(args));
            }
            LaunchSpec::Umu {
                exe,
                args,
                proton_path,
                prefix,
                game_id,
            } => {
                f.kind = Kind::Umu;
                (f.path, f.args) = (exe.clone(), text::join_args(args));
                (f.proton, f.prefix, f.game_id) = (open(proton_path), open(prefix), open(game_id));
            }
            LaunchSpec::Wine {
                exe,
                args,
                prefix,
                wine_bin,
            } => {
                f.kind = Kind::Wine;
                (f.path, f.args) = (exe.clone(), text::join_args(args));
                (f.prefix, f.wine_bin) = (open(prefix), open(wine_bin));
            }
            LaunchSpec::Attach { process_name } => {
                f.kind = Kind::Attach;
                f.process = process_name.clone();
            }
            LaunchSpec::Command { line, cwd } => {
                f.kind = Kind::Command;
                (f.line, f.cwd) = (line.clone(), open(cwd));
            }
        }
        f
    }

    fn name_error(&self) -> Option<String> {
        let name = self.name.trim();
        if name.is_empty() {
            Some("Give it a name, such as the version you are testing".into())
        } else if self.taken.iter().any(|t| t.eq_ignore_ascii_case(name)) {
            Some("Another variant of this workload already has this name".into())
        } else {
            None
        }
    }

    fn path_error(&self) -> Option<String> {
        (matches!(self.kind, Kind::Exe | Kind::Umu | Kind::Wine)
            && path_text(&self.path).is_empty())
        .then(|| "Choose the program to run".into())
    }

    fn process_error(&self) -> Option<String> {
        (matches!(self.kind, Kind::Steam | Kind::Attach) && self.process.trim().is_empty()).then(
            || "Enter the program's process name, such as game.exe (Task Manager > Details shows it)".into(),
        )
    }

    fn app_id_error(&self) -> Option<String> {
        (self.kind == Kind::Steam && self.app_id.trim().parse::<u32>().is_err())
            .then(|| "Enter the number from the game's store page address, such as 1091370".into())
    }

    fn line_error(&self) -> Option<String> {
        (self.kind == Kind::Command && self.line.trim().is_empty())
            .then(|| "Enter the command to run".into())
    }

    /// The finished variant, or None if something still has to be corrected.
    pub fn build(&self) -> Option<Variant> {
        let problem = self
            .name_error()
            .or(self.path_error())
            .or(self.process_error())
            .or(self.app_id_error())
            .or(self.line_error());
        if problem.is_some() {
            return None;
        }
        let args = text::split_args(&self.args);
        let process_name = self.process.trim().to_owned();
        let exe = path_text(&self.path);
        let launch = match self.kind {
            Kind::Exe => LaunchSpec::Exe {
                path: exe,
                args,
                cwd: optional(&path_text(&self.cwd)),
            },
            Kind::Steam => LaunchSpec::Steam {
                app_id: self.app_id.trim().parse().ok()?,
                process_name,
                args,
            },
            Kind::Umu => LaunchSpec::Umu {
                exe,
                args,
                proton_path: optional(&self.proton),
                prefix: optional(&self.prefix),
                game_id: optional(&self.game_id),
            },
            Kind::Wine => LaunchSpec::Wine {
                exe,
                args,
                prefix: optional(&self.prefix),
                wine_bin: optional(&self.wine_bin),
            },
            Kind::Attach => LaunchSpec::Attach { process_name },
            Kind::Command => LaunchSpec::Command {
                line: self.line.trim().to_owned(),
                cwd: optional(&path_text(&self.cwd)),
            },
        };
        Some(Variant {
            id: self.id.clone(),
            name: self.name.trim().to_owned(),
            launch,
            env: text::env_map(&self.env).ok()?,
            affinity: text::parse_cores(&self.cores).ok()?,
            priority: self.priority,
            software_version: optional(&self.version),
        })
    }

    fn set(&mut self, field: PathField, value: String) {
        *match field {
            PathField::Path => &mut self.path,
            PathField::Cwd => &mut self.cwd,
            PathField::Prefix => &mut self.prefix,
            PathField::Proton => &mut self.proton,
            PathField::WineBin => &mut self.wine_bin,
        } = value;
    }

    /// A program that is not there is worth a remark, but it may be meant for the other system.
    fn missing_file(&mut self) -> bool {
        let path = path_text(&self.path);
        let local = path.as_bytes().get(1) == Some(&b':') || path.starts_with('/');
        if !local
            || !text::runs_here(&LaunchSpec::Exe {
                path: path.clone(),
                args: vec![],
                cwd: None,
            })
        {
            return false;
        }
        if self.checked.0 != path {
            self.checked = (path.clone(), Path::new(&path).is_file());
        }
        !self.checked.1
    }
}

/// A label above a text field, and what is wrong with it below.
pub(super) fn input(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    error: Option<String>,
) -> Response {
    let name = ui.label(muted(label));
    let mut edit = TextEdit::singleline(value)
        .hint_text(hint)
        .desired_width(f32::INFINITY);
    if error.is_some() {
        edit = edit.background_color(eframe::egui::Color32::from_rgb(0x2a, 0x17, 0x15));
    }
    let response = ui.add(edit).labelled_by(name.id);
    show_error(ui, error);
    ui.add_space(3.0);
    response
}

pub(super) fn show_error(ui: &mut Ui, error: Option<String>) {
    if let Some(error) = error {
        theme::paragraph(ui, RichText::new(error).color(theme::BAD).size(12.0));
    }
}

/// The heading of an editor. Returns (save, cancel).
pub(super) fn editor_heading(ui: &mut Ui, title: &str) -> (bool, bool) {
    let (mut save, mut cancel) = (false, false);
    theme::from_right(ui, 32.0, |ui| {
        save = ui.add(theme::primary("Save")).clicked();
        cancel = ui.add(theme::secondary("Cancel")).clicked();
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            theme::title(ui, title);
        });
    });
    ui.add_space(6.0);
    (save, cancel)
}

impl App {
    pub(crate) fn variant_editor(&mut self, ui: &mut Ui) {
        let mut browse = None;
        let Some(Editor::Variant(form)) = &mut self.library.editing else {
            return;
        };
        let workload = self.workloads.iter().find(|w| w.id == form.workload);
        let title = match (form.is_new, workload) {
            (true, Some(w)) => format!("New variant of {}", w.name),
            _ => format!("Edit {}", form.name),
        };
        let (save, cancel) = editor_heading(ui, &title);
        form.tried |= save;
        let tried = form.tried;
        let when_tried = |error: Option<String>| error.filter(|_| tried);

        scroll(ui, "variant form", |ui| {
            theme::split(ui, "variant form", &[1.2, 1.0], |column, ui| {
                if column == 0 {
                    theme::card(ui, |ui| {
                        let error = when_tried(form.name_error());
                        input(
                            ui,
                            "Name",
                            &mut form.name,
                            "Version 2.1, or Proton 9.0-4",
                            error,
                        );
                        ui.label(muted("How to start it"));
                        ComboBox::from_id_salt("kind")
                            .width(ui.available_width())
                            .selected_text(form.kind.label())
                            .show_ui(ui, |ui| {
                                for kind in Kind::ALL {
                                    ui.selectable_value(&mut form.kind, kind, kind.label());
                                }
                            });
                        theme::paragraph(ui, small(form.kind.hint()));
                        ui.add_space(4.0);
                        launch_fields(ui, form, tried, &mut browse);
                    });
                } else {
                    condition_cards(ui, form, self.machine.logical_cpus);
                }
            });
        });

        let built = if save { form.build() } else { None };
        let (is_new, workload) = (form.is_new, workload.cloned());
        if let Some((field, folder)) = browse {
            self.browse(ui, field, folder);
        }
        if cancel {
            self.library.editing = None;
        }
        if let (Some(variant), Some(mut workload)) = (built, workload) {
            self.library.variant = Some(variant.id.clone());
            match workload.variants.iter_mut().find(|v| v.id == variant.id) {
                Some(existing) => *existing = variant,
                None => workload.variants.push(variant),
            }
            tracing::info!(is_new, "variant saved");
            self.library.editing = None;
            self.save_workload(ui.ctx(), workload);
        }
    }

    fn browse(&mut self, ui: &Ui, field: PathField, folder: bool) {
        self.spawn(
            ui.ctx(),
            "Choosing a file",
            move |backend| {
                let dialog = if folder {
                    FileDialog::Folder {
                        title: "Choose a folder",
                    }
                } else {
                    FileDialog::Open {
                        title: "Choose the program",
                        filter: (cfg!(windows))
                            .then_some(("Programs", &["exe", "bat", "cmd"] as &[_])),
                    }
                };
                Ok(backend.choose_file(dialog))
            },
            move |app, _, path| {
                if let (Some(path), Some(Editor::Variant(form))) = (path, &mut app.library.editing)
                {
                    form.set(field, path.to_string_lossy().into_owned());
                }
            },
        );
    }
}

fn path_input(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    error: Option<String>,
    target: (PathField, bool),
    browse: &mut Option<(PathField, bool)>,
) {
    let name = ui.label(muted(label));
    theme::from_right(ui, 26.0, |ui| {
        if ui.button("Browse…").clicked() {
            *browse = Some(target);
        }
        ui.add(
            TextEdit::singleline(value)
                .hint_text(hint)
                .desired_width(f32::INFINITY),
        )
        .labelled_by(name.id);
    });
    show_error(ui, error);
    ui.add_space(3.0);
}

fn launch_fields(
    ui: &mut Ui,
    form: &mut Form,
    tried: bool,
    browse: &mut Option<(PathField, bool)>,
) {
    let kind = form.kind;
    let when_tried = |error: Option<String>| error.filter(|_| tried);
    if kind == Kind::Steam {
        let error = when_tried(form.app_id_error());
        input(ui, "Steam app number", &mut form.app_id, "1091370", error);
    }
    if matches!(kind, Kind::Steam | Kind::Attach) {
        let error = when_tried(form.process_error());
        input(ui, "Process name", &mut form.process, "game.exe", error);
    }
    if matches!(kind, Kind::Exe | Kind::Umu | Kind::Wine) {
        let error = when_tried(form.path_error());
        let hint = if kind == Kind::Exe && cfg!(windows) {
            r"C:\Games\Example\game.exe"
        } else {
            "/games/example/game.exe"
        };
        path_input(
            ui,
            "Program",
            &mut form.path,
            hint,
            error,
            (PathField::Path, false),
            browse,
        );
        if form.missing_file() {
            theme::warning(ui, "There is no such file on this computer right now.");
        }
    }
    if kind == Kind::Command {
        let error = when_tried(form.line_error());
        input(ui, "Command", &mut form.line, "7z b", error);
    }
    if !matches!(kind, Kind::Attach | Kind::Command) {
        input(
            ui,
            "Arguments",
            &mut form.args,
            "--benchmark \"scene one\"",
            None,
        );
    }
    if kind == Kind::Umu {
        path_input(
            ui,
            "Proton version (a folder, or a name such as GE-Proton)",
            &mut form.proton,
            "newest UMU-Proton",
            None,
            (PathField::Proton, true),
            browse,
        );
    }
    if matches!(kind, Kind::Umu | Kind::Wine) {
        path_input(
            ui,
            "Wine prefix",
            &mut form.prefix,
            "the default one",
            None,
            (PathField::Prefix, true),
            browse,
        );
    }
    if kind == Kind::Umu {
        input(
            ui,
            "Game ID for umu's fixes",
            &mut form.game_id,
            "umu-1091370",
            None,
        );
    }
    if kind == Kind::Wine {
        path_input(
            ui,
            "Wine program",
            &mut form.wine_bin,
            "wine",
            None,
            (PathField::WineBin, false),
            browse,
        );
    }
    if matches!(kind, Kind::Exe | Kind::Command) {
        path_input(
            ui,
            "Start in folder",
            &mut form.cwd,
            if kind == Kind::Exe {
                "the program's own folder"
            } else {
                "not set"
            },
            None,
            (PathField::Cwd, true),
            browse,
        );
    }
}

fn condition_cards(ui: &mut Ui, form: &mut Form, cpus: Option<usize>) {
    theme::card(ui, |ui| {
        ui.label(muted("Environment variables"));
        let mut remove = None;
        for (i, (name, value)) in form.env.iter_mut().enumerate() {
            theme::from_right(ui, 26.0, |ui| {
                if ui.button("×").on_hover_text("Remove").clicked() {
                    remove = Some(i);
                }
                let half = (ui.available_width() - 8.0) / 2.0;
                ui.add(
                    TextEdit::singleline(value)
                        .hint_text("value")
                        .desired_width(half - 8.0),
                );
                ui.add(
                    TextEdit::singleline(name)
                        .hint_text("NAME")
                        .desired_width(f32::INFINITY),
                );
            });
        }
        if let Some(i) = remove {
            form.env.remove(i);
        }
        if ui.button("+ Add variable").clicked() {
            form.env.push(Default::default());
        }
        show_error(ui, text::env_map(&form.env).err());
        if matches!(form.kind, Kind::Steam | Kind::Attach) {
            theme::paragraph(
                ui,
                small(
                    "Steam or you start the program here, not TestIng-bench, so these variables, the CPU cores and the priority may not reach it.",
                ),
            );
        }
    });
    ui.add_space(6.0);
    theme::card(ui, |ui| {
        let hint = match cpus {
            Some(n) => format!("all (0-{})", n.saturating_sub(1)),
            None => "all".into(),
        };
        let error = text::parse_cores(&form.cores).err();
        input(ui, "CPU cores it may use", &mut form.cores, &hint, error);
        ui.horizontal(|ui| {
            ui.label(muted("Priority"));
            for (priority, label) in [
                (Priority::Low, "Low"),
                (Priority::Normal, "Normal"),
                (Priority::High, "High"),
            ] {
                ui.selectable_value(&mut form.priority, priority, label);
            }
        });
        if form.priority == Priority::High && Os::current() == Os::Linux {
            theme::paragraph(ui, small("High priority needs extra permissions on Linux."));
        }
        ui.add_space(4.0);
        input(ui, "Software version", &mut form.version, "2.1.0", None);
        theme::paragraph(
            ui,
            small("Used to line up results over time in History > Progress."),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tb_core::WorkloadKind;

    #[test]
    fn every_kind_of_launch_survives_the_form() {
        let args = vec!["--a".to_string(), "b c".into()];
        let some = |s: &str| Some(s.to_string());
        let launches = [
            LaunchSpec::Exe {
                path: r"C:\x y\a.exe".into(),
                args: args.clone(),
                cwd: some(r"C:\x y"),
            },
            LaunchSpec::Steam {
                app_id: 480,
                process_name: "a.exe".into(),
                args: args.clone(),
            },
            LaunchSpec::Umu {
                exe: "/a.exe".into(),
                args: args.clone(),
                proton_path: some("GE-Proton"),
                prefix: some("/p"),
                game_id: some("umu-1"),
            },
            LaunchSpec::Wine {
                exe: "/a.exe".into(),
                args,
                prefix: None,
                wine_bin: some("/opt/wine"),
            },
            LaunchSpec::Attach {
                process_name: "a.exe".into(),
            },
            LaunchSpec::Command {
                line: "echo hi".into(),
                cwd: None,
            },
        ];
        let mut w = Workload::new("w", WorkloadKind::App);
        for launch in launches {
            let mut v = Variant::new("v", launch);
            v.env.insert("A".into(), "1 2".into());
            v.affinity = Some(0b1011);
            v.priority = Priority::High;
            v.software_version = some("1.2");
            w.variants = vec![v.clone()];
            assert_eq!(Form::edit(&w, &v).build(), Some(v));
        }
    }

    #[test]
    fn a_form_with_mistakes_does_not_build() {
        let mut w = Workload::new("w", WorkloadKind::App);
        let mut form = Form::new(&w);
        (form.name, form.path) = ("v".into(), "\"a.exe\"".into());
        assert!(
            matches!(form.build().unwrap().launch, LaunchSpec::Exe { path, .. } if path == "a.exe")
        );
        form.cores = "x".into();
        assert!(form.build().is_none());
        form.cores.clear();
        w.variants.push(form.build().unwrap());
        let mut second = Form::new(&w);
        (second.name, second.path) = ("V".into(), "b.exe".into());
        assert!(second.build().is_none(), "the name is taken");
    }
}
