//! Draws a scene's graph and turns mouse input into intents.
//!
//! - drag to pan, mouse wheel (or pinch) to zoom around the pointer
//! - click selects a node or edge, double-click opens a node's view,
//!   double-click on empty space fits the graph to the window
//! - hovering a node highlights its edges and shows its full name
//!
//! The canvas owns only the camera; selection lives in the app.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui,
    Vec2,
    text::{LayoutJob, TextWrapping},
};

use super::cycles::Highlight;
use super::intent::{Intent, Selection};
use super::theme;
use crate::scene::{Edge, Node, Scene, ViewRequest};

const MIN_ZOOM: f32 = 0.08;
const MAX_ZOOM: f32 = 2.5;
/// Below this zoom, node text is not drawn.
const TEXT_ZOOM: f32 = 0.3;
/// The pointer must rest this long before a tooltip appears.
const TOOLTIP_DELAY: f32 = 0.6;

pub struct Canvas {
    /// Screen offset of the scene origin from the canvas' top-left.
    offset: Vec2,
    zoom: f32,
    fit_pending: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Node(usize),
    Edge(usize),
}

impl Canvas {
    pub fn new() -> Self {
        Canvas {
            offset: Vec2::ZERO,
            zoom: 1.0,
            fit_pending: true,
        }
    }

    /// Fit the next frame to the whole graph.
    pub fn request_fit(&mut self) {
        self.fit_pending = true;
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        scene: &Scene,
        selection: Option<&Selection>,
        highlight: Option<&Highlight>,
    ) -> Vec<Intent> {
        let mut intents = Vec::new();
        let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let rect = response.rect;
        painter.rect_filled(rect, CornerRadius::ZERO, theme::CANVAS);

        if self.fit_pending && rect.width() > 10.0 && !scene.nodes.is_empty() {
            self.fit(rect, scene);
            self.fit_pending = false;
        }
        self.handle_camera(ui, &response, rect);
        self.draw_grid(&painter, rect);
        self.draw_panels(&painter, rect, scene);

        if scene.nodes.is_empty() {
            let text = if scene.status.busy {
                "Analysing…"
            } else {
                scene.description.as_str()
            };
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(16.0),
                theme::TEXT_DIM,
            );
            return intents;
        }

        let pointer = response.hover_pos();
        let hit = pointer.and_then(|p| self.hit_test(scene, rect, p));
        let selected = selection.and_then(|s| match s {
            Selection::Node(key) => scene
                .nodes
                .iter()
                .position(|n| &n.key == key)
                .map(Hit::Node),
            Selection::Edge(key) => scene
                .edges
                .iter()
                .position(|e| &e.key == key)
                .map(Hit::Edge),
        });
        // A hovered or selected node lights up its own edges and dims the rest.
        let spotlight = match (hit, selected) {
            (Some(Hit::Node(n)), _) | (_, Some(Hit::Node(n))) => Some(n),
            _ => None,
        };

        // A loop chosen in the cycles window dims what is not part of it,
        // unless a node is in the spotlight.
        let in_loop = highlight.filter(|_| spotlight.is_none());
        for (i, edge) in scene.edges.iter().enumerate() {
            let lit = spotlight.is_some_and(|n| edge.from == n || edge.to == n)
                || hit == Some(Hit::Edge(i))
                || selected == Some(Hit::Edge(i));
            let dimmed =
                (spotlight.is_some() && !lit) || in_loop.is_some_and(|h| !h.edges.contains_key(&i));
            self.draw_edge(&painter, rect, edge, lit, dimmed);
            if let Some(&hidden) = highlight.and_then(|h| h.edges.get(&i)) {
                self.draw_loop_edge(&painter, rect, edge, hidden);
            }
        }
        for (i, node) in scene.nodes.iter().enumerate() {
            let dimmed = spotlight.is_some_and(|n| {
                n != i
                    && !scene
                        .edges
                        .iter()
                        .any(|e| (e.from == n && e.to == i) || (e.to == n && e.from == i))
            }) || in_loop.is_some_and(|h| !h.nodes.contains(&i));
            if highlight.is_some_and(|h| h.nodes.contains(&i)) {
                let r = self.node_rect(rect, node);
                painter.rect_stroke(
                    r.expand(5.0),
                    CornerRadius::same((8.0 * self.zoom).clamp(2.0, 255.0) as u8),
                    Stroke::new(2.5, theme::CYCLE),
                    StrokeKind::Outside,
                );
            }
            self.draw_node(
                &painter,
                rect,
                node,
                scene.tag_row,
                hit == Some(Hit::Node(i)),
                selected == Some(Hit::Node(i)),
                dimmed,
            );
        }

        if let (Some(pointer), Some(hit)) = (pointer, hit) {
            let resting = ui.input(|i| i.pointer.time_since_last_movement());
            if resting >= TOOLTIP_DELAY {
                self.draw_tooltip(&painter, rect, pointer, scene, hit);
            } else {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f32(
                        TOOLTIP_DELAY - resting,
                    ));
            }
        }

        if response.double_clicked() {
            match hit {
                Some(Hit::Node(n)) => {
                    if let Some(open) = &scene.nodes[n].open {
                        intents.push(Intent::Navigate(open.clone()));
                    }
                }
                Some(Hit::Edge(_)) => {}
                None => intents.push(Intent::Fit),
            }
        } else if response.clicked() {
            intents.push(Intent::Select(hit.map(|h| match h {
                Hit::Node(n) => Selection::Node(scene.nodes[n].key.clone()),
                Hit::Edge(e) => Selection::Edge(scene.edges[e].key.clone()),
            })));
        }
        if hit.is_some_and(|h| matches!(h, Hit::Node(n) if scene.nodes[n].open.is_some())) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        intents
    }

    // ----- camera ------------------------------------------------------------------

    fn fit(&mut self, rect: Rect, scene: &Scene) {
        let [width, height] = scene.size;
        let zoom = (rect.width() / width.max(1.0))
            .min(rect.height() / height.max(1.0))
            .clamp(MIN_ZOOM, 1.2);
        self.zoom = zoom;
        self.offset = (rect.size() - Vec2::new(width, height) * zoom) / 2.0;
    }

    fn handle_camera(&mut self, ui: &Ui, response: &egui::Response, rect: Rect) {
        if response.dragged() {
            self.offset += response.drag_delta();
        }
        if !response.hovered() {
            return;
        }
        let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
        let factor = pinch * (scroll.y * 0.0018).exp();
        self.offset.x += scroll.x;
        if (factor - 1.0).abs() > f32::EPSILON
            && let Some(pointer) = response.hover_pos()
        {
            let new_zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
            let anchor = pointer - rect.min - self.offset;
            self.offset += anchor - anchor * (new_zoom / self.zoom);
            self.zoom = new_zoom;
        }
    }

    fn to_screen(&self, rect: Rect, p: [f32; 2]) -> Pos2 {
        rect.min + self.offset + Vec2::new(p[0], p[1]) * self.zoom
    }

    fn node_rect(&self, rect: Rect, node: &Node) -> Rect {
        Rect::from_center_size(
            self.to_screen(rect, node.center),
            Vec2::new(node.size[0], node.size[1]) * self.zoom,
        )
    }

    // ----- hit testing ---------------------------------------------------------------

    fn hit_test(&self, scene: &Scene, rect: Rect, pointer: Pos2) -> Option<Hit> {
        if !rect.contains(pointer) {
            return None;
        }
        if let Some(n) = scene
            .nodes
            .iter()
            .rposition(|n| self.node_rect(rect, n).contains(pointer))
        {
            return Some(Hit::Node(n));
        }
        let mut best: Option<(f32, usize)> = None;
        for (i, edge) in scene.edges.iter().enumerate() {
            let points = self.edge_path(rect, edge);
            for pair in points.windows(2) {
                let d = distance_to_segment(pointer, pair[0], pair[1]);
                if d < 6.0 && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, i));
                }
            }
        }
        best.map(|(_, i)| Hit::Edge(i))
    }

    // ----- drawing ------------------------------------------------------------------------

    fn draw_grid(&self, painter: &egui::Painter, rect: Rect) {
        let step = 32.0 * self.zoom;
        if step < 9.0 {
            return;
        }
        let origin = rect.min + self.offset;
        let start_x = origin.x + ((rect.left() - origin.x) / step).ceil() * step;
        let start_y = origin.y + ((rect.top() - origin.y) / step).ceil() * step;
        let mut y = start_y;
        while y < rect.bottom() {
            let mut x = start_x;
            while x < rect.right() {
                painter.circle_filled(Pos2::new(x, y), 1.0, theme::GRID);
                x += step;
            }
            y += step;
        }
    }

    /// The edge's centre route in screen space.
    fn edge_path(&self, rect: Rect, edge: &Edge) -> Vec<Pos2> {
        edge.points
            .iter()
            .map(|&p| self.to_screen(rect, p))
            .collect()
    }

    fn draw_edge(&self, painter: &egui::Painter, rect: Rect, edge: &Edge, lit: bool, dimmed: bool) {
        let path = self.edge_path(rect, edge);
        if path.len() < 2 {
            return;
        }
        let mut arrow_color = theme::TEXT_DIM;
        for (k, strand) in edge.strands.iter().enumerate() {
            let look = theme::edge(strand.style);
            let strand_path: Vec<Pos2> = strand
                .points
                .iter()
                .map(|&p| self.to_screen(rect, p))
                .collect();
            let mut color = if lit {
                brighten(look.color)
            } else {
                look.color
            };
            if dimmed {
                color = color.gamma_multiply(0.22);
            }
            if k == 0 {
                arrow_color = color;
            }
            let width = look.width * if lit { 1.6 } else { 1.0 }
                + (strand.count as f32).ln().max(0.0) * 0.5;
            let stroke = Stroke::new(width, color);
            match look.dash {
                None => {
                    painter.add(Shape::line(strand_path, stroke));
                }
                Some((dash, gap)) => {
                    painter.extend(Shape::dashed_line(&strand_path, stroke, dash, gap));
                }
            }
        }
        let tip = path[path.len() - 1];
        let before = path[path.len() - 2];
        let direction = (tip - before).normalized();
        if direction.is_finite() {
            let size = 7.5;
            let side = Vec2::new(-direction.y, direction.x) * size * 0.55;
            let base = tip - direction * size;
            painter.add(Shape::convex_polygon(
                vec![tip, base + side, base - side],
                arrow_color,
                Stroke::NONE,
            ));
        }
        let total = edge.total();
        if let Some(at) = edge.label
            && self.zoom > 0.45
            && !dimmed
        {
            // Where the layout put it: on the edge, clear of boxes and labels.
            let middle = self.to_screen(rect, at);
            let text = format!("{total}");
            let galley = painter.layout_no_wrap(text, FontId::monospace(10.0), theme::TEXT);
            let pill = Rect::from_center_size(middle, galley.size() + Vec2::new(8.0, 2.0));
            painter.rect_filled(pill, CornerRadius::same(7), theme::PANEL);
            painter.rect_stroke(
                pill,
                CornerRadius::same(7),
                Stroke::new(1.0, arrow_color),
                StrokeKind::Inside,
            );
            painter.galley(pill.center() - galley.size() / 2.0, galley, theme::TEXT);
        }
    }

    /// Traces an arrow of the loop chosen in the cycles window, dashed when
    /// only tricks make it.
    fn draw_loop_edge(&self, painter: &egui::Painter, rect: Rect, edge: &Edge, hidden: bool) {
        let path = self.edge_path(rect, edge);
        let stroke = Stroke::new(2.5, theme::CYCLE.gamma_multiply(0.85));
        if hidden {
            painter.extend(Shape::dashed_line(&path, stroke, 7.0, 5.0));
        } else {
            painter.add(Shape::line(path, stroke));
        }
    }

    /// The framed groups in the corner (utility modules, libraries).
    fn draw_panels(&self, painter: &egui::Painter, rect: Rect, scene: &Scene) {
        let (fill, border, title) = theme::panel_frame();
        for panel in &scene.panels {
            let [l, t, r, b] = panel.rect;
            let frame =
                Rect::from_min_max(self.to_screen(rect, [l, t]), self.to_screen(rect, [r, b]));
            if !frame.intersects(rect) {
                continue;
            }
            let corner = CornerRadius::same((8.0 * self.zoom).clamp(0.0, 255.0) as u8);
            painter.rect_filled(frame, corner, fill);
            painter.rect_stroke(frame, corner, Stroke::new(1.0, border), StrokeKind::Inside);
            if self.zoom >= TEXT_ZOOM {
                painter.text(
                    frame.left_top() + Vec2::new(14.0, 9.0) * self.zoom,
                    Align2::LEFT_TOP,
                    panel.title.to_uppercase(),
                    FontId::proportional(10.0 * self.zoom),
                    title,
                );
            }
        }
    }

    fn draw_tags(&self, painter: &egui::Painter, rect: Rect, node: &Node, dimmed: bool) {
        for tag in &node.tags {
            let [l, t, r, b] = tag.rect;
            let pill =
                Rect::from_min_max(self.to_screen(rect, [l, t]), self.to_screen(rect, [r, b]));
            let (fill, border, text) = theme::tag(tag.kind, tag.include_only);
            let fade = |c: Color32| if dimmed { c.gamma_multiply(0.35) } else { c };
            let corner = CornerRadius::same((3.0 * self.zoom).clamp(0.0, 255.0) as u8);
            painter.rect_filled(pill, corner, fade(fill));
            painter.rect_stroke(
                pill,
                corner,
                Stroke::new(1.0, fade(border)),
                StrokeKind::Inside,
            );
            painter.text(
                self.to_screen(rect, tag.label_center()),
                Align2::CENTER_CENTER,
                &tag.label,
                FontId::monospace(9.0 * self.zoom),
                fade(text),
            );
            if let Some((center, radius)) = tag.mark() {
                let (circle, letter) = theme::include_mark();
                let center = self.to_screen(rect, center);
                painter.circle_filled(center, radius * self.zoom, fade(circle));
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    "i",
                    FontId::proportional(7.5 * self.zoom),
                    fade(letter),
                );
            }
        }
    }

    /// The tag under the pointer, if any.
    fn tag_at<'s>(
        &self,
        rect: Rect,
        node: &'s Node,
        pointer: Pos2,
    ) -> Option<&'s crate::scene::Tag> {
        node.tags.iter().find(|tag| {
            let [l, t, r, b] = tag.rect;
            Rect::from_min_max(self.to_screen(rect, [l, t]), self.to_screen(rect, [r, b]))
                .contains(pointer)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_node(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        node: &Node,
        tag_row: f32,
        hovered: bool,
        selected: bool,
        dimmed: bool,
    ) {
        let look = theme::node(node.role);
        let r = self.node_rect(rect, node);
        if !r.intersects(rect) {
            return;
        }
        let fade = |c: Color32| if dimmed { c.gamma_multiply(0.35) } else { c };
        let radius = if look.pill {
            r.height() / 2.0
        } else {
            6.0 * self.zoom
        };
        let corner = CornerRadius::same(radius.round().clamp(0.0, 255.0) as u8);
        if selected {
            painter.rect_stroke(
                r.expand(4.0),
                corner,
                Stroke::new(2.0, theme::ORANGE.gamma_multiply(0.6)),
                StrokeKind::Outside,
            );
        }
        painter.rect_filled(r, corner, fade(look.fill));
        let border = if hovered || selected {
            brighten(look.border)
        } else {
            look.border
        };
        let stroke = Stroke::new(
            look.border_width * if hovered { 1.4 } else { 1.0 },
            fade(border),
        );
        if look.dashed {
            let outline = vec![
                r.left_top(),
                r.right_top(),
                r.right_bottom(),
                r.left_bottom(),
                r.left_top(),
            ];
            painter.extend(Shape::dashed_line(&outline, stroke, 5.0, 3.0));
        } else {
            painter.rect_stroke(r, corner, stroke, StrokeKind::Inside);
        }
        if let Some(accent) = look.accent {
            let bar = Rect::from_min_max(
                r.left_top(),
                Pos2::new(r.left() + 4.0 * self.zoom.max(0.5), r.bottom()),
            );
            let bar_corner = CornerRadius {
                nw: corner.nw,
                sw: corner.sw,
                ne: 0,
                se: 0,
            };
            painter.rect_filled(bar, bar_corner, fade(accent));
        }
        if self.zoom < TEXT_ZOOM {
            return;
        }
        let pad = 12.0 * self.zoom;
        let width = (r.width() - 2.0 * pad).max(10.0);
        let title = elided(
            painter,
            &node.title,
            FontId::monospace(13.0 * self.zoom),
            fade(look.title),
            width,
        );
        let subtitle = elided(
            painter,
            &node.subtitle,
            FontId::proportional(11.0 * self.zoom),
            fade(look.subtitle),
            width,
        );
        let text_height = title.size().y + subtitle.size().y + 2.0 * self.zoom;
        // Centred in the part of the box above the tags.
        let text_bottom = r.bottom() - node.tag_row(tag_row) * self.zoom;
        let top = (r.top() + text_bottom) / 2.0 - text_height / 2.0;
        self.draw_tags(painter, rect, node, dimmed);
        painter.galley(Pos2::new(r.left() + pad, top), title.clone(), look.title);
        painter.galley(
            Pos2::new(r.left() + pad, top + title.size().y + 2.0 * self.zoom),
            subtitle,
            look.subtitle,
        );
        if let Some(badge) = &node.badge {
            let galley = painter.layout_no_wrap(
                badge.clone(),
                FontId::proportional(9.5 * self.zoom),
                theme::CANVAS,
            );
            let size = galley.size() + Vec2::new(8.0, 2.0) * self.zoom;
            let pill = Rect::from_min_size(
                Pos2::new(r.right() - size.x - 6.0 * self.zoom, r.top() - size.y / 2.0),
                size,
            );
            painter.rect_filled(pill, CornerRadius::same(6), fade(theme::ORANGE));
            painter.galley(pill.center() - galley.size() / 2.0, galley, theme::CANVAS);
        }
    }

    fn draw_tooltip(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        pointer: Pos2,
        scene: &Scene,
        hit: Hit,
    ) {
        let lines: Vec<String> = match hit {
            Hit::Node(n) if self.tag_at(rect, &scene.nodes[n], pointer).is_some() => {
                let tag = self
                    .tag_at(rect, &scene.nodes[n], pointer)
                    .expect("checked");
                match tag.tooltip.split_once(": ") {
                    Some((what, list)) => std::iter::once(what.to_string())
                        .chain(list.split(", ").map(|f| format!("  {f}")))
                        .collect(),
                    None => vec![tag.tooltip.clone()],
                }
            }
            Hit::Node(n) => {
                let node = &scene.nodes[n];
                let mut lines = vec![
                    node.title.clone(),
                    node.subtitle.clone(),
                    theme::role_label(node.role).to_string(),
                ];
                if node.open.is_some() {
                    lines.push(open_hint(node.open.as_ref()).to_string());
                }
                lines
            }
            Hit::Edge(e) => {
                let edge = &scene.edges[e];
                let mut lines = vec![format!(
                    "{} → {}",
                    scene.nodes[edge.from].title, scene.nodes[edge.to].title
                )];
                lines.extend(
                    edge.strands
                        .iter()
                        .map(|s| format!("{} × {}", s.count, s.style.label())),
                );
                lines
            }
        };
        let font = FontId::proportional(12.0);
        let galleys: Vec<_> = lines
            .into_iter()
            .enumerate()
            .map(|(i, line)| {
                let color = if i == 0 { theme::TEXT } else { theme::TEXT_DIM };
                painter.layout_no_wrap(line, font.clone(), color)
            })
            .collect();
        let width = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max) + 16.0;
        let height = galleys.iter().map(|g| g.size().y + 2.0).sum::<f32>() + 10.0;
        let mut origin = pointer + Vec2::new(16.0, 18.0);
        if origin.x + width > rect.right() {
            origin.x = pointer.x - width - 12.0;
        }
        if origin.y + height > rect.bottom() {
            origin.y = pointer.y - height - 12.0;
        }
        let frame = Rect::from_min_size(origin, Vec2::new(width, height));
        painter.rect_filled(frame, CornerRadius::same(5), theme::PANEL);
        painter.rect_stroke(
            frame,
            CornerRadius::same(5),
            Stroke::new(1.0, theme::ORANGE_DEEP),
            StrokeKind::Inside,
        );
        let mut y = frame.top() + 5.0;
        for galley in galleys {
            let h = galley.size().y;
            painter.galley(Pos2::new(frame.left() + 8.0, y), galley, theme::TEXT);
            y += h + 2.0;
        }
    }
}

fn open_hint(open: Option<&ViewRequest>) -> &'static str {
    match open {
        Some(ViewRequest::Module { focus: Some(_), .. }) => "double-click: follow this function",
        Some(ViewRequest::Module { focus: None, .. }) => "double-click: open module",
        Some(ViewRequest::Pointers { .. }) => "double-click: trace what reaches this call",
        _ => "",
    }
}

/// Single-line text cut to `width` with an ellipsis.
fn elided(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = TextWrapping {
        max_width: width,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    painter.layout_job(job)
}

fn brighten(color: Color32) -> Color32 {
    let lift = |c: u8| c.saturating_add(((255 - c as u16) / 3) as u8);
    Color32::from_rgb(lift(color.r()), lift(color.g()), lift(color.b()))
}

fn distance_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let length = ab.length_sq();
    if length < f32::EPSILON {
        return (p - a).length();
    }
    let t = ((p - a).dot(ab) / length).clamp(0.0, 1.0);
    (p - (a + ab * t)).length()
}
