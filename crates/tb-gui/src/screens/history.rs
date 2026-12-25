//! Every session from every machine, and how a workload developed over its versions.

use std::collections::BTreeSet;

use eframe::egui::{ComboBox, Context, Id as UiId, Modal, RichText, Sense, Ui, vec2};
use egui_plot::{Line, MarkerShape, PlotPoints, Points};
use tb_core::{Id, Metric, Session, SessionSource, SessionStatus, Slot, Unit, stats};
use tb_report::{TrendFilter, TrendPoint};
use tb_store::SessionEntry;

use super::compare::{Export, Pair, axis_text, file_name, metric_picker, save_as};
use super::live::{plot, round_steps};
use crate::app::{App, Confirm, date, scroll};
use crate::backend::FileDialog;
use crate::text::version_key;
use crate::theme::{self, Pill, Table, muted, small};

#[derive(Default)]
pub struct State {
    /// In the order they were ticked, which decides who becomes A.
    pub selected: Vec<Id>,
    this_machine: bool,
    pub progress: bool,
    picker: Option<Picker>,
    pub trend: Trend,
}

/// Asks which side of which session to use.
struct Picker {
    options: Vec<(Session, Id, String)>,
    a: usize,
    b: usize,
}

#[derive(Default)]
pub struct Trend {
    pub workload: Option<Id>,
    metric: Option<Metric>,
    variant: Option<String>,
    all_machines: bool,
    pub by_version: bool,
}

/// What ticking these sessions leads to.
#[derive(Debug, PartialEq)]
pub enum Choice {
    Nothing(&'static str),
    Ready(Box<Pair>),
    Ask,
}

/// `sessions` in the order they were ticked.
pub fn choose(sessions: &[&Session]) -> Choice {
    match sessions {
        [] => return Choice::Nothing("Tick a session with two variants, or two sessions."),
        [one] if one.variant_b.is_none() => {
            return Choice::Nothing("Tick a second session to compare this one with.");
        }
        _ => {}
    }
    // Several sittings of the same comparison are pooled.
    let pairs: Vec<Pair> = sessions
        .iter()
        .filter_map(|s| Pair::of_session(s))
        .collect();
    if pairs.len() == sessions.len() && pairs.iter().all(|p| p.same_variants(&pairs[0])) {
        let mut all = pairs.into_iter();
        if let Some(first) = all.next() {
            return Choice::Ready(Box::new(all.fold(first, |sum, p| sum.with_sessions_of(&p))));
        }
    }
    if let [a, b] = sessions
        && a.variant_b.is_none()
        && b.variant_b.is_none()
    {
        return Choice::Ready(Box::new(Pair::of_sides(
            (a, &a.variant_a),
            (b, &b.variant_a),
        )));
    }
    Choice::Ask
}

fn sides(session: &Session) -> impl Iterator<Item = &Id> {
    std::iter::once(&session.variant_a).chain(&session.variant_b)
}

fn variant_name(session: &Session, id: &str) -> String {
    session
        .workload
        .variant(id)
        .map_or_else(|| "?".into(), |v| v.name.clone())
}

fn runs_text(entry: &SessionEntry) -> String {
    let usable = |id: &Id| {
        let runs = entry.runs.iter();
        runs.filter(|run| run.variant_id == *id && run.usable())
            .count()
            .to_string()
    };
    sides(&entry.session)
        .map(usable)
        .collect::<Vec<_>>()
        .join(" + ")
}

fn trend_points(
    sessions: &[SessionEntry],
    workload: &str,
    fingerprint: Option<&str>,
    variant: Option<&str>,
    by_version: bool,
) -> Vec<TrendPoint> {
    let filter = TrendFilter {
        workload,
        fingerprint,
        variant,
        by_version,
    };
    let sessions = sessions.iter().map(|e| (&e.session, e.runs.as_slice()));
    tb_report::trend_points(sessions, &filter, date)
}

impl App {
    pub(crate) fn history_screen(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            theme::title(ui, "History");
            let machines: BTreeSet<&str> = self
                .sessions
                .iter()
                .map(|e| e.session.fingerprint.hash.as_str())
                .collect();
            let plural =
                |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
            theme::pill(
                ui,
                format!(
                    "{} · {}",
                    plural(self.sessions.len(), "session"),
                    plural(machines.len(), "machine")
                ),
                Pill::Plain,
            );
            ui.add_space(12.0);
            ui.selectable_value(&mut self.history.progress, false, "Sessions");
            ui.selectable_value(&mut self.history.progress, true, "Progress");
        });
        ui.add_space(4.0);
        if self.history.progress {
            self.progress(ui);
        } else {
            self.session_list(ui);
        }
        self.pick_sides(ui.ctx());
    }

    fn session_list(&mut self, ui: &mut Ui) {
        let known: BTreeSet<&Id> = self.sessions.iter().map(|e| &e.session.id).collect();
        self.history.selected.retain(|id| known.contains(id));
        let chosen: Vec<&Session> = self
            .history
            .selected
            .iter()
            .filter_map(|id| self.sessions.iter().find(|e| e.session.id == *id))
            .map(|e| &e.session)
            .collect();
        let choice = choose(&chosen);
        let mixed = chosen
            .iter()
            .any(|s| s.fingerprint.hash != chosen[0].fingerprint.hash);
        let options: Vec<(Session, Id, String)> = chosen
            .iter()
            .flat_map(|s| {
                sides(s).map(|id| {
                    let name = format!(
                        "{} · {} · {}",
                        variant_name(s, id),
                        s.workload_name,
                        date(s.started_at)
                    );
                    ((*s).clone(), id.clone(), name)
                })
            })
            .collect();

        ui.horizontal(|ui| {
            if ui.add(theme::primary("Import .tbrun…")).clicked() {
                self.import(ui.ctx());
            }
            let any = !self.history.selected.is_empty();
            if ui
                .add_enabled(any, theme::secondary("Export selected"))
                .clicked()
            {
                self.export_sessions(ui.ctx());
            }
            let hint = match &choice {
                Choice::Nothing(hint) => hint,
                _ => "",
            };
            if ui
                .add_enabled(hint.is_empty(), theme::secondary("Compare selected"))
                .on_disabled_hover_text(hint)
                .clicked()
            {
                match choice {
                    Choice::Ready(pair) => self.open_compare(ui.ctx(), *pair),
                    _ => {
                        self.history.picker = Some(Picker {
                            options,
                            a: 0,
                            b: 1,
                        });
                    }
                }
            }
            ui.checkbox(&mut self.history.this_machine, "This machine only");
        });
        if mixed {
            theme::warning(
                ui,
                "These sessions come from different hardware, so the result will be labelled “different hardware”.",
            );
        }
        ui.add_space(4.0);

        let here = self.machine.fingerprint.as_ref().map(|f| f.hash.clone());
        let mut delete = None;
        let mut show = None;
        scroll(ui, "history", |ui| {
            theme::card(ui, |ui| {
                if self.sessions.is_empty() {
                    ui.label(muted("No sessions yet. Run a comparison, or import a .tbrun file from another machine."));
                    return;
                }
                let widths = [18.0, 72.0, 1.1, 1.5, 0.9, 72.0, 44.0, 0.8, 50.0];
                let mut table = Table::new(ui, "sessions", &widths);
                table.header(
                    ui,
                    &[
                        "", "Date", "Workload", "Variants", "OS", "Hardware", "Runs", "Source", "",
                    ],
                );
                let mut shown = 0;
                for entry in &self.sessions {
                    let s = &entry.session;
                    let foreign = here.as_ref().is_some_and(|h| *h != s.fingerprint.hash);
                    if self.history.this_machine && foreign {
                        continue;
                    }
                    shown += 1;
                    let mut open = false;
                    table.row(ui, |i, ui| match i {
                        0 => {
                            let at = self.history.selected.iter().position(|id| *id == s.id);
                            let mut on = at.is_some();
                            let name = format!("Select {} {}", s.workload_name, date(s.started_at));
                            let response = ui.checkbox(&mut on, "");
                            response.widget_info(|| {
                                eframe::egui::WidgetInfo::selected(
                                    eframe::egui::Role::CheckBox,
                                    true,
                                    on,
                                    &name,
                                )
                            });
                            match (on, at) {
                                (true, None) => self.history.selected.push(s.id.clone()),
                                (false, Some(at)) => {
                                    self.history.selected.remove(at);
                                }
                                _ => {}
                            }
                        }
                        1 => {
                            theme::line(ui, date(s.started_at));
                        }
                        2 => {
                            open |= theme::line(ui, &s.workload_name)
                                .interact(Sense::click())
                                .clicked();
                        }
                        3 => {
                            let names: Vec<String> =
                                sides(s).map(|id| variant_name(s, id)).collect();
                            open |= theme::line(ui, names.join(" vs "))
                                .interact(Sense::click())
                                .clicked();
                        }
                        4 => {
                            theme::line(ui, os_text(entry));
                        }
                        5 => {
                            let color = if foreign { theme::BAD } else { theme::TEXT };
                            let f = &s.fingerprint;
                            theme::line(ui, RichText::new(f.short()).color(color)).on_hover_text(
                                format!(
                                    "{} · {} · {} GB · {}{}",
                                    f.cpu,
                                    f.gpu,
                                    f.ram_gb,
                                    f.board,
                                    if foreign { "\nNot this machine" } else { "" }
                                ),
                            );
                        }
                        6 => {
                            theme::line(ui, runs_text(entry));
                        }
                        7 => {
                            let (text, color) = match (&s.status, &s.source) {
                                (SessionStatus::Failed(why), _) => {
                                    (format!("Failed: {why}"), theme::BAD)
                                }
                                (SessionStatus::Aborted, _) => ("Aborted".into(), theme::WARN),
                                (SessionStatus::Running, _) => ("Not finished".into(), theme::WARN),
                                (_, SessionSource::Imported) => {
                                    ("Imported .tbrun".into(), theme::TEXT)
                                }
                                (_, SessionSource::Local) => ("Local".into(), theme::TEXT),
                            };
                            theme::line(ui, RichText::new(text).color(color));
                        }
                        _ => {
                            ui.spacing_mut().button_padding.x = 0.0;
                            if theme::link(ui, "Delete").clicked() {
                                delete = Some((
                                    s.id.clone(),
                                    s.workload_name.clone(),
                                    date(s.started_at),
                                ));
                            }
                        }
                    });
                    if open {
                        show = Pair::of_session(s);
                    }
                }
                if shown == 0 {
                    ui.label(muted("Nothing from this machine yet."));
                }
            });
            ui.add_space(4.0);
            theme::paragraph(
                ui,
                small(
                    "Click a comparison to open it. Sessions of the same two variants can be ticked together and are combined. A hardware fingerprint in red belongs to another machine: comparing across machines shows a warning.",
                ),
            );
        });
        if let Some(pair) = show {
            self.open_compare(ui.ctx(), pair);
        }
        if let Some((id, name, day)) = delete {
            self.confirm = Some(Confirm {
                title: "Delete this session?".into(),
                text: format!(
                    "All runs of {name} from {day} are deleted for good. To keep a copy, export the session first."
                ),
                button: "Delete session",
                action: Box::new(move |app, ctx| {
                    app.spawn(
                        ctx,
                        "Deleting",
                        move |backend| backend.delete_session(&id),
                        |app, ctx, ()| app.reload(ctx),
                    );
                }),
            });
        }
    }

    fn import(&mut self, ctx: &Context) {
        self.spawn(
            ctx,
            "Importing",
            |backend| {
                let dialog = FileDialog::Open {
                    title: "Import results",
                    filter: Some(("TestIng-bench results", &["tbrun"])),
                };
                backend
                    .choose_file(dialog)
                    .map(|file| backend.import_bundle(&file))
                    .transpose()
            },
            |app, ctx, imported| {
                let Some(sessions) = imported else { return };
                app.info(
                    match sessions.len() {
                        0 => "Everything in this file was already here.".into(),
                        n => format!("{n} session(s) imported and ticked below."),
                    },
                    None,
                );
                app.history.selected = sessions.into_iter().map(|s| s.id).collect();
                // The ticks only count once the list knows these sessions.
                let ticked = app.history.selected.clone();
                app.spawn(
                    ctx,
                    "Loading the library",
                    |backend| Ok((backend.workloads()?, backend.sessions()?)),
                    move |app, _, (workloads, sessions)| {
                        app.workloads = workloads;
                        app.sessions = sessions;
                        app.history.selected = ticked;
                    },
                );
            },
        );
    }

    fn export_sessions(&mut self, ctx: &Context) {
        let ids = self.history.selected.clone();
        let name = self
            .sessions
            .iter()
            .find(|e| Some(&e.session.id) == ids.first())
            .map(|e| {
                format!(
                    "{} {}",
                    e.session.workload_name,
                    e.session.started_at.format("%Y-%m-%d")
                )
            })
            .unwrap_or_default();
        self.spawn(
            ctx,
            "Exporting",
            move |backend| {
                let dialog = FileDialog::Save {
                    title: "Export results",
                    name: format!("{}.tbrun", file_name(&name)),
                    extension: "tbrun",
                };
                let Some(file) = backend.choose_file(dialog) else {
                    return Ok(None);
                };
                backend.export_bundle(&ids, &file)?;
                Ok(Some(file))
            },
            |app, _, file| {
                if let Some(file) = file {
                    let text = format!(
                        "Saved {}. Import it on the other system to compare there.",
                        file.display()
                    );
                    app.info(text, file.parent().map(Into::into));
                }
            },
        );
    }

    fn pick_sides(&mut self, ctx: &Context) {
        let Some(picker) = &mut self.history.picker else {
            return;
        };
        let (mut go, mut close) = (false, false);
        let modal = Modal::new(UiId::unique("sides")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(theme::bold("What do you want to compare?", 16.0));
            ui.add_space(6.0);
            for (slot, name) in [(Slot::A, "A"), (Slot::B, "B")] {
                let chosen = if slot == Slot::A {
                    &mut picker.a
                } else {
                    &mut picker.b
                };
                ui.horizontal(|ui| {
                    theme::pill(ui, name, Pill::Side(slot));
                    ComboBox::from_id_salt(("side", name))
                        .width(ui.available_width())
                        .truncate()
                        .selected_text(&picker.options[*chosen].2)
                        .show_ui(ui, |ui| {
                            for (i, (_, _, label)) in picker.options.iter().enumerate() {
                                ui.selectable_value(chosen, i, label);
                            }
                        });
                });
            }
            ui.add_space(10.0);
            theme::from_right(ui, 32.0, |ui| {
                go = ui
                    .add_enabled(picker.a != picker.b, theme::primary("Compare"))
                    .clicked();
                close = ui.add(theme::secondary("Cancel")).clicked();
            });
        });
        close |= modal.should_close();
        let pair = go.then(|| {
            let (a, b) = (&picker.options[picker.a], &picker.options[picker.b]);
            Pair::of_sides((&a.0, &a.1), (&b.0, &b.1))
        });
        if go || close {
            self.history.picker = None;
        }
        if let Some(pair) = pair {
            self.open_compare(ctx, pair);
        }
    }

    fn progress(&mut self, ui: &mut Ui) {
        // Sessions outlive their workloads, so the names come from the sessions.
        let mut names: Vec<(Id, String)> = Vec::new();
        for e in &self.sessions {
            if !names.iter().any(|(id, _)| *id == e.session.workload_id) {
                names.push((
                    e.session.workload_id.clone(),
                    e.session.workload_name.clone(),
                ));
            }
        }
        if names.is_empty() {
            theme::card(ui, |ui| {
                ui.label(muted("Once a workload has a few sessions, this shows how its results change from version to version."));
            });
            return;
        }
        let here = self.machine.fingerprint.as_ref().map(|f| f.hash.clone());
        let trend = &mut self.history.trend;
        let known = |id: &Id| names.iter().any(|(n, _)| n == id);
        if !trend.workload.as_ref().is_some_and(known) {
            trend.workload = Some(names[0].0.clone());
        }
        let workload = trend.workload.clone().unwrap_or_default();
        let name = names
            .iter()
            .find(|(id, _)| *id == workload)
            .map(|(_, name)| name.clone())
            .unwrap_or_default();
        let mut variants: Vec<String> = self
            .sessions
            .iter()
            .filter(|e| e.session.workload_id == workload)
            .flat_map(|e| sides(&e.session).map(|id| variant_name(&e.session, id)))
            .collect();
        variants.sort_by_key(|name| version_key(name));
        variants.dedup();
        if trend
            .variant
            .as_ref()
            .is_some_and(|v| !variants.contains(v))
        {
            trend.variant = None;
        }
        let machine = here.as_deref().filter(|_| !trend.all_machines);
        let points = trend_points(
            &self.sessions,
            &workload,
            machine,
            trend.variant.as_deref(),
            trend.by_version,
        );
        let available: BTreeSet<Metric> = points
            .iter()
            .flat_map(|p| p.values.iter().map(|(m, _)| *m))
            .collect();
        let first = [Metric::AvgFps, Metric::Throughput, Metric::WallClock]
            .into_iter()
            .find(|m| available.contains(m))
            .unwrap_or(Metric::CpuAvg);
        let metric = trend
            .metric
            .filter(|m| available.contains(m))
            .unwrap_or(first);

        ui.horizontal_wrapped(|ui| {
            ComboBox::from_id_salt("trend workload")
                .selected_text(&name)
                .width(170.0)
                .show_ui(ui, |ui| {
                    for (id, name) in &names {
                        ui.selectable_value(&mut trend.workload, Some(id.clone()), name);
                    }
                });
            metric_picker(ui, "trend metric", metric, available.iter().copied(), |m| {
                trend.metric = Some(m);
            });
            ComboBox::from_id_salt("trend variant")
                .selected_text(trend.variant.as_deref().unwrap_or("All variants"))
                .width(130.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut trend.variant, None, "All variants");
                    for v in &variants {
                        ui.selectable_value(&mut trend.variant, Some(v.clone()), v);
                    }
                });
            ui.selectable_value(&mut trend.by_version, false, "By date");
            ui.selectable_value(&mut trend.by_version, true, "By version")
                .on_hover_text("Uses the software version set for each variant, and combines sessions of the same version.");
            ui.checkbox(&mut trend.all_machines, "All machines");
        });
        ui.add_space(4.0);
        let rule = self
            .sessions
            .iter()
            .filter(|e| e.session.workload_id == workload)
            .find_map(|e| e.session.workload.throughput.clone());
        let unit = rule
            .as_ref()
            .filter(|rule| metric == Metric::Throughput && !rule.unit.is_empty())
            .map(|rule| format!(" ({})", rule.unit))
            .unwrap_or_default();
        let mut export = None;
        scroll(ui, "progress", |ui| {
            theme::card(ui, |ui| {
                if points.is_empty() {
                    ui.label(muted(if trend.by_version {
                        "None of these variants has a software version. Set it when editing a variant."
                    } else {
                        "No finished runs here."
                    }));
                    return;
                }
                let better = match metric.higher_is_better() {
                    Some(true) => " · higher is better",
                    Some(false) => " · lower is better",
                    None => "",
                };
                ui.label(muted(format!("{}{unit}{better}", metric.label())));
                trend_chart(ui, metric, &points);
            });
            ui.add_space(6.0);
            if !points.is_empty() {
                theme::card(ui, |ui| trend_table(ui, metric, &points));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    for (kind, label) in [
                        (Export::Html, "Export web page…"),
                        (Export::Pdf, "Export PDF…"),
                    ] {
                        if ui.add(theme::secondary(label)).clicked() {
                            export = Some(kind);
                        }
                    }
                });
            }
        });
        if let Some(kind) = export {
            self.spawn(
                ui.ctx(),
                "Saving the report",
                move |backend| {
                    let file = file_name(&format!("{name} - progress"));
                    save_as(backend, file, kind, &|_| {
                        Ok(tb_report::trend_html(&name, rule.as_ref(), &points))
                    })
                },
                |app, _, file| {
                    if let Some(file) = file {
                        app.info(format!("Saved {}", file.display()), Some(file));
                    }
                },
            );
        }
    }
}

fn os_text(entry: &SessionEntry) -> String {
    entry.session.os.label().to_owned()
}

fn values(point: &TrendPoint, metric: Metric) -> &[f64] {
    point
        .values
        .iter()
        .find(|(m, _)| *m == metric)
        .map_or(&[], |(_, values)| values)
}

fn trend_chart(ui: &mut Ui, metric: Metric, points: &[TrendPoint]) {
    let mut means = Vec::new();
    let mut dots = Vec::new();
    for (i, point) in points.iter().enumerate() {
        let values = values(point, metric);
        if !values.is_empty() {
            means.push([i as f64, stats::mean(values)]);
            dots.extend(values.iter().map(|v| [i as f64, *v]));
        }
    }
    let labels: Vec<(String, String)> = points
        .iter()
        .map(|p| (p.label.clone(), p.date.clone()))
        .collect();
    // Leave out labels that would run into each other.
    let room = (ui.available_width() / 90.0).max(1.0) as usize;
    let every = points.len().div_ceil(room).max(1);
    let hover = labels.clone();
    plot("trend", 260.0)
        .default_x_bounds(-0.5, points.len() as f64 - 0.5)
        .set_margin_fraction(vec2(0.0, 0.15))
        .x_grid_spacer(egui_plot::uniform_grid_spacer(|_| [1.0, 1.0, 1.0]))
        .x_axis_formatter(move |mark, _| {
            let i = mark.value.round();
            if i < 0.0 || (mark.value - i).abs() > 0.01 || !(i as usize).is_multiple_of(every) {
                return String::new();
            }
            labels
                .get(i as usize)
                .map_or(String::new(), |l| l.0.clone())
        })
        .y_grid_spacer(move |input| round_steps(input, metric.unit() == Unit::Bytes))
        .y_axis_formatter(move |mark, _| axis_text(metric, mark.value, mark.step_size))
        .label_formatter(move |at| match at {
            egui_plot::HoverPosition::NearDataPoint { position, .. } => {
                let (label, date) = hover.get(position.x.round().max(0.0) as usize)?;
                Some(format!("{label} · {date}\n{}", metric.format(position.y)))
            }
            egui_plot::HoverPosition::Elsewhere { .. } => None,
        })
        .show(ui, |plot| {
            plot.points(
                Points::new("Runs", dots)
                    .color(theme::A_TINT.gamma_multiply(0.55))
                    .radius(3.0),
            );
            plot.line(
                Line::new("Average", PlotPoints::from(means.clone()))
                    .color(theme::A)
                    .width(2.0),
            );
            plot.points(
                Points::new("Average", means)
                    .color(theme::A)
                    .shape(MarkerShape::Diamond)
                    .radius(6.0),
            );
        });
}

fn trend_table(ui: &mut Ui, metric: Metric, points: &[TrendPoint]) {
    let mut table = Table::new(ui, "trend", &[1.4, 0.8, 0.6, 1.0, 1.2]);
    table.header(
        ui,
        &["Version", "Date", "Runs", "Average", "Since the previous"],
    );
    let mut previous: Option<f64> = None;
    for point in points {
        let v = values(point, metric);
        if v.is_empty() {
            continue;
        }
        let mean = stats::mean(v);
        let change = previous
            .filter(|p| *p != 0.0)
            .map(|p| (mean - p) / p.abs() * 100.0);
        table.row(ui, |i, ui| {
            let (text, color) = match i {
                0 => (point.label.clone(), theme::TEXT),
                1 => (point.date.clone(), theme::TEXT),
                2 => (v.len().to_string(), theme::TEXT),
                3 => (metric.format(mean), theme::TEXT),
                _ => match change {
                    None => ("—".into(), theme::MUTED),
                    Some(c) => {
                        let sign = if c < 0.0 { "−" } else { "+" };
                        // A plain average, so small steps get no colour: they may be noise.
                        let good = metric.higher_is_better().map(|up| up == (c > 0.0));
                        let color = match good {
                            Some(good) if c.abs() >= stats::NOISY_CV_PCT => {
                                if good {
                                    theme::GOOD
                                } else {
                                    theme::BAD
                                }
                            }
                            _ => theme::NEUTRAL,
                        };
                        (format!("{sign}{:.1}%", c.abs()), color)
                    }
                },
            };
            theme::line(ui, RichText::new(text).color(color));
        });
        previous = Some(mean);
    }
    ui.add_space(2.0);
    theme::paragraph(
        ui,
        small(
            "This view shows averages, not verdicts. Run a comparison to know whether two versions really differ.",
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Backend;
    use crate::demo::{DemoBackend, session_of};
    use tb_core::demo;

    #[test]
    fn ticked_sessions_lead_to_the_right_comparison() {
        let (w, a, b) = demo::app();
        let both = session_of(&w, &[&a, &b], 3).0;
        let again = session_of(&w, &[&a, &b], 2).0;
        let (only_a, only_b) = (session_of(&w, &[&a], 2).0, session_of(&w, &[&b], 1).0);

        assert!(matches!(choose(&[]), Choice::Nothing(_)));
        assert!(matches!(choose(&[&only_a]), Choice::Nothing(_)));
        let Choice::Ready(pair) = choose(&[&both]) else {
            panic!()
        };
        assert_eq!(
            (pair.a.label.as_str(), pair.b.label.as_str()),
            ("4.3.1", "4.3.2")
        );
        let Choice::Ready(pooled) = choose(&[&both, &again]) else {
            panic!()
        };
        assert_eq!(pooled.sessions().len(), 2);
        // The first one ticked is A.
        let Choice::Ready(pair) = choose(&[&only_b, &only_a]) else {
            panic!()
        };
        assert_eq!(pair.a.label, "4.3.2");
        assert_eq!(choose(&[&both, &only_a]), Choice::Ask);
    }

    #[test]
    fn progress_groups_by_version() {
        let sessions = DemoBackend::new(1.0).sessions().unwrap();
        let here = demo::fingerprint().hash;
        let by_date = trend_points(&sessions, "demo-app", Some(&here), None, false);
        let labels: Vec<&str> = by_date.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["4.0.0", "4.1.0", "4.2.0", "4.3.1", "4.3.2"]);
        let all = trend_points(&sessions, "demo-app", None, None, true);
        assert_eq!(all.len(), 5);
        // The other machine's session adds five runs to the last two versions.
        assert_eq!(values(&all[4], Metric::WallClock).len(), 10);
        let one = trend_points(&sessions, "demo-app", None, Some("4.3.2"), false);
        assert_eq!(one.len(), 2);
    }
}
