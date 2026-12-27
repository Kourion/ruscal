//! The palette in egui terms: colours as `Color32`, node and edge looks, and
//! egui's base style. All colour choices live in `crate::palette`; this
//! module only converts them for the window.

use eframe::egui::{self, Color32, CornerRadius, Stroke, Visuals};

use crate::palette::{self, Rgb};
use crate::scene::{EdgeStyle, NodeRole, TagKind};

const fn color(c: Rgb) -> Color32 {
    Color32::from_rgb(c.0, c.1, c.2)
}

pub const ORANGE: Color32 = color(palette::ORANGE);
pub const ORANGE_SOFT: Color32 = color(palette::ORANGE_SOFT);
pub const ORANGE_DEEP: Color32 = color(palette::ORANGE_DEEP);
pub const AMBER: Color32 = color(palette::AMBER);
pub const CANVAS: Color32 = color(palette::CANVAS);
pub const GRID: Color32 = color(palette::GRID);
pub const PANEL: Color32 = color(palette::PANEL);
pub const PANEL_RAISED: Color32 = color(palette::PANEL_RAISED);
pub const LINE: Color32 = color(palette::LINE);
pub const TEXT: Color32 = color(palette::TEXT);
pub const TEXT_DIM: Color32 = color(palette::TEXT_DIM);
pub const TEXT_FAINT: Color32 = color(palette::TEXT_FAINT);
pub const ERROR: Color32 = color(palette::ERROR);
pub const CYCLE: Color32 = color(palette::CYCLE);

/// How a node is drawn.
#[derive(Debug, Clone, Copy)]
pub struct NodeLook {
    pub fill: Color32,
    pub border: Color32,
    pub border_width: f32,
    pub dashed: bool,
    pub accent: Option<Color32>,
    pub title: Color32,
    pub subtitle: Color32,
    pub pill: bool,
}

/// How an edge strand is drawn.
#[derive(Debug, Clone, Copy)]
pub struct EdgeLook {
    pub color: Color32,
    pub width: f32,
    /// (dash, gap) lengths in screen pixels; `None` for solid.
    pub dash: Option<(f32, f32)>,
}

pub fn node(role: NodeRole) -> NodeLook {
    let look = palette::node(role);
    NodeLook {
        fill: color(look.fill),
        border: color(look.border),
        border_width: look.border_width,
        dashed: look.dashed,
        accent: look.accent.map(color),
        title: color(look.title),
        subtitle: color(look.subtitle),
        pill: look.pill,
    }
}

pub fn edge(style: EdgeStyle) -> EdgeLook {
    let look = palette::edge(style);
    EdgeLook {
        color: color(look.color),
        width: look.width,
        dash: look.dash,
    }
}

pub fn role_label(role: NodeRole) -> &'static str {
    palette::role_label(role)
}

/// (fill, border, text) of a tag.
pub fn tag(kind: TagKind, include_only: bool) -> (Color32, Color32, Color32) {
    let (fill, border, text) = palette::tag(kind, include_only);
    (color(fill), color(border), color(text))
}

/// (circle, letter) of the "i" on an include-only tag.
pub fn include_mark() -> (Color32, Color32) {
    let (circle, letter) = palette::INCLUDE_MARK;
    (color(circle), color(letter))
}

/// (fill, border, title) of a corner panel.
pub fn panel_frame() -> (Color32, Color32, Color32) {
    let (fill, border, title) = palette::PANEL_FRAME;
    (color(fill), color(border), color(title))
}

/// Configures egui's fonts and widgets to match the palette.
pub fn apply(ctx: &egui::Context) {
    // The proportional font lacks arrows and geometric shapes; fall back to
    // the monospace font, which has them.
    let mut fonts = egui::FontDefinitions::default();
    if let Some(mono) = fonts
        .families
        .get(&egui::FontFamily::Monospace)
        .and_then(|f| f.first().cloned())
    {
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .push(mono);
    }
    ctx.set_fonts(fonts);

    let mut visuals = Visuals::dark();
    visuals.panel_fill = PANEL;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = CANVAS;
    visuals.faint_bg_color = PANEL_RAISED;
    visuals.hyperlink_color = ORANGE_SOFT;
    visuals.selection.bg_fill = ORANGE_DEEP;
    visuals.selection.stroke = Stroke::new(1.0, ORANGE);
    visuals.window_stroke = Stroke::new(1.0, LINE);
    visuals.override_text_color = Some(TEXT);
    let radius = CornerRadius::same(4);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.inactive.weak_bg_fill = PANEL_RAISED;
    visuals.widgets.inactive.bg_fill = PANEL_RAISED;
    visuals.widgets.inactive.corner_radius = radius;
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x3a, 0x32, 0x2b);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ORANGE_DEEP);
    visuals.widgets.hovered.corner_radius = radius;
    visuals.widgets.active.weak_bg_fill = ORANGE_DEEP;
    visuals.widgets.active.corner_radius = radius;
    ctx.set_visuals(visuals);
}
