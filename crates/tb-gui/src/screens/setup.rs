//! New comparison: pick A and B, set the protocol, check the machine, start.

use eframe::egui::{Align, ComboBox, Context, DragValue, Layout, RichText, Ui, vec2};
use tb_collect::checks::{Check, Level};
use tb_core::{Id, Metric, Protocol, Slot, StopCondition, Variant, Workload, stats};
use tb_runner::session::SessionRequest;

use super::compare::Pair;
use crate::app::{App, date, scroll};
use crate::backend::Backend;
use crate::text;
use crate::theme::{self, Pill, muted, small};

#[derive(Default)]
pub struct State {
    pub workload: Option<Id>,
    pub a: Option<Id>,
    pub b: Option<Id>,
    /// Measure only A, to compare it with another system or a later version afterwards.
    pub alone: bool,
    pub protocol: Protocol,
    pub discard_first_s: f64,
    /// A guess by the user, for when no variant has run before.
    run_guess_s: f64,
    /// What the checks below are for.
    checked: Option<(Id, Option<Id>)>,
    pub checks: Option<Vec<Check>>,
    /// Earlier results that the new runs are added to.
    pub add_to: Option<Pair>,
}

impl State {
    /// Prepares a comparison. Without variants, the first two that can run here are taken.
    pub fn choose(
        &mut self,
        workload: &Workload,
        a: Option<Id>,
        b: Option<Id>,
        backend: &dyn Backend,
    ) {
        let mut here = workload
            .variants
            .iter()
            .filter(|v| backend.can_run(&v.launch))
            .map(|v| v.id.clone());
        let known = |id: Option<Id>| id.filter(|id| workload.variant(id).is_some());
        self.a = known(a).or_else(|| here.next());
        self.b = known(b).or_else(|| here.find(|id| Some(id) != self.a.as_ref()));
        self.alone = false;
        self.workload = Some(workload.id.clone());
        self.discard_first_s = workload.discard_first_s;
        self.checked = None;
        self.add_to = None;
    }
}

/// Seconds for a whole session: every launch, and the cooldowns between them. `runs_s` is how long
/// one run of each variant takes.
pub fn estimate(protocol: &Protocol, runs_s: &[f64]) -> f64 {
    let rounds = f64::from(protocol.warmup_runs + protocol.measured_runs);
    let breaks = (rounds * runs_s.len() as f64 - 1.0).max(0.0);
    rounds * runs_s.iter().sum::<f64>() + breaks * protocol.cooldown.seconds
}

impl App {
    /// How long a run of this variant takes, from its earlier runs.
    fn typical_run_s(&self, workload: &Workload, variant: &str) -> Option<f64> {
        if let StopCondition::Duration { seconds } = workload.stop {
            return Some(seconds);
        }
        // Newest session first; one is enough.
        self.sessions.iter().find_map(|entry| {
            let times: Vec<f64> = entry
                .runs
                .iter()
                .filter(|run| run.variant_id == variant && run.usable())
                .filter_map(|run| run.metrics.get(Metric::WallClock))
                .collect();
            (!times.is_empty()).then(|| stats::median(&times))
        })
    }

    fn check_setup(&mut self, ctx: &Context, workload: Workload, a: Variant, b: Option<Variant>) {
        let key = (a.id.clone(), b.as_ref().map(|b| b.id.clone()));
        self.setup.checked = Some(key.clone());
        self.setup.checks = None;
        let failed_key = key.clone();
        self.spawn_or(
            ctx,
            "Checking the machine",
            move |backend| {
                let variants: Vec<Variant> = std::iter::once(a).chain(b).collect();
                backend.preflight(&workload, &variants)
            },
            move |app, _, checks| {
                if app.setup.checked.as_ref() == Some(&key) {
                    app.setup.checks = Some(checks);
                }
            },
            move |app| {
                if app.setup.checked.as_ref() == Some(&failed_key) {
                    app.setup.checks = Some(vec![Check {
                        name: String::new(),
                        level: Level::Warn,
                        detail: "The machine could not be checked".into(),
                        fix: None,
                    }]);
                }
            },
        );
    }

    pub(crate) fn setup_screen(&mut self, ui: &mut Ui) {
        if self.workloads.is_empty() {
            theme::title(ui, "New comparison");
            ui.label(muted(
                "Add a workload with two variants in the Library first.",
            ));
            return;
        }
        let known = |id: &Id| self.workloads.iter().any(|w| w.id == *id);
        if !self.setup.workload.as_ref().is_some_and(known)
            && let Some(w) = self.selected_workload().cloned()
        {
            self.setup.choose(&w, None, None, &*self.backend);
        }
        let Some(workload) = self
            .workloads
            .iter()
            .find(|w| Some(&w.id) == self.setup.workload.as_ref())
            .cloned()
        else {
            return;
        };

        let mut switch = None;
        ui.horizontal(|ui| {
            theme::title(ui, "New comparison");
            ComboBox::from_id_salt("setup workload")
                .selected_text(&workload.name)
                .width(220.0)
                .show_ui(ui, |ui| {
                    for w in &self.workloads {
                        if ui.selectable_label(w.id == workload.id, &w.name).clicked() {
                            switch = Some(w.clone());
                        }
                    }
                });
        });
        if let Some(w) = switch {
            self.setup.choose(&w, None, None, &*self.backend);
            return;
        }
        ui.add_space(4.0);

        let pick = |id: &Option<Id>| id.as_ref().and_then(|id| workload.variant(id)).cloned();
        let (a, b) = (pick(&self.setup.a), pick(&self.setup.b));
        let alone = self.setup.alone;
        let cross_system = "One of these cannot run on this system. To compare across systems, measure each one alone on its own system, then pick both sessions in History.";
        let problem = match (&a, &b) {
            (Some(a), _) if alone => (!self.backend.can_run(&a.launch)).then_some(cross_system),
            _ if workload.variants.len() < 2 => Some(
                "A comparison needs two variants. Add another one in the Library, or choose to measure A alone.",
            ),
            (Some(a), Some(b)) if a.id == b.id => Some("Pick two different variants."),
            (Some(a), Some(b)) if ![a, b].iter().all(|v| self.backend.can_run(&v.launch)) => {
                Some(cross_system)
            }
            (Some(_), Some(_)) => None,
            _ => Some("Pick a variant for both sides."),
        };
        if problem.is_none()
            && let Some(a) = &a
            && self.setup.checked != Some((a.id.clone(), b.as_ref().map(|b| b.id.clone())))
        {
            self.check_setup(ui.ctx(), workload.clone(), a.clone(), b.clone());
        }

        let times = [&a, &b].map(|v| {
            v.as_ref()
                .and_then(|v| self.typical_run_s(&workload, &v.id))
        });
        let mut start = false;
        let mut again = false;
        scroll(ui, "setup", |ui| {
            theme::cards(
                ui,
                "sides",
                &[1.0, 1.0, 1.0],
                |i| [theme::A, theme::B, theme::LINE][i],
                |i, ui| match i {
                    0 => self.side_card(ui, &workload, Slot::A, a.as_ref()),
                    1 => self.side_card(ui, &workload, Slot::B, b.as_ref()),
                    _ => self.time_card(ui, times),
                },
            );
            if let Some(earlier) = &self.setup.add_to {
                ui.horizontal(|ui| {
                    let count = earlier.sessions().len();
                    ui.label(
                        RichText::new(format!(
                            "The new runs will be added to {count} earlier session(s)."
                        ))
                        .color(theme::B_TINT),
                    );
                    if theme::link(ui, "Start fresh instead").clicked() {
                        again = true;
                    }
                });
            }
            ui.add_space(6.0);
            theme::cards(
                ui,
                "protocol",
                &[1.0, 1.0],
                |_| theme::LINE,
                |i, ui| {
                    if i == 0 {
                        self.protocol_card(ui, &workload);
                    } else {
                        start = self.preflight_card(ui, problem);
                    }
                },
            );
        });
        if again {
            self.setup.add_to = None;
        }
        if start && let Some(a) = a {
            let mut workload = workload;
            workload.discard_first_s = self.setup.discard_first_s;
            // Only add to the earlier runs if they are of the same pair.
            let keep = self
                .setup
                .add_to
                .as_ref()
                .zip(b.as_ref())
                .is_some_and(|(pair, b)| pair.a.variant == a.id && pair.b.variant == b.id);
            if !keep {
                self.setup.add_to = None;
            }
            self.start(
                ui.ctx(),
                SessionRequest {
                    workload,
                    variant_a: a.id,
                    variant_b: b.map(|b| b.id),
                    protocol: self.setup.protocol.clone(),
                },
            );
        }
    }

    fn side_card(&mut self, ui: &mut Ui, workload: &Workload, slot: Slot, now: Option<&Variant>) {
        let name = if slot == Slot::A { "A" } else { "B" };
        ui.horizontal(|ui| {
            theme::pill(ui, name, Pill::Side(slot));
            ui.label(small("Will run now on this machine"));
        });
        let chosen = match slot {
            Slot::A => &mut self.setup.a,
            Slot::B => &mut self.setup.b,
        };
        const ALONE: &str = "Nothing: measure A alone";
        let alone = slot == Slot::B && self.setup.alone;
        let nothing = if alone { ALONE } else { "Pick a variant" };
        let mut choose_alone = false;
        ComboBox::from_id_salt(name)
            .width(ui.available_width())
            .truncate()
            .selected_text(theme::bold(now.map_or(nothing, |v| &v.name), 15.0))
            .show_ui(ui, |ui| {
                for v in &workload.variants {
                    let mut label = RichText::new(&v.name);
                    if !self.backend.can_run(&v.launch) {
                        label = label.color(theme::MUTED);
                    }
                    ui.selectable_value(chosen, Some(v.id.clone()), label);
                }
                if slot == Slot::B {
                    choose_alone = ui.selectable_label(alone, ALONE).clicked();
                }
            });
        if choose_alone {
            *chosen = None;
        }
        if slot == Slot::B {
            self.setup.alone = choose_alone || (alone && chosen.is_none());
        }
        let Some(v) = now else {
            if alone {
                theme::paragraph(
                    ui,
                    small(
                        "For another system or a later version: measure each one alone, then pick both sessions in History.",
                    ),
                );
            }
            return;
        };
        theme::line(ui, muted(v.launch.describe()));
        let last = match self.last_run(&v.id) {
            Some(at) => format!("Last run {}", date(at)),
            None => "Not run before".into(),
        };
        let version = v
            .software_version
            .as_ref()
            .map(|s| format!("version {s} · "));
        theme::line(
            ui,
            RichText::new(format!("{}{last}", version.unwrap_or_default()))
                .color(theme::slot_tint(slot))
                .size(12.5),
        );
    }

    fn time_card(&mut self, ui: &mut Ui, times: [Option<f64>; 2]) {
        ui.label(muted("Estimated time"));
        let guess = (self.setup.run_guess_s > 0.0).then_some(self.setup.run_guess_s);
        let known = times[0].or(times[1]).or(guess);
        let total = known.map(|other| {
            let [a, b] = times.map(|t| t.unwrap_or(other));
            let runs_s = [a, b];
            let runs_s = if self.setup.alone {
                &runs_s[..1]
            } else {
                &runs_s[..]
            };
            let one = runs_s.iter().sum::<f64>() / runs_s.len() as f64;
            (estimate(&self.setup.protocol, runs_s), one)
        });
        ui.label(theme::bold(
            total.map_or("unknown".into(), |(all, _)| text::about(all)),
            28.0,
        ));
        let protocol = &self.setup.protocol;
        let runs =
            (protocol.measured_runs + protocol.warmup_runs) * if self.setup.alone { 1 } else { 2 };
        match total {
            Some((_, run)) => theme::line(
                ui,
                muted(format!("{runs} runs × ~{} + cooldowns", text::about(run))),
            ),
            None => theme::line(ui, muted(format!("{runs} runs, not run before"))),
        };
        if times.iter().all(Option::is_none) {
            ui.horizontal(|ui| {
                ui.label(small("One run takes about"));
                ui.add(
                    DragValue::new(&mut self.setup.run_guess_s)
                        .range(0.0..=86_400.0)
                        .max_decimals(0)
                        .suffix(" s"),
                );
            });
        }
    }

    fn protocol_card(&mut self, ui: &mut Ui, workload: &Workload) {
        ui.label(muted("Protocol"));
        let p = &mut self.setup.protocol;
        theme::field_row(ui, "Measured runs per variant", |ui| {
            ui.add(
                DragValue::new(&mut p.measured_runs)
                    .range(1..=100)
                    .speed(0.1),
            );
        });
        if (p.measured_runs as usize) < stats::MIN_RUNS {
            let text = format!("At least {} are needed for a verdict", stats::MIN_RUNS);
            ui.label(RichText::new(text).color(theme::WARN).size(12.0));
        }
        theme::field_row(ui, "Warmup (discarded)", |ui| {
            ui.add(DragValue::new(&mut p.warmup_runs).range(0..=20).speed(0.05));
        });
        theme::field(ui, "Order", "ABBA interleaved");
        theme::field_row(ui, "Cooldown between runs", |ui| {
            ui.add(
                DragValue::new(&mut p.cooldown.seconds)
                    .range(0.0..=3600.0)
                    .max_decimals(0)
                    .suffix(" s"),
            );
        });
        theme::field_row(ui, "  shorter once the CPU is near idle", |ui| {
            let mut on = p.cooldown.temp_margin_c.is_some();
            let mut margin = p.cooldown.temp_margin_c.unwrap_or(3.0);
            ui.add_enabled(
                on,
                DragValue::new(&mut margin)
                    .range(1.0..=30.0)
                    .speed(0.1)
                    .max_decimals(0)
                    .prefix("within ")
                    .suffix(" °C"),
            );
            ui.checkbox(&mut on, "");
            p.cooldown.temp_margin_c = on.then_some(margin);
        });
        if p.cooldown.temp_margin_c.is_some() {
            theme::field_row(ui, "  or longer, if it is still hot", |ui| {
                let mut on = p.cooldown.max_seconds.is_some();
                let mut max = p.cooldown.max_seconds.unwrap_or(180.0);
                ui.add_enabled(
                    on,
                    DragValue::new(&mut max)
                        .range(p.cooldown.seconds..=7200.0)
                        .max_decimals(0)
                        .prefix("up to ")
                        .suffix(" s"),
                );
                ui.checkbox(&mut on, "");
                p.cooldown.max_seconds = on.then_some(max);
            });
        } else {
            p.cooldown.max_seconds = None;
        }
        theme::field_row(ui, "Sample rate", |ui| {
            ui.add(
                DragValue::new(&mut p.sample_hz)
                    .range(1.0..=100.0)
                    .speed(0.2)
                    .max_decimals(0)
                    .suffix(" Hz"),
            );
        });
        theme::field_row(ui, "Discard first", |ui| {
            ui.label("of each run");
            ui.add(
                DragValue::new(&mut self.setup.discard_first_s)
                    .range(0.0..=3600.0)
                    .speed(0.2)
                    .max_decimals(1)
                    .suffix(" s"),
            );
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(muted("Metrics:"));
            for (on, name) in [
                (true, "CPU"),
                (true, "Memory"),
                (true, "I/O"),
                (workload.capture_frames, "Frames"),
                (workload.throughput.is_some(), "Throughput"),
                (true, "GPU"),
                (true, "Power"),
            ] {
                if on {
                    theme::pill(ui, name, Pill::Plain);
                }
            }
        });
    }

    /// Returns true when the comparison should start.
    fn preflight_card(&mut self, ui: &mut Ui, problem: Option<&str>) -> bool {
        let mut start = false;
        theme::from_right(ui, 20.0, |ui| {
            if problem.is_none()
                && self.setup.checks.is_some()
                && theme::link(ui, "Check again").clicked()
            {
                self.setup.checked = None;
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(muted("Pre-flight"));
            });
        });
        if let Some(problem) = problem {
            theme::paragraph(ui, RichText::new(problem).color(theme::WARN));
            return false;
        }
        let blocked = match &self.setup.checks {
            None => {
                ui.label("Checking the machine…");
                true
            }
            Some(checks) => {
                if checks.is_empty() {
                    ui.label("Nothing to report.");
                }
                for check in checks {
                    check_row(ui, check);
                }
                checks.iter().any(|check| check.level == Level::Bad)
            }
        };
        let running = self.live.as_ref().is_some_and(crate::live::Live::running);
        if running {
            ui.label(RichText::new("Another session is running.").color(theme::WARN));
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            start |= ui
                .add_enabled(
                    !blocked && !running,
                    theme::primary(if self.setup.alone {
                        "Start measuring"
                    } else {
                        "Start comparison"
                    }),
                )
                .clicked();
            if blocked {
                start |= ui
                    .add_enabled(!running, theme::secondary("Start anyway"))
                    .clicked();
            }
        });
        start
    }
}

pub(super) fn check_row(ui: &mut Ui, check: &Check) {
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            vec2(14.0, 18.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                theme::level_dot(ui, check.level);
            },
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            let text = if check.name.is_empty() {
                check.detail.clone()
            } else {
                format!("{}: {}", check.name, check.detail)
            };
            theme::paragraph(ui, text);
            if let Some(fix) = &check.fix {
                theme::paragraph(ui, small(fix));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_estimate_counts_every_launch_and_break() {
        // 2 x 6 runs of 100 s, and 11 breaks of 60 s.
        assert_eq!(estimate(&Protocol::default(), &[90.0, 110.0]), 1860.0);
        assert_eq!(estimate(&Protocol::default(), &[90.0]), 840.0);
    }
}
