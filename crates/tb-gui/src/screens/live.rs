//! The session that is being measured right now.

use std::ops::RangeInclusive;

use eframe::egui::{Align, Color32, Layout, RichText, Sense, Stroke, StrokeKind, Ui, vec2};
use egui_plot::{GridInput, GridMark, HLine, Line, LineStyle, Plot, PlotPoints, VLine};
use tb_collect::checks::Level;
use tb_core::{Metric, RunMeta, RunStatus, Slot, format_bytes};
use tb_runner::session::PlannedRun;

use crate::app::{App, Confirm, Screen, scroll};
use crate::live::{Current, Live, MARKER_KEYS, Outcome, Point};
use crate::text;
use crate::theme::{self, Pill, Table, muted, small};

const LAST_FRAMES: usize = 240;
/// More points than this cannot be told apart, and drawing them costs CPU.
const MAX_POINTS: usize = 600;

/// Fewer points with the same peaks: the highest value of each stretch.
pub fn thin(points: Vec<[f64; 2]>, max: usize) -> Vec<[f64; 2]> {
    if points.len() <= max {
        return points;
    }
    points
        .chunks(points.len().div_ceil(max))
        .filter_map(|part| part.iter().copied().max_by(|a, b| a[1].total_cmp(&b[1])))
        .collect()
}

/// About five grid lines at round values. egui_plot's own steps of ten leave most of our axes with
/// one or two numbers.
pub(super) fn round_steps(input: GridInput, bytes: bool) -> Vec<GridMark> {
    let (from, to) = input.bounds;
    let rough = (to - from) / 5.0;
    if !rough.is_finite() || rough <= 0.0 {
        return Vec::new();
    }
    let unit = if bytes && rough >= 1.0 {
        1024_f64.powf(rough.log(1024.0).floor())
    } else {
        1.0
    };
    let ten = 10_f64.powf((rough / unit).log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|n| n * ten * unit)
        .find(|step| *step >= rough * 0.999)
        .unwrap_or(rough);
    ((from / step).ceil() as i64..=(to / step).floor() as i64)
        .map(|i| GridMark {
            value: i as f64 * step,
            step_size: step,
        })
        .collect()
}

/// A plot in the app's style that only looks: no dragging or zooming by accident.
pub(super) fn plot(name: &str, height: f32) -> Plot<'_> {
    Plot::new(name.to_owned())
        .height(height)
        .show_background(false)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_axis_zoom_drag(false)
        .allow_double_click_reset(false)
        .grid_color(theme::LINE)
        .grid_spacing(eframe::egui::Rangef::new(8.0, 60.0))
        .cursor_color(Color32::TRANSPARENT)
        .x_grid_spacer(|input| round_steps(input, false))
        .y_grid_spacer(|input| round_steps(input, false))
        .set_margin_fraction(vec2(0.0, 0.05))
}

fn kpi(ui: &mut Ui, value: String, label: &str) {
    ui.spacing_mut().item_spacing.y = 1.0;
    theme::line(ui, theme::bold(value, 24.0));
    theme::line(ui, small(label));
}

impl App {
    pub(crate) fn live_screen(&mut self, ui: &mut Ui) {
        let Some(live) = &mut self.live else {
            theme::title(ui, "Nothing is running");
            ui.label(muted(
                "Start a comparison, and it shows up here while it is measured.",
            ));
            ui.add_space(8.0);
            if ui.add(theme::primary("New comparison")).clicked() {
                self.go(Screen::Setup);
            }
            return;
        };
        if live.outcome.is_some() {
            return self.finished(ui);
        }
        heading(ui, live);
        let mut abort = false;
        scroll(ui, "live", |ui| {
            strip(ui, live);
            ui.add_space(6.0);
            if let Some(cooldown) = live.cooldown {
                theme::card(ui, |ui| {
                    ui.label(theme::bold("Cooling down before the next run", 15.0));
                    let left = (cooldown.target_s - cooldown.elapsed_s).max(0.0);
                    let temps = match (cooldown.cpu_celsius, cooldown.target_celsius) {
                        (Some(now), Some(target)) => {
                            format!(" · CPU {now:.0} °C, starts early at {target:.0} °C")
                        }
                        (Some(now), None) => format!(" · CPU {now:.0} °C"),
                        _ => String::new(),
                    };
                    ui.label(muted(format!("{left:.0} s left{temps}")));
                    let part = cooldown.elapsed_s / cooldown.target_s.max(0.001);
                    bar(ui, part as f32);
                });
                ui.add_space(6.0);
            }
            if live.current.is_some() {
                run_view(ui, live);
            } else if live.cooldown.is_none() {
                theme::card(ui, |ui| ui.label("Getting ready…"));
                ui.add_space(6.0);
            }
            theme::cards(
                ui,
                "bottom",
                &[2.0, 1.1, 1.0],
                |_| theme::LINE,
                |i, ui| match i {
                    0 => process_table(ui, live),
                    1 => sensors(ui, live),
                    _ => abort = controls(ui, live),
                },
            );
            notes(ui, live);
        });
        if abort {
            self.confirm = Some(Confirm {
                title: "Abort this session?".into(),
                text: "The current run is stopped and thrown away. Runs that have finished are kept in History.".into(),
                button: "Abort session",
                action: Box::new(|app, _| {
                    if let Some(live) = &mut app.live {
                        live.abort();
                    }
                }),
            });
        }
    }

    /// After the session: what was recorded, and where to go from here.
    fn finished(&mut self, ui: &mut Ui) {
        let pair = self.live_result();
        let Some(live) = &self.live else { return };
        let (title, detail) = match &live.outcome {
            Some(Outcome::Problem(why)) => ("The session failed", Some(why.clone())),
            Some(Outcome::Aborted) => (
                "The session was aborted",
                Some("Runs that had finished are kept.".into()),
            ),
            _ => ("Finished", None),
        };
        ui.horizontal(|ui| {
            theme::title(ui, format!("{} · {title}", live.request.workload.name));
        });
        ui.add_space(4.0);
        let (mut open, mut history, mut again, mut logs) = (false, false, false, false);
        scroll(ui, "finished", |ui| {
            if let Some(detail) = detail {
                theme::card(ui, |ui| {
                    let color = if live.outcome == Some(Outcome::Aborted) {
                        theme::WARN
                    } else {
                        theme::BAD
                    };
                    theme::paragraph(ui, RichText::new(detail).color(color));
                });
                ui.add_space(6.0);
            }
            strip(ui, live);
            ui.add_space(6.0);
            theme::card(ui, |ui| run_table(ui, &live.done));
            notes(ui, live);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if pair.is_some() {
                    open = ui.add(theme::primary("Show comparison")).clicked();
                }
                again = ui.add(theme::secondary("Run again")).clicked();
                history = ui.add(theme::secondary("History")).clicked();
                if matches!(live.outcome, Some(Outcome::Problem(_))) {
                    logs = ui.add(theme::secondary("Open log folder")).clicked();
                }
            });
        });
        let request = again.then(|| live.request.clone());
        if open && let Some(pair) = pair {
            self.open_compare(ui.ctx(), pair);
        }
        if history {
            self.go(Screen::History);
        }
        if logs {
            match self.backend.log_dir() {
                Ok(folder) => self.open(ui.ctx(), folder),
                Err(error) => self.problem(format!("{error:#}")),
            }
        }
        if let Some(request) = request {
            self.start(ui.ctx(), request);
        }
    }
}

fn heading(ui: &mut Ui, live: &Live) {
    ui.horizontal(|ui| {
        let planned = live.current.as_ref().map(|run| &run.planned);
        let next = live.plan.get(live.done.len());
        match planned.or(next) {
            Some(p) => {
                let total = live.plan.len().max(live.done.len() + 1);
                let number = p.order + 1;
                theme::title(ui, format!("{} · run {number} of {total}", p.variant_name));
                theme::pill(ui, slot_name(p.slot), Pill::Side(p.slot));
                if p.warmup {
                    theme::pill(ui, "warmup, not counted", Pill::Plain);
                }
            }
            None => {
                theme::title(ui, format!("{} · starting…", live.request.workload.name));
            }
        }
        if let Some(run) = &live.current {
            let mut time = text::clock(run.sample.at());
            if let Some(expected) = live.expected_s() {
                time += &format!(" / ~{}", text::clock(expected));
            }
            theme::pill(ui, time, Pill::Plain);
        }
    });
}

fn slot_name(slot: Slot) -> &'static str {
    match slot {
        Slot::A => "A",
        Slot::B => "B",
    }
}

/// One square per run: hollow for warmups, bright once done.
fn strip(ui: &mut Ui, live: &Live) {
    const SIDE: f32 = 22.0;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
        for planned in &live.plan {
            let done = live.done.iter().find(|run| run.order == planned.order);
            let now = live
                .current
                .as_ref()
                .is_some_and(|run| run.planned.order == planned.order);
            let (rect, response) = ui.allocate_exact_size(vec2(SIDE, SIDE), Sense::hover());
            let color = theme::slot_color(planned.slot);
            let strength = if done.is_some() || now { 1.0 } else { 0.35 };
            let ink = if planned.warmup {
                let stroke = Stroke::new(1.5, color.gamma_multiply(strength));
                ui.painter()
                    .rect_stroke(rect, 5, stroke, StrokeKind::Inside);
                theme::slot_tint(planned.slot).gamma_multiply(strength)
            } else {
                ui.painter()
                    .rect_filled(rect, 5, color.gamma_multiply(strength));
                Color32::WHITE.gamma_multiply(strength.max(0.6))
            };
            if now {
                let stroke = Stroke::new(2.0, Color32::WHITE);
                ui.painter()
                    .rect_stroke(rect.expand(1.0), 6, stroke, StrokeKind::Inside);
            }
            let bad = done.is_some_and(|run| run.status != RunStatus::Ok);
            ui.painter().text(
                rect.center(),
                eframe::egui::Align2::CENTER_CENTER,
                if bad { "!" } else { slot_name(planned.slot) },
                eframe::egui::FontId::proportional(12.0),
                if bad { theme::BAD } else { ink },
            );
            response.on_hover_text(run_hint(planned, done, now));
        }
        if !live.plan.is_empty() {
            let measured = live.done.iter().filter(|run| run.usable()).count();
            let planned = live.plan.iter().filter(|run| !run.warmup).count();
            ui.add_space(6.0);
            ui.label(small(format!(
                "{measured} of {planned} measured runs done · hollow = warmup"
            )));
        }
    });
}

fn run_hint(planned: &PlannedRun, done: Option<&RunMeta>, now: bool) -> String {
    let state = match done.map(|run| &run.status) {
        Some(RunStatus::Ok) => "done".into(),
        Some(RunStatus::Aborted) => "aborted".into(),
        Some(RunStatus::Failed(why)) => format!("failed: {why}"),
        None if now => "running".into(),
        None => "waiting".into(),
    };
    let warmup = if planned.warmup { " (warmup)" } else { "" };
    format!(
        "Run {}: {}{warmup}, {state}",
        planned.order + 1,
        planned.variant_name
    )
}

fn bar(ui: &mut Ui, part: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    ui.painter().rect_filled(rect, 3, theme::DEEP);
    let mut filled = rect;
    filled.set_width(rect.width() * part.clamp(0.0, 1.0));
    ui.painter().rect_filled(filled, 3, theme::B);
}

fn run_view(ui: &mut Ui, live: &mut Live) {
    let whole = &mut live.whole_run;
    let Some(run) = &live.current else { return };
    let s = &run.sample;
    let gpu = s.gpu_pct.map_or("—".into(), |v| format!("{v:.0}%"));
    let kpis: Vec<(String, &str)> = if let Some(f) = &run.frame_stats {
        vec![
            (format!("{:.0}", f.avg_fps), "FPS (avg so far)"),
            (format!("{:.1} ms", f.p50_ms), "frametime p50"),
            (format!("{:.0}", f.low1_fps), "1% low"),
            (format!("{:.0}%", run.cpu_pct), "CPU, all cores"),
            (gpu, "GPU busy"),
        ]
    } else {
        vec![
            (text::clock(s.at()), "elapsed"),
            (format!("{:.0}%", run.cpu_pct), "CPU, all cores"),
            (format_bytes(s.resident_bytes as f64), "memory (tree)"),
            (s.processes.to_string(), "processes"),
            (gpu, "GPU busy"),
        ]
    };
    theme::cards(
        ui,
        "kpis",
        &[1.0; 5],
        |_| theme::LINE,
        |i, ui| {
            kpi(ui, kpis[i].0.clone(), kpis[i].1);
        },
    );
    ui.add_space(6.0);
    theme::card(ui, |ui| {
        if run.frames.is_empty() {
            usage_graphs(ui, run);
        } else {
            frame_graph(ui, run, whole);
        }
    });
    ui.add_space(6.0);
}

fn marker_note(ui: &mut Ui, run: &Current) {
    if let Some(marker) = run.markers.last() {
        let text = format!(
            "marker {} \"{}\" at {}",
            run.markers.len(),
            marker.label,
            text::clock(marker.t)
        );
        theme::line(ui, RichText::new(text).color(theme::MARKER));
    }
}

fn frame_graph(ui: &mut Ui, run: &Current, whole: &mut bool) {
    theme::from_right(ui, 22.0, |ui| {
        ui.selectable_value(whole, true, small("Whole run"));
        ui.selectable_value(whole, false, small("Last 240 frames"));
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.label(muted("Frametime (ms)"));
            marker_note(ui, run);
        });
    });
    let from = if *whole {
        0
    } else {
        run.frames.len().saturating_sub(LAST_FRAMES)
    };
    let shown = &run.frames[from..];
    let points = thin(shown.iter().map(|f| [f.t, f.ms]).collect(), MAX_POINTS);
    let (start, end) = (points[0][0], points[points.len() - 1][0]);
    // The scale stays put while the peaks fit, so the line does not jump up and down.
    let top = points.iter().map(|p| p[1]).fold(0.0, f64::max);
    let top = (top * 1.1 / 10.0).ceil().max(2.0) * 10.0;
    plot("frametime", 190.0)
        .show_x(false)
        .show_y(false)
        .default_x_bounds(start, end.max(start + 0.01))
        .default_y_bounds(0.0, top)
        .y_axis_formatter(|mark, _| format!("{:.0} ms", mark.value))
        .x_axis_formatter(|mark, range| time_text(mark, range, 1))
        .show(ui, |plot| {
            plot.set_plot_bounds_x(start..=end.max(start + 0.01));
            plot.set_plot_bounds_y(0.0..=top);
            for marker in run.markers.iter().filter(|m| m.t >= start) {
                plot.vline(marker_line(marker.t, &marker.label));
            }
            plot.line(
                Line::new("Frametime", PlotPoints::from(points))
                    .color(theme::slot_color(run.planned.slot))
                    .width(1.4),
            );
        });
}

/// Empty at the left edge, where it would run into the numbers of the other axis.
fn time_text(mark: GridMark, range: &RangeInclusive<f64>, decimals: usize) -> String {
    let (from, to) = (*range.start(), *range.end());
    if mark.value - from < (to - from) * 0.04 {
        return String::new();
    }
    format!("{:.decimals$} s", mark.value)
}

fn marker_line(t: f64, label: &str) -> VLine {
    VLine::new(label, t)
        .color(theme::MARKER)
        .width(1.6)
        .style(LineStyle::dashed_loose())
}

fn usage_graphs(ui: &mut Ui, run: &Current) {
    marker_note(ui, run);
    let color = theme::slot_color(run.planned.slot);
    let memory_top = run.points.iter().map(|p| p.memory).fold(1.0, f64::max) * 1.15;
    let cpu_top = run.points.iter().map(|p| p.cpu_pct).fold(0.0, f64::max);
    let cpu_top = (cpu_top * 1.15 / 10.0).ceil().max(1.0) * 10.0;
    type Value = fn(&Point) -> f64;
    let graphs: [(&str, Value, f64); 2] = [
        ("CPU (% of whole machine)", |p| p.cpu_pct, cpu_top),
        ("Memory (whole process tree)", |p| p.memory, memory_top),
    ];
    let end = run.points.last().map_or(1.0, |p| p.t).max(1.0);
    theme::split(ui, "usage", &[1.0, 1.0], |i, ui| {
        let (name, value, top) = graphs[i];
        ui.label(muted(name));
        let points = run.points.iter().map(|p| [p.t, value(p)]).collect();
        let points = thin(points, MAX_POINTS);
        plot(name, 180.0)
            .show_x(false)
            .show_y(false)
            .default_x_bounds(0.0, end)
            .default_y_bounds(0.0, top)
            .x_axis_formatter(|mark, range| time_text(mark, range, 0))
            .y_grid_spacer(move |input| round_steps(input, i == 1))
            .y_axis_formatter(move |mark, _| {
                if i == 0 {
                    format!("{:.0}%", mark.value)
                } else {
                    format_bytes(mark.value)
                }
            })
            .show(ui, |plot| {
                plot.set_plot_bounds_x(0.0..=end);
                plot.set_plot_bounds_y(0.0..=top);
                plot.hline(HLine::new("zero", 0.0).color(theme::LINE));
                for marker in &run.markers {
                    plot.vline(marker_line(marker.t, &marker.label));
                }
                plot.line(
                    Line::new(name, PlotPoints::from(points))
                        .color(color)
                        .width(1.6),
                );
            });
    });
}

fn process_table(ui: &mut Ui, live: &Live) {
    let run = live.current.as_ref();
    let count = run.map_or(0, |run| run.sample.processes);
    ui.label(muted(format!("Process tree · {count} running")));
    let mut table = Table::new(ui, "processes", &[1.0, 56.0, 76.0]);
    let mut row = |ui: &mut Ui, name: &str, cpu: String, memory: String| {
        table.row(ui, |i, ui| {
            theme::line(ui, [name, &cpu, &memory][i]);
        });
    };
    let Some(run) = run else {
        ui.label(small("Shown while a program is running"));
        return;
    };
    const SHOWN: usize = 6;
    for p in run.processes.iter().take(SHOWN) {
        row(
            ui,
            &p.name,
            format!("{:.1}%", p.cpu_pct),
            format_bytes(p.resident_bytes as f64),
        );
    }
    if run.processes.len() > SHOWN {
        let more = format!("and {} more", run.processes.len() - SHOWN);
        row(ui, &more, String::new(), String::new());
    }
    if let Some(own) = run.own_cpu_pct {
        row(
            ui,
            "TestIng-bench (self)",
            format!("{own:.1}%"),
            String::new(),
        );
    }
}

fn sensors(ui: &mut Ui, live: &Live) {
    ui.label(muted("Temps / power"));
    let sample = live.current.as_ref().map(|run| &run.sample);
    let pair = |celsius: Option<f64>, watts: Option<f64>| {
        let parts: Vec<String> = [
            celsius.map(|v| format!("{v:.0} °C")),
            watts.map(|v| format!("{v:.0} W")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() {
            "not available".to_owned()
        } else {
            parts.join(" · ")
        }
    };
    let cpu = live.cooldown.and_then(|c| c.cpu_celsius);
    theme::field(
        ui,
        "CPU",
        pair(
            sample.and_then(|s| s.cpu_celsius).or(cpu),
            sample.and_then(|s| s.cpu_watts),
        ),
    );
    theme::field(
        ui,
        "GPU",
        pair(
            sample.and_then(|s| s.gpu_celsius),
            sample.and_then(|s| s.gpu_watts),
        ),
    );
    theme::field(
        ui,
        "VRAM",
        sample
            .and_then(|s| s.gpu_memory_bytes)
            .map_or("not available".into(), |v| format_bytes(v as f64)),
    );
}

/// Returns true when the user wants to abort.
fn controls(ui: &mut Ui, live: &mut Live) -> bool {
    let wide = vec2(ui.available_width(), 34.0);
    ui.spacing_mut().item_spacing.y = 8.0;
    let can_mark = live.current.is_some() && live.aborting.is_none();
    // Buttons only centre their text in a justified layout.
    ui.vertical_centered_justified(|ui| {
        let marker = theme::marker_button("Drop marker").min_size(wide);
        if ui
            .add_enabled(can_mark, marker)
            .on_hover_text(format!(
                "While the program has the focus, use {MARKER_KEYS}."
            ))
            .clicked()
        {
            live.drop_marker();
        }
        if cfg!(windows) {
            ui.label(small(MARKER_KEYS));
        }
        let Some(since) = live.aborting else {
            return ui
                .add(theme::secondary("Abort session").min_size(wide))
                .clicked();
        };
        ui.label(RichText::new("Stopping…").color(theme::WARN));
        if since.elapsed().as_secs() < 10 {
            // Without events there would be no redraw to bring up the button.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs(1));
        } else if ui
            .add(theme::danger("Force stop").min_size(wide))
            .on_hover_text(
                "Ends the measuring program at once. The tested program may keep running.",
            )
            .clicked()
        {
            live.force_stop();
        }
        false
    })
    .inner
}

fn notes(ui: &mut Ui, live: &Live) {
    let checks = live.checks.iter().filter(|check| check.level != Level::Ok);
    // The same trouble in every run is one note.
    let mut warnings: Vec<(&str, Vec<String>)> = Vec::new();
    for run in &live.done {
        for text in &run.warnings {
            let number = (run.order + 1).to_string();
            match warnings.iter_mut().find(|(known, _)| known == text) {
                Some((_, runs)) => runs.push(number),
                None => warnings.push((text, vec![number])),
            }
        }
    }
    let mut lines: Vec<String> = checks.map(|check| check.detail.clone()).collect();
    lines.extend(live.notes.iter().cloned());
    lines.extend(
        warnings
            .iter()
            .map(|(text, runs)| format!("Run {}: {text}", runs.join(", "))),
    );
    if lines.is_empty() {
        return;
    }
    ui.add_space(6.0);
    theme::card(ui, |ui| {
        ui.label(muted("Notes"));
        // Newest last; the start of a long list is the least interesting part.
        for text in lines.iter().skip(lines.len().saturating_sub(12)) {
            theme::paragraph(ui, RichText::new(text).color(theme::WARN).size(12.5));
        }
    });
}

fn run_table(ui: &mut Ui, runs: &[RunMeta]) {
    if runs.is_empty() {
        ui.label(muted("No run was finished."));
        return;
    }
    let columns: Vec<Metric> = [
        Metric::AvgFps,
        Metric::Low1Fps,
        Metric::WallClock,
        Metric::Throughput,
        Metric::CpuAvg,
        Metric::CpuTime,
        Metric::MemPeak,
        Metric::GpuBusy,
    ]
    .into_iter()
    .filter(|m| runs.iter().any(|run| run.metrics.get(*m).is_some()))
    .take(5)
    .collect();
    let mut widths = vec![34.0, 1.6, 1.0];
    widths.extend(columns.iter().map(|_| 1.0));
    let mut table = Table::new(ui, "runs", &widths);
    let mut names = vec!["Run", "Variant", "Status"];
    names.extend(columns.iter().map(|m| m.label()));
    table.header(ui, &names);
    for run in runs {
        table.row(ui, |i, ui| match i {
            0 => {
                ui.label((run.order + 1).to_string());
            }
            1 => {
                theme::pill(ui, &run.variant_name, Pill::Side(run.slot));
            }
            2 => {
                let (text, color) = match &run.status {
                    RunStatus::Ok if run.warmup => ("warmup".into(), theme::MUTED),
                    RunStatus::Ok => ("ok".into(), theme::GOOD),
                    RunStatus::Aborted => ("aborted".into(), theme::WARN),
                    RunStatus::Failed(why) => (format!("failed: {why}"), theme::BAD),
                };
                theme::line(ui, RichText::new(text).color(color));
            }
            _ => {
                let m = columns[i - 3];
                let value = run.metrics.get(m).map_or("—".into(), |v| m.format(v));
                theme::line(ui, value);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_steps_are_round() {
        let steps = |from, to, bytes| -> Vec<f64> {
            let input = GridInput {
                bounds: (from, to),
                base_step_size: 1.0,
            };
            let marks = round_steps(input, bytes);
            marks.iter().map(|mark| mark.value).collect()
        };
        assert_eq!(steps(103.0, 121.0, false), [105.0, 110.0, 115.0, 120.0]);
        let gib = f64::from(1 << 30);
        let expected = [0.0, 5.0, 10.0].map(|n| n * gib);
        assert_eq!(steps(0.0, 11.0 * gib, true), expected);
        assert!(steps(1.0, 1.0, false).is_empty());
    }

    #[test]
    fn thinning_keeps_the_spikes() {
        let mut points: Vec<[f64; 2]> = (0..10_000).map(|i| [f64::from(i), 8.0]).collect();
        points[7777][1] = 40.0;
        let out = thin(points, 600);
        assert!(out.len() <= 600);
        assert!(out.contains(&[7777.0, 40.0]));
    }
}
