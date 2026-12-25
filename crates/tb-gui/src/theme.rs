//! Colours, fonts and the few building blocks every screen is made of.

use std::sync::Arc;

use eframe::egui::{
    self, Align, Button, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily,
    FontId, Frame, Id, Label, Layout, Margin, Rect, Response, RichText, Sense, Stroke, TextStyle,
    Ui, UiBuilder, pos2, vec2,
};
use tb_collect::checks::Level;
use tb_core::Slot;

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const A: Color32 = rgb(0x00a862);
pub const B: Color32 = rgb(0x3d6bff);
pub const A_TINT: Color32 = rgb(0x4fe0a0);
pub const B_TINT: Color32 = rgb(0x9db4ff);
const A_FILL: Color32 = rgb(0x14312b);
const B_FILL: Color32 = rgb(0x1e2b4a);
pub const BODY: Color32 = rgb(0x14181d);
pub const DEEP: Color32 = rgb(0x0e1115);
pub const SIDEBAR: Color32 = rgb(0x101418);
pub const CARD: Color32 = rgb(0x1a1f25);
pub const LINE: Color32 = rgb(0x262d35);
pub const ACTIVE: Color32 = rgb(0x1e2a24);
pub const TEXT: Color32 = rgb(0xdfe6e2);
pub const MUTED: Color32 = rgb(0x8c98a3);
pub const NEUTRAL: Color32 = rgb(0x9aa6b1);
pub const MARKER: Color32 = rgb(0xffb84d);
pub const GOOD: Color32 = A_TINT;
pub const BAD: Color32 = rgb(0xff8a76);
pub const WARN: Color32 = rgb(0xffcf8a);
const BAD_DOT: Color32 = rgb(0xe0533d);
const WARN_DOT: Color32 = rgb(0xc9a227);
const PILL: Color32 = rgb(0x232b33);
pub const PILL_TEXT: Color32 = rgb(0xb7c2cc);
const GREY_BUTTON: Color32 = rgb(0x262e36);
const GREY_BUTTON_TEXT: Color32 = rgb(0xcfd8df);
const MARKER_BUTTON: Color32 = rgb(0xc98a1e);

pub fn slot_color(slot: Slot) -> Color32 {
    match slot {
        Slot::A => A,
        Slot::B => B,
    }
}

pub fn slot_tint(slot: Slot) -> Color32 {
    match slot {
        Slot::A => A_TINT,
        Slot::B => B_TINT,
    }
}

/// egui has no bold text of its own, so a second font is registered under this name.
fn bold_family() -> FontFamily {
    FontFamily::Name("bold".into())
}

/// The system's own interface font where there is a known one, because it is the most readable.
fn system_fonts() -> Option<(Vec<u8>, Vec<u8>)> {
    let windows = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let pairs = [
        (
            format!(r"{windows}\Fonts\segoeui.ttf"),
            format!(r"{windows}\Fonts\seguisb.ttf"),
        ),
        (
            "/usr/share/fonts/noto/NotoSans-Regular.ttf".into(),
            "/usr/share/fonts/noto/NotoSans-SemiBold.ttf".into(),
        ),
        (
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf".into(),
            "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf".into(),
        ),
        (
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".into(),
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf".into(),
        ),
        (
            "/usr/share/fonts/TTF/DejaVuSans.ttf".into(),
            "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf".into(),
        ),
    ];
    pairs
        .iter()
        .find_map(|(regular, bold)| Some((std::fs::read(regular).ok()?, std::fs::read(bold).ok()?)))
}

pub fn install(ctx: &Context) {
    install_with(ctx, system_fonts());
}

/// With only the fonts built into the app, which look the same on every machine.
pub fn install_bundled(ctx: &Context) {
    install_with(ctx, None);
}

fn install_with(ctx: &Context, own: Option<(Vec<u8>, Vec<u8>)>) {
    let mut fonts = FontDefinitions::default();
    let fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut bold = fallback.clone();
    if let Some((regular, semibold)) = own {
        for (name, data) in [("ui", regular), ("ui-bold", semibold)] {
            fonts
                .font_data
                .insert(name.into(), Arc::new(FontData::from_owned(data)));
        }
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "ui".into());
        bold.insert(0, "ui-bold".into());
    }
    fonts.families.insert(bold_family(), bold);
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, 11.5),
            (TextStyle::Body, 13.5),
            (TextStyle::Button, 13.5),
            (TextStyle::Heading, 18.0),
        ]
        .into_iter()
        .map(|(text, size)| (text, FontId::proportional(size)))
        .chain([(TextStyle::Monospace, FontId::monospace(12.0))])
        .collect();
        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(12.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        style.interaction.selectable_labels = false;
        style.animation_time = 0.0;

        let v = &mut style.visuals;
        v.override_text_color = None;
        v.panel_fill = BODY;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, rgb(0x39434d));
        v.extreme_bg_color = DEEP;
        v.faint_bg_color = rgb(0x1d2329);
        v.selection.bg_fill = rgb(0x1f5a43);
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.hyperlink_color = B_TINT;
        v.warn_fg_color = WARN;
        v.error_fg_color = BAD;
        let round = CornerRadius::same(6);
        let border = Stroke::new(1.0, rgb(0x333c46));
        let w = &mut v.widgets;
        for state in [
            &mut w.noninteractive,
            &mut w.inactive,
            &mut w.hovered,
            &mut w.active,
            &mut w.open,
        ] {
            state.corner_radius = round;
            state.expansion = 0.0;
        }
        w.noninteractive.fg_stroke.color = TEXT;
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        w.inactive.fg_stroke.color = TEXT;
        w.inactive.bg_stroke = border;
        w.inactive.weak_bg_fill = GREY_BUTTON;
        w.inactive.bg_fill = DEEP;
        w.hovered.weak_bg_fill = rgb(0x303a44);
        w.hovered.bg_stroke = Stroke::new(1.0, rgb(0x55626e));
        w.active.weak_bg_fill = rgb(0x3a4550);
        w.open.weak_bg_fill = GREY_BUTTON;
    });
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).color(MUTED)
}

pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).color(MUTED).size(12.0)
}

pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text)
        .font(FontId::new(size, bold_family()))
        .color(Color32::WHITE)
}

pub fn title(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.add(Label::new(bold(text, 18.0)).truncate())
}

/// Wraps onto as many lines as it needs, also inside a horizontal layout.
pub fn paragraph(ui: &mut Ui, text: impl Into<egui::WidgetText>) -> Response {
    ui.add(Label::new(text).wrap())
}

/// A warning triangle and the text. Drawn, because few fonts have the sign.
pub fn warning(ui: &mut Ui, text: impl Into<String>) {
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(14.0, 17.0), Sense::hover());
        let rect = rect.shrink2(vec2(0.5, 2.5));
        let stroke = Stroke::new(1.3, WARN);
        let (top, middle) = (rect.center_top(), rect.center());
        ui.painter().add(eframe::egui::Shape::closed_line(
            vec![top, rect.right_bottom(), rect.left_bottom()],
            stroke,
        ));
        ui.painter()
            .vline(middle.x, middle.y - 1.5..=middle.y + 2.0, stroke);
        ui.painter()
            .circle_filled(pos2(middle.x, rect.bottom() - 2.2), 0.8, WARN);
        paragraph(ui, RichText::new(text).color(WARN).size(12.5));
    });
}

/// One line that ends in "…" when there is no room; hovering shows all of it.
pub fn line(ui: &mut Ui, text: impl Into<egui::WidgetText>) -> Response {
    ui.add(Label::new(text).truncate())
}

pub fn card<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    card_with(ui, LINE, contents)
}

fn card_with<R>(ui: &mut Ui, border: Color32, contents: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(8)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            contents(ui)
        })
        .inner
}

/// Cards next to each other, all as tall as the tallest. `weights` share out the width.
pub fn cards(
    ui: &mut Ui,
    name: &str,
    weights: &[f32],
    border: impl Fn(usize) -> Color32,
    mut contents: impl FnMut(usize, &mut Ui),
) {
    let id = ui.scope_id().with(name);
    let known: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
    let mut tallest = 0.0_f32;
    split(ui, name, weights, |i, ui| {
        card_with(ui, border(i), |ui| {
            contents(i, ui);
            let height = ui.min_rect().height();
            tallest = tallest.max(height);
            let bottom = ui.min_rect().top() + known.max(height);
            ui.expand_to_include_y(bottom);
        });
    });
    if (tallest - known).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, tallest));
        ui.ctx().request_discard("equal card heights");
    }
}

/// Columns whose widths follow `weights`. Takes the height of the tallest.
pub fn split(ui: &mut Ui, name: &str, weights: &[f32], mut contents: impl FnMut(usize, &mut Ui)) {
    const GAP: f32 = 12.0;
    let total: f32 = weights.iter().sum();
    let room = ui.available_width() - GAP * (weights.len() - 1) as f32;
    let start = ui.cursor().min;
    let (mut x, mut bottom) = (start.x, start.y);
    for (i, weight) in weights.iter().enumerate() {
        let width = room * weight / total;
        let rect = Rect::from_min_size(
            pos2(x, start.y),
            vec2(width, ui.available_height().max(0.0)),
        );
        let mut child = ui.new_child(
            UiBuilder::new()
                .id_salt((name, i))
                .max_rect(rect)
                .layout(Layout::top_down(Align::Min)),
        );
        contents(i, &mut child);
        bottom = bottom.max(child.min_rect().bottom());
        x += width + GAP;
    }
    ui.allocate_space(vec2(ui.available_width(), bottom - start.y));
}

pub enum Pill {
    Plain,
    Side(Slot),
    Good,
    Warn,
}

pub fn pill(ui: &mut Ui, text: impl Into<String>, kind: Pill) -> Response {
    let (fill, color) = match kind {
        Pill::Plain => (PILL, PILL_TEXT),
        Pill::Side(Slot::A) => (A_FILL, A_TINT),
        Pill::Side(Slot::B) => (B_FILL, B_TINT),
        Pill::Good => (A_FILL, GOOD),
        Pill::Warn => (rgb(0x3a2623), BAD),
    };
    let text = text.into();
    let room = (ui.available_width() - 16.0).max(12.0);
    let galley = egui::WidgetText::from(RichText::new(&text).size(12.0)).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        room,
        TextStyle::Small,
    );
    let size = vec2(galley.size().x + 16.0, 20.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &text));
    ui.painter().rect_filled(rect, 10, fill);
    let at = pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0);
    let cut = galley.elided;
    ui.painter().galley(at, galley, color);
    if cut {
        response.on_hover_text(text)
    } else {
        response
    }
}

pub fn primary(text: &str) -> Button<'_> {
    Button::new(bold(text, 13.5))
        .fill(A)
        .stroke(Stroke::NONE)
        .min_size(vec2(0.0, 30.0))
}

pub fn secondary(text: &str) -> Button<'_> {
    Button::new(bold(text, 13.5).color(GREY_BUTTON_TEXT))
        .fill(GREY_BUTTON)
        .stroke(Stroke::NONE)
        .min_size(vec2(0.0, 30.0))
}

pub fn danger(text: &str) -> Button<'_> {
    secondary(text).fill(rgb(0x7a2e24))
}

pub fn marker_button(text: &str) -> Button<'_> {
    secondary(text).fill(MARKER_BUTTON)
}

/// Text that acts as a button, for table rows.
pub fn link(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        Button::new(RichText::new(text).color(MUTED).size(12.5))
            .frame(false)
            .min_size(vec2(0.0, 20.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// "Label ........ value", with a thin line below.
pub fn field(ui: &mut Ui, label: &str, value: impl Into<RichText>) {
    field_row(ui, label, |ui| {
        line(ui, value.into());
    });
}

pub fn field_row(ui: &mut Ui, label: &str, value: impl FnOnce(&mut Ui)) {
    let response = ui
        .horizontal(|ui| {
            ui.set_min_height(27.0);
            ui.label(muted(label));
            ui.with_layout(Layout::right_to_left(Align::Center), value);
        })
        .response;
    underline(ui, response.rect);
}

fn underline(ui: &Ui, rect: Rect) {
    ui.painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, LINE));
}

/// A row filled from the right, so whatever comes last gets the space that is left.
pub fn from_right<R>(ui: &mut Ui, height: f32, contents: impl FnOnce(&mut Ui) -> R) -> R {
    let size = vec2(ui.available_width(), height);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), contents)
        .inner
}

pub fn level_dot(ui: &mut Ui, level: Level) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    let color = match level {
        Level::Ok => A,
        Level::Warn => WARN_DOT,
        Level::Bad => BAD_DOT,
    };
    ui.painter().rect_filled(rect, 3, color);
}

/// A plain table. A width under 10 is a share of the free space; anything else is in points.
pub struct Table {
    id: Id,
    widths: Vec<f32>,
    row: usize,
}

impl Table {
    const GAP: f32 = 12.0;

    pub fn new(ui: &Ui, name: &str, widths: &[f32]) -> Self {
        let fixed: f32 = widths.iter().filter(|w| **w >= 10.0).sum();
        let shares: f32 = widths.iter().filter(|w| **w < 10.0).sum();
        let gaps = Self::GAP * (widths.len() - 1) as f32;
        let free = (ui.available_width() - fixed - gaps).max(0.0);
        Self {
            id: ui.scope_id().with(name),
            widths: widths
                .iter()
                .map(|w| if *w < 10.0 { free * w / shares } else { *w })
                .collect(),
            row: 0,
        }
    }

    pub fn header(&mut self, ui: &mut Ui, names: &[&str]) {
        self.row(ui, |i, ui| {
            line(ui, muted(names[i]).size(12.5));
        });
    }

    /// Cells are one line high.
    pub fn row(&mut self, ui: &mut Ui, cell: impl FnMut(usize, &mut Ui)) -> Rect {
        self.add(ui, 29.0, Layout::left_to_right(Align::Center), cell)
    }

    /// Cells may wrap, and the row grows with them.
    pub fn tall_row(&mut self, ui: &mut Ui, cell: impl FnMut(usize, &mut Ui)) -> Rect {
        ui.add_space(4.0);
        self.add(ui, 0.0, Layout::top_down(Align::Min), cell)
    }

    fn add(
        &mut self,
        ui: &mut Ui,
        height: f32,
        layout: Layout,
        mut cell: impl FnMut(usize, &mut Ui),
    ) -> Rect {
        let spacing = std::mem::take(&mut ui.spacing_mut().item_spacing.y);
        let start = ui.cursor().min;
        let (mut x, mut bottom) = (start.x, start.y + height);
        for (i, width) in self.widths.iter().enumerate() {
            let rect = Rect::from_min_size(pos2(x, start.y), vec2(*width, height));
            let mut child = ui.new_child(
                UiBuilder::new()
                    .id_salt((self.id, self.row, i))
                    .max_rect(rect)
                    .layout(layout),
            );
            cell(i, &mut child);
            bottom = bottom.max(child.min_rect().bottom() + if height == 0.0 { 4.0 } else { 0.0 });
            x += width + Self::GAP;
        }
        self.row += 1;
        let width = x - Self::GAP - start.x;
        let (_, rect) = ui.allocate_space(vec2(width, bottom - start.y));
        underline(ui, rect);
        ui.spacing_mut().item_spacing.y = spacing;
        rect
    }
}
