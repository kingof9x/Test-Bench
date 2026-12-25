//! The verdict: cards first, then the evidence.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use chrono::Local;
use eframe::egui::containers::menu::MenuButton;
use eframe::egui::{Align, ComboBox, Context, DragValue, Layout, RichText, Ui};
use egui_plot::{Corner, Legend, Line, PlotPoints, Points};
use tb_core::compare::{CompareInput, Comparison, MetricComparison, Verdict, compare};
use tb_core::{
    Id, LOWS_DEFINITION, MarkerTrim, Metric, RunData, Session, Slot, Unit, Workload, stats,
};

use super::live::{plot, round_steps};
use crate::app::{App, Screen, date, scroll};
use crate::backend::{Backend, FileDialog};
use crate::theme::{self, Pill, Table, muted, small};

/// One side: the runs of a variant in one or more sessions.
#[derive(Debug, Clone, PartialEq)]
pub struct SideRef {
    pub sessions: Vec<Id>,
    pub variant: Id,
    pub label: String,
}

/// What to compare.
#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub workload: Workload,
    pub a: SideRef,
    pub b: SideRef,
}

impl SideRef {
    pub fn new(session: &Session, variant: &Id) -> Self {
        Self {
            sessions: vec![session.id.clone()],
            variant: variant.clone(),
            label: session
                .workload
                .variant(variant)
                .map_or_else(|| "Unknown variant".into(), |v| v.name.clone()),
        }
    }
}

impl Pair {
    /// A session with both sides in it.
    pub fn of_session(session: &Session) -> Option<Self> {
        Some(Self {
            workload: session.workload.clone(),
            a: SideRef::new(session, &session.variant_a),
            b: SideRef::new(session, session.variant_b.as_ref()?),
        })
    }

    /// Two sides from anywhere. Equal names get something to tell them apart by.
    pub fn of_sides(a: (&Session, &Id), b: (&Session, &Id)) -> Self {
        let mut pair = Self {
            workload: b.0.workload.clone(),
            a: SideRef::new(a.0, a.1),
            b: SideRef::new(b.0, b.1),
        };
        if pair.a.label == pair.b.label {
            let tell = |s: &Session| {
                if a.0.os != b.0.os {
                    s.os.label().to_owned()
                } else if a.0.machine != b.0.machine {
                    s.machine.clone()
                } else if date(a.0.started_at) != date(b.0.started_at) {
                    date(s.started_at)
                } else {
                    s.started_at
                        .with_timezone(&Local)
                        .format("%H:%M")
                        .to_string()
                }
            };
            pair.a.label = format!("{} ({})", pair.a.label, tell(a.0));
            pair.b.label = format!("{} ({})", pair.b.label, tell(b.0));
        }
        pair
    }

    pub fn same_variants(&self, other: &Self) -> bool {
        self.a.variant == other.a.variant && self.b.variant == other.b.variant
    }

    /// The same comparison with the other's runs added.
    pub fn with_sessions_of(&self, other: &Self) -> Self {
        let mut out = other.clone();
        for (mine, theirs) in [(&self.a, &mut out.a), (&self.b, &mut out.b)] {
            let new = std::mem::take(&mut theirs.sessions);
            theirs.sessions = mine.sessions.clone();
            theirs
                .sessions
                .extend(new.into_iter().filter(|id| !mine.sessions.contains(id)));
        }
        out
    }

    /// Every session involved, once.
    pub fn sessions(&self) -> Vec<Id> {
        let mut ids: Vec<Id> = [&self.a, &self.b]
            .into_iter()
            .flat_map(|side| side.sessions.clone())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    fn swapped(self) -> Self {
        Self {
            workload: self.workload,
            a: self.b,
            b: self.a,
        }
    }
}

/// The runs behind the comparison, kept so that another trim does not need the store again.
pub struct Loaded {
    a: CompareInput,
    b: CompareInput,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Trim {
    pub discard_first_s: f64,
    pub markers: Option<MarkerTrim>,
}

#[derive(Default)]
pub struct State {
    pub pair: Option<Pair>,
    loaded: Option<Arc<Loaded>>,
    pub comparison: Option<Comparison>,
    trim: Option<Trim>,
    show_trim: bool,
    pub metric: Option<Metric>,
    /// Counts requests, so a slow answer to an earlier one is ignored.
    request: u64,
}

fn load(backend: &dyn Backend, pair: &Pair, sessions: &[Session]) -> Result<Loaded> {
    let mut data: BTreeMap<Id, Vec<RunData>> = BTreeMap::new();
    for id in pair.sessions() {
        let runs = backend
            .session_data(&id)
            .context("The recorded runs could not be read")?;
        data.insert(id, runs);
    }
    let find = |id: &Id| sessions.iter().find(|s| s.id == *id);
    let mut warnings = Vec::new();
    let mut side = |side: &SideRef| {
        let used: Vec<&Session> = side.sessions.iter().filter_map(find).collect();
        let fingerprint = used
            .last()
            .map(|s| s.fingerprint.clone())
            .unwrap_or_default();
        if used.iter().any(|s| s.fingerprint.hash != fingerprint.hash) {
            warnings.push(format!(
                "{} mixes runs from different hardware.",
                side.label
            ));
        }
        let mut settings: Vec<_> = used
            .iter()
            .filter_map(|s| s.workload.variant(&side.variant))
            .map(|v| (&v.launch, &v.env, v.affinity, v.priority))
            .collect();
        settings.dedup();
        if settings.len() > 1 {
            warnings.push(format!(
                "The settings of {} changed between the sessions that are combined here.",
                side.label
            ));
        }
        CompareInput {
            label: side.label.clone(),
            fingerprint,
            runs: side
                .sessions
                .iter()
                .filter_map(|id| data.get(id))
                .flatten()
                .filter(|run| run.meta.variant_id == side.variant)
                .cloned()
                .collect(),
        }
    };
    let (a, b) = (side(&pair.a), side(&pair.b));
    let workloads: std::collections::BTreeSet<&Id> = pair
        .sessions()
        .iter()
        .filter_map(find)
        .map(|s| &s.workload_id)
        .collect();
    if workloads.len() > 1 {
        warnings.push("The two sides were recorded for different workloads.".into());
    }
    tracing::info!(a = a.runs.len(), b = b.runs.len(), "loaded runs to compare");
    Ok(Loaded { a, b, warnings })
}

fn evaluate(workload: &Workload, loaded: &Loaded, trim: Option<Trim>) -> Comparison {
    let mut result = match trim {
        None => compare(workload, &loaded.a, &loaded.b),
        Some(trim) => {
            let mut workload = workload.clone();
            workload.discard_first_s = trim.discard_first_s;
            workload.trim = trim.markers;
            let mut warnings = Vec::new();
            let mut again = |input: &CompareInput| {
                let mut input = input.clone();
                for run in &mut input.runs {
                    let meta = &mut run.meta;
                    let (metrics, problems) = stats::summarize(
                        &workload,
                        &run.run,
                        run.frames.as_ref(),
                        &meta.markers,
                        &meta.output_tail,
                    );
                    meta.metrics = metrics;
                    if meta.usable() {
                        warnings.extend(
                            problems
                                .into_iter()
                                .map(|text| format!("Run {}: {text}", meta.order + 1)),
                        );
                    }
                }
                input
            };
            let (a, b) = (again(&loaded.a), again(&loaded.b));
            let mut result = compare(&workload, &a, &b);
            result.warnings.extend(warnings);
            result
        }
    };
    result.warnings.extend(loaded.warnings.iter().cloned());
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Export {
    Html,
    Pdf,
    Csv,
    Json,
}

impl Export {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Html, "Web page (HTML)…"),
        (Self::Pdf, "PDF…"),
        (Self::Csv, "Spreadsheet (CSV)…"),
        (Self::Json, "Raw data (JSON)…"),
    ];

    fn extension(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Pdf => "pdf",
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

/// A name that is safe as a file name on both systems.
pub fn file_name(text: &str) -> String {
    let safe: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || " .-_()".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    safe.trim_matches([' ', '.']).to_owned()
}

/// Asks where to, and writes it. None when the user cancels.
pub(super) fn save_as(
    backend: &dyn Backend,
    name: String,
    kind: Export,
    text: &dyn Fn(Export) -> Result<String>,
) -> Result<Option<PathBuf>> {
    let dialog = FileDialog::Save {
        title: "Export report",
        name: format!("{name}.{}", kind.extension()),
        extension: kind.extension(),
    };
    let Some(file) = backend.choose_file(dialog) else {
        return Ok(None);
    };
    if kind == Export::Pdf {
        let page = std::env::temp_dir().join(format!("testing-bench-{}.html", tb_core::new_id()));
        std::fs::write(&page, text(Export::Html)?)?;
        let result = tb_report::html_to_pdf(&page, &file);
        let _ = std::fs::remove_file(&page);
        result?;
    } else {
        std::fs::write(&file, text(kind)?)
            .with_context(|| format!("{} could not be written", file.display()))?;
    }
    tracing::info!(file = %file.display(), "report saved");
    Ok(Some(file))
}

/// Writes a page to the reports folder and opens it in the browser.
pub(super) fn show_page(backend: &dyn Backend, name: &str, page: &str) -> Result<()> {
    let folder = backend.report_dir()?;
    std::fs::create_dir_all(&folder)?;
    let file = folder.join(format!("{name}.html"));
    std::fs::write(&file, page)
        .with_context(|| format!("{} could not be written", file.display()))?;
    backend.open_path(&file)
}

pub fn verdict_color(verdict: Verdict) -> eframe::egui::Color32 {
    match verdict {
        Verdict::BBetter => theme::GOOD,
        Verdict::BWorse => theme::BAD,
        Verdict::BHigher | Verdict::BLower => theme::B_TINT,
        Verdict::TooNoisy | Verdict::NeedMoreRuns => theme::WARN,
        Verdict::NoRealDifference | Verdict::NotComparable => theme::NEUTRAL,
    }
}

impl App {
    /// Loads and shows a comparison.
    pub fn open_compare(&mut self, ctx: &Context, pair: Pair) {
        self.go(Screen::Compare);
        let state = &mut self.compare;
        state.request += 1;
        let request = state.request;
        state.trim = None;
        state.show_trim = false;
        state.metric = None;
        state.comparison = None;
        state.loaded = None;
        state.pair = Some(pair.clone());
        // The session that just ended may not be in the list yet.
        let mut sessions: Vec<Session> = self.sessions.iter().map(|e| e.session.clone()).collect();
        if let Some(session) = self.live.as_ref().and_then(|live| live.session.clone()) {
            sessions.retain(|s| s.id != session.id);
            sessions.push(session);
        }
        self.spawn(
            ctx,
            "Comparing",
            move |backend| {
                let loaded = load(backend, &pair, &sessions)?;
                let comparison = evaluate(&pair.workload, &loaded, None);
                Ok((loaded, comparison))
            },
            move |app, _, (loaded, comparison)| {
                if app.compare.request == request {
                    app.compare.loaded = Some(Arc::new(loaded));
                    app.compare.comparison = Some(comparison);
                }
            },
        );
    }

    fn compare_again(&mut self, ctx: &Context, trim: Option<Trim>) {
        let state = &mut self.compare;
        let (Some(loaded), Some(pair)) = (state.loaded.clone(), &state.pair) else {
            return;
        };
        state.request += 1;
        let (request, workload) = (state.request, pair.workload.clone());
        self.spawn(
            ctx,
            "Comparing",
            move |_| Ok(evaluate(&workload, &loaded, trim)),
            move |app, _, comparison| {
                if app.compare.request == request {
                    app.compare.comparison = Some(comparison);
                }
            },
        );
    }

    fn export(&mut self, ctx: &Context, kind: Export, comparison: Comparison) {
        let label = if kind == Export::Pdf {
            "Making the PDF"
        } else {
            "Saving the report"
        };
        self.spawn(
            ctx,
            label,
            move |backend| {
                let name = file_name(&format!(
                    "{} - {} vs {}",
                    comparison.workload, comparison.a.label, comparison.b.label
                ));
                save_as(backend, name, kind, &|kind| {
                    Ok(match kind {
                        Export::Csv => tb_report::csv(&comparison),
                        Export::Json => tb_report::json(&comparison)?,
                        Export::Html | Export::Pdf => tb_report::html(&comparison),
                    })
                })
            },
            |app, _, file| {
                if let Some(file) = file {
                    app.info(format!("Saved {}", file.display()), Some(file));
                }
            },
        );
    }

    pub(crate) fn compare_screen(&mut self, ui: &mut Ui) {
        let Some(pair) = self.compare.pair.clone() else {
            theme::title(ui, "Compare");
            ui.label(muted(
                "Run a comparison, or pick finished sessions in History.",
            ));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add(theme::primary("New comparison")).clicked() {
                    self.go(Screen::Setup);
                }
                if ui.add(theme::secondary("Go to History")).clicked() {
                    self.go(Screen::History);
                }
            });
            return;
        };
        let Some(c) = self.compare.comparison.take() else {
            theme::title(ui, format!("{} · comparison", pair.workload.name));
            if self.busy() {
                ui.label(muted("Reading the runs and working out the verdict…"));
            } else if ui.add(theme::secondary("Try again")).clicked() {
                self.open_compare(ui.ctx(), pair);
            }
            return;
        };

        ui.horizontal(|ui| {
            theme::title(ui, format!("{} ·", c.workload));
            theme::pill(ui, format!("A {}", c.a.label), Pill::Side(Slot::A));
            ui.label("vs");
            theme::pill(ui, format!("B {}", c.b.label), Pill::Side(Slot::B));
            let runs = format!("{} + {} runs", c.a.runs.len(), c.b.runs.len());
            if c.same_hardware {
                theme::pill(ui, format!("{runs} · same hardware"), Pill::Good);
            } else {
                theme::pill(ui, format!("{runs} · different hardware"), Pill::Warn);
            }
            let sessions = pair.sessions().len();
            if pair.a.sessions.len() > 1 || pair.b.sessions.len() > 1 {
                theme::pill(ui, format!("{sessions} sessions combined"), Pill::Plain);
            }
        });
        ui.add_space(4.0);

        let mut action = None;
        scroll(ui, "compare", |ui| {
            action = actions(ui, &mut self.compare);
            ui.add_space(4.0);
            headline(ui, &c);
            ui.add_space(6.0);
            let has_frames = !c.a.cdf.is_empty() || !c.b.cdf.is_empty();
            let metric = &mut self.compare.metric;
            if has_frames {
                theme::cards(
                    ui,
                    "charts",
                    &[1.25, 1.0],
                    |_| theme::LINE,
                    |i, ui| {
                        if i == 0 {
                            cdf(ui, &c);
                        } else {
                            scatter(ui, &c, metric);
                        }
                    },
                );
            } else {
                theme::card(ui, |ui| scatter(ui, &c, metric));
            }
            ui.add_space(6.0);
            let others = |ui: &mut Ui| {
                warnings(ui, &c);
                theme::card(ui, |ui| environment(ui, &c));
            };
            if ui.available_width() < 860.0 {
                // Side by side, the numbers would not fit.
                theme::card(ui, |ui| metrics(ui, &c));
                ui.add_space(6.0);
                others(ui);
            } else {
                theme::split(ui, "details", &[1.25, 1.0], |i, ui| {
                    if i == 0 {
                        theme::card(ui, |ui| metrics(ui, &c));
                    } else {
                        others(ui);
                    }
                });
            }
        });
        let ctx = ui.ctx().clone();
        match action {
            Some(Action::Export(kind)) => self.export(&ctx, kind, c.clone()),
            Some(Action::Open) => {
                let shown = c.clone();
                self.spawn(
                    &ctx,
                    "Opening the report",
                    move |backend| {
                        let name = file_name(&format!(
                            "{} {}",
                            shown.workload,
                            Local::now().format("%Y-%m-%d %H%M%S")
                        ));
                        show_page(backend, &name, &tb_report::html(&shown))
                    },
                    |_, _, ()| {},
                );
            }
            Some(Action::AddRuns) => self.add_runs(pair),
            Some(Action::Swap) => {
                self.open_compare(&ctx, pair.swapped());
                return;
            }
            Some(Action::Trim(trim)) => self.compare_again(&ctx, trim),
            None => {}
        }
        self.compare.comparison = Some(c);
    }

    fn add_runs(&mut self, pair: Pair) {
        let library = self
            .workloads
            .iter()
            .find(|w| w.id == pair.workload.id)
            .cloned();
        let Some(workload) = library.filter(|w| {
            w.variant(&pair.a.variant).is_some() && w.variant(&pair.b.variant).is_some()
        }) else {
            self.problem("This workload or one of its variants is no longer in the Library, so no runs can be added.");
            return;
        };
        self.setup.choose(
            &workload,
            Some(pair.a.variant.clone()),
            Some(pair.b.variant.clone()),
            &*self.backend,
        );
        self.setup.add_to = Some(pair);
        self.go(Screen::Setup);
    }
}

enum Action {
    Export(Export),
    Open,
    AddRuns,
    Swap,
    Trim(Option<Trim>),
}

fn actions(ui: &mut Ui, state: &mut State) -> Option<Action> {
    let mut action = None;
    ui.horizontal(|ui| {
        MenuButton::from_button(theme::primary("Export report")).ui(ui, |ui| {
            for (kind, name) in Export::ALL {
                if ui.button(name).clicked() {
                    action = Some(Action::Export(kind));
                    ui.close();
                }
            }
        });
        if ui.button("Open report").clicked() {
            action = Some(Action::Open);
        }
        if ui
            .button("Add runs")
            .on_hover_text("Measures the same two variants again and combines the results.")
            .clicked()
        {
            action = Some(Action::AddRuns);
        }
        if ui.button("Swap A and B").clicked() {
            action = Some(Action::Swap);
        }
        ui.toggle_value(&mut state.show_trim, "Trim…")
            .on_hover_text("Leave out loading screens or menus, and work out the verdict again.");
    });
    if state.show_trim
        && let Some(pair) = &state.pair
    {
        let mut trim = state.trim.unwrap_or(Trim {
            discard_first_s: pair.workload.discard_first_s,
            markers: pair.workload.trim,
        });
        let before = trim;
        ui.horizontal(|ui| {
            ui.label("Ignore the first");
            ui.add(
                DragValue::new(&mut trim.discard_first_s)
                    .range(0.0..=86_400.0)
                    .speed(0.2)
                    .max_decimals(1)
                    .suffix(" s"),
            );
            let mut on = trim.markers.is_some();
            let mut range = trim.markers.unwrap_or(MarkerTrim { from: 1, to: 2 });
            ui.checkbox(&mut on, "Only from marker");
            ui.add_enabled(on, DragValue::new(&mut range.from).range(1..=99));
            ui.label("to marker");
            ui.add_enabled(on, DragValue::new(&mut range.to).range(1..=99));
            trim.markers = on.then_some(range);
            if ui.add(theme::primary("Apply")).clicked() {
                action = Some(Action::Trim(Some(trim)));
            }
            if state.trim.is_some() && ui.button("As recorded").clicked() {
                action = Some(Action::Trim(None));
            }
        });
        if trim != before {
            state.trim = Some(trim);
        }
        if matches!(action, Some(Action::Trim(None))) {
            state.trim = None;
        }
    }
    action
}

fn headline(ui: &mut Ui, c: &Comparison) {
    let shown: Vec<&MetricComparison> = c.headline.iter().filter_map(|m| c.metric(*m)).collect();
    if shown.is_empty() {
        theme::card(ui, |ui| ui.label("There are no finished runs to compare."));
        return;
    }
    theme::cards(
        ui,
        "headline",
        &vec![1.0; shown.len()],
        |_| theme::LINE,
        |i, ui| {
            let m = shown[i];
            ui.spacing_mut().item_spacing.y = 2.0;
            let color = verdict_color(m.verdict);
            let delta = theme::line(ui, theme::bold(m.delta_text(), 25.0).color(color));
            if let Some(plain) = plain_delta(c, m) {
                delta.on_hover_text(plain);
            }
            let name = theme::line(ui, format!("{}, B vs A", m.metric.label()));
            if matches!(m.metric, Metric::Low1Fps | Metric::Low01Fps) {
                name.on_hover_text(LOWS_DEFINITION);
            }
            theme::paragraph(ui, RichText::new(m.verdict_text()).color(color).size(13.0));
            theme::paragraph(ui, small(m.ci_text()));
            if m.second_check_disagrees() {
                theme::paragraph(
                    ui,
                    RichText::new("The second check (Mann-Whitney) is not sure.")
                        .color(theme::WARN)
                        .size(12.0),
                );
            }
        },
    );
}

/// "117.6 → 109.1", for hovering over a percentage.
fn plain_delta(c: &Comparison, m: &MetricComparison) -> Option<String> {
    let (a, b) = (m.a.as_ref()?, m.b.as_ref()?);
    Some(format!(
        "A {} → B {}",
        c.format(m.metric, a.mean),
        c.format(m.metric, b.mean)
    ))
}

const CHART: f32 = 190.0;

fn cdf(ui: &mut Ui, c: &Comparison) {
    theme::line(
        ui,
        muted("Frametime distribution (CDF) · further left is better"),
    );
    // The slowest frames of all would squeeze everything else into the edge.
    let reach = |points: &[(f64, f64)]| {
        let at = |share| points.iter().find(|p| p.1 >= share).or(points.last());
        Some(at(0.995)?.0.min(at(0.5)?.0 * 2.0))
    };
    let start = |points: &[(f64, f64)]| points.first().map(|p| p.0);
    let sides = [(&c.a, "A"), (&c.b, "B")];
    let ends = sides.iter().filter_map(|(s, _)| reach(&s.cdf));
    let to = ends.fold(f64::NEG_INFINITY, f64::max);
    let from = sides
        .iter()
        .filter_map(|(s, _)| start(&s.cdf))
        .fold(f64::INFINITY, f64::min);
    let pad = ((to - from) * 0.05).max(0.2);
    let (from, to) = ((from - pad).max(0.0), to + pad);
    plot("cdf", CHART)
        .legend(
            Legend::default()
                .position(Corner::RightBottom)
                .background_alpha(0.0),
        )
        .default_x_bounds(from, to)
        .default_y_bounds(0.0, 1.02)
        .x_axis_formatter(|mark, _| format!("{} ms", mark.value))
        .y_axis_formatter(|mark, _| format!("{:.0}%", mark.value * 100.0))
        .label_formatter(|at| match at {
            egui_plot::HoverPosition::NearDataPoint {
                plot_name,
                position,
                ..
            } => Some(format!(
                "{plot_name}\n{:.1}% of frames took {:.1} ms or less",
                position.y * 100.0,
                position.x
            )),
            egui_plot::HoverPosition::Elsewhere { .. } => None,
        })
        .show(ui, |plot| {
            for ((side, letter), slot) in sides.iter().zip([Slot::A, Slot::B]) {
                let points: Vec<[f64; 2]> = side.cdf.iter().map(|p| [p.0, p.1]).collect();
                if points.is_empty() {
                    continue;
                }
                plot.line(
                    Line::new(format!("{letter} {}", side.label), PlotPoints::from(points))
                        .color(theme::slot_color(slot))
                        .width(2.0),
                );
            }
        });
}

/// Axis text: the unit, without decimals that say nothing at this scale.
pub(super) fn axis_text(metric: Metric, value: f64, step: f64) -> String {
    match metric.unit() {
        Unit::Bytes | Unit::Count => metric.format(value),
        unit => {
            let decimals = if step >= 1.0 {
                0
            } else if step >= 0.1 {
                1
            } else {
                2
            };
            let suffix = match unit {
                Unit::Ms => " ms",
                Unit::Seconds => " s",
                Unit::Percent => "%",
                Unit::Watts => " W",
                Unit::Celsius => " °C",
                _ => "",
            };
            format!("{value:.decimals$}{suffix}")
        }
    }
}

fn scatter(ui: &mut Ui, c: &Comparison, chosen: &mut Option<Metric>) {
    let first = c.headline.first().copied().unwrap_or(Metric::WallClock);
    let metric = chosen.unwrap_or(first);
    theme::from_right(ui, 20.0, |ui| {
        metric_picker(
            ui,
            "scatter metric",
            metric,
            c.metrics.iter().map(|m| m.metric),
            |m| {
                *chosen = Some(m);
            },
        );
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            theme::line(ui, muted("By run (drift check)"));
        });
    });
    let sides = [(&c.a, Slot::A), (&c.b, Slot::B)];
    let row = c.metric(metric);
    let runs = c.a.runs.len().max(c.b.runs.len());
    plot("scatter", CHART)
        .default_x_bounds(0.4, runs as f64 + 0.6)
        .set_margin_fraction(eframe::egui::vec2(0.02, 0.15))
        .x_grid_spacer(egui_plot::uniform_grid_spacer(|_| [1.0, 1.0, 1.0]))
        .x_axis_formatter(|mark, _| {
            if mark.value.fract() == 0.0 && mark.value >= 1.0 {
                format!("run {:.0}", mark.value)
            } else {
                String::new()
            }
        })
        .y_grid_spacer(move |input| round_steps(input, metric.unit() == Unit::Bytes))
        .y_axis_formatter(move |mark, _| axis_text(metric, mark.value, mark.step_size))
        .label_formatter(move |at| match at {
            egui_plot::HoverPosition::NearDataPoint {
                plot_name,
                position,
                ..
            } => Some(format!("{plot_name}\n{}", metric.format(position.y))),
            egui_plot::HoverPosition::Elsewhere { .. } => None,
        })
        .show(ui, |plot| {
            for (side, slot) in sides {
                let shift = if slot == Slot::A { -0.08 } else { 0.08 };
                let outliers = row
                    .and_then(|r| {
                        if slot == Slot::A {
                            r.a.as_ref()
                        } else {
                            r.b.as_ref()
                        }
                    })
                    .map(|g| g.outliers.clone())
                    .unwrap_or_default();
                let points: Vec<[f64; 2]> = side
                    .runs
                    .iter()
                    .enumerate()
                    .filter_map(|(i, run)| Some([i as f64 + 1.0 + shift, run.metrics.get(metric)?]))
                    .collect();
                let odd: Vec<[f64; 2]> = side
                    .runs
                    .iter()
                    .filter_map(|run| run.metrics.get(metric))
                    .enumerate()
                    .filter(|(i, _)| outliers.contains(i))
                    .filter_map(|(i, _)| points.get(i).copied())
                    .collect();
                plot.points(
                    Points::new(side.label.clone(), points)
                        .color(theme::slot_color(slot))
                        .radius(5.0),
                );
                if !odd.is_empty() {
                    plot.points(
                        Points::new("Outlier", odd)
                            .color(theme::MARKER)
                            .filled(false)
                            .radius(9.0),
                    );
                }
            }
        });
    if row.is_some_and(|r| {
        [&r.a, &r.b]
            .into_iter()
            .flatten()
            .any(|g| !g.outliers.is_empty())
    }) {
        ui.label(small(
            "Ringed runs are far from the others. They still count.",
        ));
    }
}

pub(super) fn metric_picker(
    ui: &mut Ui,
    name: &str,
    now: Metric,
    all: impl Iterator<Item = Metric>,
    mut choose: impl FnMut(Metric),
) {
    ComboBox::from_id_salt(name)
        .selected_text(now.label())
        .width(150.0)
        .height(320.0)
        .show_ui(ui, |ui| {
            for m in all {
                if ui.selectable_label(m == now, m.label()).clicked() {
                    choose(m);
                }
            }
        });
}

fn metrics(ui: &mut Ui, c: &Comparison) {
    let mut table = Table::new(ui, "metrics", &[1.5, 1.0, 1.0, 0.9, 1.3]);
    table.row(ui, |i, ui| {
        let text = ["Metric", "A", "B", "Δ", "Verdict"][i];
        let color = [
            theme::MUTED,
            theme::A_TINT,
            theme::B_TINT,
            theme::MUTED,
            theme::MUTED,
        ][i];
        theme::line(ui, RichText::new(text).color(color));
    });
    for m in &c.metrics {
        let mean = |group: &Option<tb_core::Group>| {
            group.as_ref().map_or("—".into(), |g| {
                let mark = if g.noisy { " ~" } else { "" };
                format!("{}{mark}", c.format(m.metric, g.mean))
            })
        };
        let hover = |group: &Option<tb_core::Group>| {
            group.as_ref().map(|g| {
                format!(
                    "{} runs · standard deviation {} · CV {:.1}%{}",
                    g.n,
                    c.format(m.metric, g.sd),
                    g.cv_pct,
                    if g.noisy {
                        " · noisy: the runs differ by more than 3%"
                    } else {
                        ""
                    }
                )
            })
        };
        let color = verdict_color(m.verdict);
        table.row(ui, |i, ui| match i {
            0 => {
                let label = theme::line(ui, m.metric.label());
                if matches!(m.metric, Metric::Low1Fps | Metric::Low01Fps) {
                    label.on_hover_text(LOWS_DEFINITION);
                }
            }
            1 | 2 => {
                let group = if i == 1 { &m.a } else { &m.b };
                let label = theme::line(ui, mean(group));
                if let Some(text) = hover(group) {
                    label.on_hover_text(text);
                }
            }
            3 => {
                let mut text = m.ci_text();
                if let Some(p) = m.mann_whitney_p {
                    text += &format!(" · Mann-Whitney p = {p:.3}");
                }
                theme::line(ui, RichText::new(m.delta_text()).color(color)).on_hover_text(text);
            }
            _ => {
                theme::line(ui, RichText::new(m.verdict_text()).color(color).size(12.5));
            }
        });
    }
    ui.add_space(4.0);
    let lows = c.metric(Metric::Low1Fps).is_some();
    theme::paragraph(
        ui,
        small(
            "Δ is B compared to A, from the averages of the runs. ~ marks a value whose runs differ by more than 3%. Hover over a number for its spread and confidence interval (CI).",
        ),
    );
    if lows {
        theme::paragraph(ui, small(LOWS_DEFINITION));
    }
}

fn warnings(ui: &mut Ui, c: &Comparison) {
    if c.warnings.is_empty() {
        return;
    }
    theme::card(ui, |ui| {
        for text in &c.warnings {
            theme::warning(ui, text);
        }
    });
    ui.add_space(6.0);
}

fn environment(ui: &mut Ui, c: &Comparison) {
    ui.label(muted("Environment differences"));
    if c.env_diff.is_empty() {
        ui.label("Nothing that was recorded differs.");
        return;
    }
    let mut table = Table::new(ui, "environment", &[0.8, 1.2, 1.2]);
    for d in &c.env_diff {
        table.tall_row(ui, |i, ui| {
            let (text, color) = match i {
                0 => (&d.field, theme::MUTED),
                1 => (&d.a, theme::TEXT),
                _ => (&d.b, theme::BAD),
            };
            theme::paragraph(ui, RichText::new(text).color(color).size(12.5));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::session_of;
    use tb_core::demo;

    #[test]
    fn added_runs_are_pooled_with_the_earlier_ones() {
        let (w, a, b) = demo::app();
        let (one, two) = (session_of(&w, &[&a, &b], 2), session_of(&w, &[&a, &b], 1));
        let pair = Pair::of_session(&one.0)
            .unwrap()
            .with_sessions_of(&Pair::of_session(&two.0).unwrap());
        assert_eq!(pair.sessions().len(), 2);
        let backend = crate::demo::DemoBackend::empty(1.0);
        assert!(load(&backend, &pair, &[]).is_err(), "unknown sessions");
        // Adding the same session twice changes nothing.
        let again = pair.with_sessions_of(&Pair::of_session(&two.0).unwrap());
        assert_eq!(again.sessions().len(), 2);
        assert_eq!(again.a.sessions.len(), 2);
    }

    #[test]
    fn a_trim_changes_the_numbers() {
        let (w, a, b) = demo::game();
        let loaded = Loaded {
            a,
            b,
            warnings: vec![],
        };
        let load_time = |c: &Comparison| c.metric(Metric::CpuTime).unwrap().a.clone().unwrap().mean;
        let whole = evaluate(&w, &loaded, None);
        let trimmed = evaluate(
            &w,
            &loaded,
            Some(Trim {
                discard_first_s: 40.0,
                markers: None,
            }),
        );
        assert!(load_time(&trimmed) < load_time(&whole));
        let missing = Trim {
            discard_first_s: 0.0,
            markers: Some(MarkerTrim { from: 4, to: 5 }),
        };
        let missing = evaluate(&w, &loaded, Some(missing));
        assert!(missing.warnings.iter().any(|w| w.contains("trim markers")));
    }

    #[test]
    fn same_named_sides_can_be_told_apart() {
        let (w, a, _) = demo::app();
        let (one, two) = (session_of(&w, &[&a], 9), session_of(&w, &[&a], 1));
        let pair = Pair::of_sides((&one.0, &one.0.variant_a), (&two.0, &two.0.variant_a));
        assert_ne!(pair.a.label, pair.b.label);
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name("A/B: 50% \"x\"."), "A_B_ 50_ _x_");
    }
}
