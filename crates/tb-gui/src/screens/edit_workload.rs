//! The form for a workload: when to stop, which part counts and what to read from it.

use eframe::egui::{Align, ComboBox, DragValue, Layout, RichText, TextEdit, Ui};
use tb_core::{
    InputAction, InputStep, MarkerTrim, StopCondition, ThroughputRule, Workload, WorkloadKind,
    stats,
};

use super::edit_variant::{editor_heading, input, show_error};
use super::library::Editor;
use crate::app::{App, scroll};
use crate::live::MARKER_KEYS;
use crate::theme::{self, muted, small};

pub struct Form {
    is_new: bool,
    /// Edited in place; the switches below say which optional parts count.
    pub workload: Workload,
    limit: bool,
    limit_s: f64,
    duration_s: f64,
    by_duration: bool,
    trim: bool,
    trim_range: MarkerTrim,
    pub throughput: bool,
    pub rule: ThroughputRule,
    pub sample: String,
    tried: bool,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            is_new: true,
            ..Self::edit(&Workload::new("", WorkloadKind::App))
        }
    }
}

impl Form {
    pub fn edit(workload: &Workload) -> Self {
        let mut form = Self {
            is_new: false,
            workload: workload.clone(),
            limit: false,
            limit_s: 600.0,
            duration_s: 60.0,
            by_duration: false,
            trim: workload.trim.is_some(),
            trim_range: workload.trim.unwrap_or(MarkerTrim { from: 1, to: 2 }),
            throughput: workload.throughput.is_some(),
            rule: workload.throughput.clone().unwrap_or(ThroughputRule {
                pattern: r"([\d.]+) MB/s".into(),
                unit: "MB/s".into(),
                higher_is_better: true,
            }),
            sample: String::new(),
            tried: false,
        };
        match workload.stop {
            StopCondition::ProcessExit { max_s } => {
                form.limit = max_s.is_some();
                form.limit_s = max_s.unwrap_or(form.limit_s);
            }
            StopCondition::Duration { seconds } => {
                (form.by_duration, form.duration_s) = (true, seconds);
            }
        }
        form
    }

    fn name_error(&self) -> Option<String> {
        self.workload
            .name
            .trim()
            .is_empty()
            .then(|| "Give the workload a name".into())
    }

    fn trim_error(&self) -> Option<String> {
        (self.trim && self.trim_range.from >= self.trim_range.to)
            .then(|| "The second marker has to come after the first".into())
    }

    fn pattern_error(&self) -> Option<String> {
        if !self.throughput {
            return None;
        }
        match regex::Regex::new(&self.rule.pattern) {
            Err(e) => {
                let text = e.to_string();
                let last = text.lines().last().unwrap_or_default();
                Some(format!(
                    "This pattern is not valid: {}",
                    last.trim_start_matches("error: ")
                ))
            }
            Ok(re) if re.captures_len() < 2 => {
                Some("Put the number in brackets, such as ([\\d.]+)".into())
            }
            Ok(_) => None,
        }
    }

    pub fn build(&self) -> Option<Workload> {
        if self
            .name_error()
            .or(self.trim_error())
            .or(self.pattern_error())
            .is_some()
        {
            return None;
        }
        let mut w = self.workload.clone();
        w.name = w.name.trim().into();
        w.note = w.note.trim().into();
        w.stop = if self.by_duration {
            StopCondition::Duration {
                seconds: self.duration_s,
            }
        } else {
            StopCondition::ProcessExit {
                max_s: self.limit.then_some(self.limit_s),
            }
        };
        w.trim = self.trim.then_some(self.trim_range);
        w.throughput = self.throughput.then(|| self.rule.clone());
        w.input_script.sort_by(|a, b| a.at_s.total_cmp(&b.at_s));
        Some(w)
    }
}

fn seconds(value: &mut f64, min: f64) -> DragValue<'_> {
    DragValue::new(value)
        .range(min..=86_400.0)
        .speed(0.5)
        .max_decimals(1)
        .suffix(" s")
}

impl App {
    pub(crate) fn workload_editor(&mut self, ui: &mut Ui) {
        let Some(Editor::Workload(form)) = &mut self.library.editing else {
            return;
        };
        let title = if form.is_new {
            "New workload".into()
        } else {
            format!("Edit {}", form.workload.name)
        };
        let (save, cancel) = editor_heading(ui, &title);
        form.tried |= save;

        scroll(ui, "workload form", |ui| {
            theme::split(ui, "workload form", &[1.0, 1.0], |column, ui| {
                if column == 0 {
                    basics(ui, form);
                    ui.add_space(6.0);
                    what_counts(ui, form);
                } else {
                    throughput(ui, form);
                    ui.add_space(6.0);
                    script(ui, &mut form.workload.input_script);
                }
            });
        });

        let built = if save { form.build() } else { None };
        if cancel {
            self.library.editing = None;
        }
        if let Some(workload) = built {
            self.library.editing = None;
            self.library.workload = Some(workload.id.clone());
            self.save_workload(ui.ctx(), workload);
        }
    }
}

fn basics(ui: &mut Ui, form: &mut Form) {
    let error = form.name_error().filter(|_| form.tried);
    theme::card(ui, |ui| {
        let w = &mut form.workload;
        input(ui, "Name", &mut w.name, "Example Game", error);
        input(
            ui,
            "Note",
            &mut w.note,
            "Built-in benchmark, high settings",
            None,
        );
        ui.horizontal(|ui| {
            ui.label(muted("Type"));
            let before = w.kind;
            ui.selectable_value(&mut w.kind, WorkloadKind::Game, "Game");
            ui.selectable_value(&mut w.kind, WorkloadKind::App, "Other software");
            if w.kind != before {
                w.capture_frames = w.kind == WorkloadKind::Game;
            }
        });
        ui.checkbox(
            &mut w.capture_frames,
            "Record frame times (FPS, lows, stutter)",
        );
    });
}

fn what_counts(ui: &mut Ui, form: &mut Form) {
    theme::card(ui, |ui| {
        ui.label(muted("When does a run end?"));
        ui.radio_value(
            &mut form.by_duration,
            false,
            "When the program closes by itself",
        );
        if !form.by_duration {
            ui.horizontal(|ui| {
                ui.add_space(22.0);
                ui.checkbox(&mut form.limit, "Give up after");
                ui.add_enabled(form.limit, seconds(&mut form.limit_s, 1.0));
            });
        }
        ui.horizontal(|ui| {
            ui.radio_value(&mut form.by_duration, true, "After a fixed time:");
            ui.add_enabled(form.by_duration, seconds(&mut form.duration_s, 1.0));
        });
        if form.by_duration {
            theme::paragraph(ui, small("The program is closed when the time is up."));
        } else {
            ui.checkbox(
                &mut form.workload.any_exit_code,
                "Also count runs that end with an error code",
            );
        }
        ui.add_space(6.0);
        ui.label(muted("Which part of a run counts?"));
        ui.horizontal(|ui| {
            ui.label("Ignore the first");
            ui.add(seconds(&mut form.workload.discard_first_s, 0.0));
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut form.trim, "Only from marker");
            ui.add_enabled(
                form.trim,
                DragValue::new(&mut form.trim_range.from).range(1..=99),
            );
            ui.label("to marker");
            ui.add_enabled(
                form.trim,
                DragValue::new(&mut form.trim_range.to).range(1..=99),
            );
        });
        show_error(ui, form.trim_error());
        theme::paragraph(
            ui,
            small(format!(
                "Drop markers during a run with {MARKER_KEYS}, or from the script. Numbers count in the order they were dropped."
            )),
        );
    });
}

fn throughput(ui: &mut Ui, form: &mut Form) {
    theme::card(ui, |ui| {
        ui.checkbox(
            &mut form.throughput,
            "Read a result number from the program's output",
        );
        if !form.throughput {
            theme::paragraph(
                ui,
                small("For tools that print their own score or speed, such as \"152.3 MB/s\"."),
            );
            return;
        }
        let error = form.pattern_error();
        input(
            ui,
            "Pattern (regular expression, with the number in brackets)",
            &mut form.rule.pattern,
            r"([\d.]+) MB/s",
            error.clone(),
        );
        input(ui, "Unit", &mut form.rule.unit, "MB/s", None);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut form.rule.higher_is_better, true, "Higher is better");
            ui.selectable_value(&mut form.rule.higher_is_better, false, "Lower is better");
        });
        ui.add_space(4.0);
        let label = ui.label(muted("Try it: paste some of the program's output"));
        ui.add(
            TextEdit::multiline(&mut form.sample)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("Encoded 1200 frames at 152.3 MB/s"),
        )
        .labelled_by(label.id);
        if error.is_none() && !form.sample.trim().is_empty() {
            match stats::throughput(&form.rule.pattern, &form.sample) {
                Ok(Some(value)) => {
                    let text = format!("Found {value} {}", form.rule.unit);
                    ui.label(RichText::new(text).color(theme::GOOD));
                }
                _ => {
                    ui.label(RichText::new("Nothing matches in this text").color(theme::WARN));
                }
            }
        }
    });
}

const ACTIONS: [&str; 4] = ["Press key", "Type text", "Click at", "Drop marker"];

fn script(ui: &mut Ui, steps: &mut Vec<InputStep>) {
    theme::card(ui, |ui| {
        ui.label(muted("Scripted input"));
        theme::paragraph(
            ui,
            small(
                "Key presses and clicks to reach the scene you want to measure, the same way in every run. Times count from the launch.",
            ),
        );
        let mut remove = None;
        for (i, step) in steps.iter_mut().enumerate() {
            theme::from_right(ui, 28.0, |ui| {
                if ui.button("×").on_hover_text("Remove").clicked() {
                    remove = Some(i);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(seconds(&mut step.at_s, 0.0));
                    let kind = match step.action {
                        InputAction::Key { .. } => 0,
                        InputAction::Text { .. } => 1,
                        InputAction::Click { .. } => 2,
                        InputAction::Marker { .. } => 3,
                    };
                    let mut chosen = kind;
                    ComboBox::from_id_salt(("action", i))
                        .width(96.0)
                        .selected_text(ACTIONS[kind])
                        .show_ui(ui, |ui| {
                            for (n, name) in ACTIONS.iter().enumerate() {
                                ui.selectable_value(&mut chosen, n, *name);
                            }
                        });
                    if chosen != kind {
                        step.action = match chosen {
                            0 => InputAction::Key {
                                key: "enter".into(),
                                hold_ms: 0,
                            },
                            1 => InputAction::Text {
                                text: String::new(),
                            },
                            2 => InputAction::Click { x: 0, y: 0 },
                            _ => InputAction::Marker {
                                label: "bench start".into(),
                            },
                        };
                    }
                    let wide = |text| TextEdit::singleline(text).desired_width(f32::INFINITY);
                    match &mut step.action {
                        InputAction::Key { key, hold_ms } => {
                            ui.add(TextEdit::singleline(key).desired_width(90.0))
                                .on_hover_text("enter, esc, space, up, f5, a, ctrl+shift+p …");
                            ui.add(
                                DragValue::new(hold_ms)
                                    .range(0..=60_000)
                                    .speed(10)
                                    .suffix(" ms"),
                            )
                            .on_hover_text("How long to hold it. 0 is a short tap.");
                        }
                        InputAction::Text { text } => {
                            ui.add(wide(text));
                        }
                        InputAction::Click { x, y } => {
                            ui.add(DragValue::new(x).prefix("x "));
                            ui.add(DragValue::new(y).prefix("y "));
                        }
                        InputAction::Marker { label } => {
                            ui.add(wide(label));
                        }
                    }
                });
            });
        }
        if let Some(i) = remove {
            steps.remove(i);
        }
        if ui.button("+ Add step").clicked() {
            let at_s = steps.last().map_or(5.0, |step| step.at_s + 1.0);
            steps.push(InputStep {
                at_s,
                action: InputAction::Key {
                    key: "enter".into(),
                    hold_ms: 0,
                },
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workload_survives_the_form() {
        let mut w = Workload::new("w", WorkloadKind::Game);
        w.stop = StopCondition::ProcessExit { max_s: Some(90.0) };
        w.trim = Some(MarkerTrim { from: 2, to: 3 });
        w.discard_first_s = 5.0;
        w.input_script = vec![InputStep {
            at_s: 1.0,
            action: InputAction::Click { x: 1, y: 2 },
        }];
        assert_eq!(Form::edit(&w).build(), Some(w.clone()));
        w.stop = StopCondition::Duration { seconds: 30.0 };
        w.trim = None;
        assert_eq!(Form::edit(&w).build(), Some(w));
    }

    #[test]
    fn patterns_need_a_group_and_valid_syntax() {
        let mut form = Form::default();
        form.workload.name = "x".into();
        form.throughput = true;
        assert!(form.build().is_some());
        form.rule.pattern = r"\d+ MB/s".into();
        assert!(form.pattern_error().unwrap().contains("brackets"));
        form.rule.pattern = "([".into();
        assert!(form.pattern_error().unwrap().contains("not valid"));
        form.throughput = false;
        assert!(form.build().is_some());
    }
}
