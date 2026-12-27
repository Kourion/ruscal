//! Scene → SVG drawing in the app's colours.
//!
//! The drawing mirrors the canvas: rounded boxes with an accent bar, title
//! in monospace, subtitle and badge; each edge strand as an orthogonal
//! polyline with its dash pattern, an arrowhead and a call-count label.
//! If `embedded` is given it is stored in the root element's `content`
//! attribute, which is where draw.io looks for the diagram in `.drawio.svg`
//! files.

use std::fmt::Write;

use super::page::{HEADER, canvas_size, elide, xml_escape};
use crate::palette;
use crate::scene::{Edge, Node, Panel, Scene, Tag};

const MONOSPACE: &str = "Hack, 'DejaVu Sans Mono', 'Courier New', monospace";
const SANS: &str = "Ubuntu, 'Ubuntu Light', 'DejaVu Sans', Arial, sans-serif";
/// Advance of one monospace character at the title size.
const TITLE_SIZE: f32 = 12.5;
const TITLE_ADVANCE: f32 = TITLE_SIZE * 0.61;
const SUBTITLE_SIZE: f32 = 10.5;
const SUBTITLE_ADVANCE: f32 = SUBTITLE_SIZE * 0.56;

pub fn render(scene: &Scene, embedded: Option<&str>) -> String {
    let [width, height] = canvas_size(scene);
    let mut svg = String::new();
    let _ = write!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" version="1.1" width="{width}" height="{height}" viewBox="0 0 {width} {height}""#
    );
    if let Some(content) = embedded {
        let _ = write!(svg, r#" content="{}""#, xml_escape(content));
    }
    let _ = write!(
        svg,
        r#" style="background-color: {}">"#,
        palette::CANVAS.hex()
    );
    let _ = write!(
        svg,
        r#"<rect x="0" y="0" width="{width}" height="{height}" fill="{}"/>"#,
        palette::CANVAS.hex()
    );
    let _ = write!(
        svg,
        r#"<text x="24" y="32" font-family="{SANS}" font-size="18" font-weight="bold" fill="{}">{}</text>"#,
        palette::ORANGE.hex(),
        xml_escape(&scene.title)
    );
    let description = elide(&scene.description, ((width - 48.0) / 6.2) as usize);
    let _ = write!(
        svg,
        r#"<text x="24" y="52" font-family="{SANS}" font-size="11" fill="{}">{}</text>"#,
        palette::TEXT_DIM.hex(),
        xml_escape(&description)
    );
    let _ = write!(svg, r#"<g transform="translate(0 {HEADER})">"#);
    for panel in &scene.panels {
        panel_shapes(&mut svg, panel);
    }
    for edge in &scene.edges {
        edge_shapes(&mut svg, edge);
    }
    for node in &scene.nodes {
        node_shapes(&mut svg, node, scene.tag_row);
    }
    svg.push_str("</g></svg>");
    svg
}

fn points(route: &[[f32; 2]]) -> String {
    route
        .iter()
        .map(|p| format!("{:.1},{:.1}", p[0], p[1]))
        .collect::<Vec<_>>()
        .join(" ")
}

fn edge_shapes(svg: &mut String, edge: &Edge) {
    let mut arrow = palette::TEXT_DIM;
    for (k, strand) in edge.strands.iter().enumerate() {
        let look = palette::edge(strand.style);
        if k == 0 {
            arrow = look.color;
        }
        let dash = look
            .dash
            .map(|(d, g)| format!(r#" stroke-dasharray="{d} {g}""#))
            .unwrap_or_default();
        let _ = write!(
            svg,
            r#"<polyline points="{}" fill="none" stroke="{}" stroke-width="{}"{dash} stroke-linejoin="miter"/>"#,
            points(&strand.points),
            look.color.hex(),
            look.width
        );
    }
    let route = &edge.points;
    if route.len() >= 2 {
        let (tip, before) = (route[route.len() - 1], route[route.len() - 2]);
        let (dx, dy) = (tip[0] - before[0], tip[1] - before[1]);
        let length = (dx * dx + dy * dy).sqrt();
        if length > 0.0 {
            let (ux, uy) = (dx / length, dy / length);
            let (size, half) = (7.5, 4.0);
            let base = [tip[0] - ux * size, tip[1] - uy * size];
            let _ = write!(
                svg,
                r#"<polygon points="{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}" fill="{}"/>"#,
                tip[0],
                tip[1],
                base[0] - uy * half,
                base[1] + ux * half,
                base[0] + uy * half,
                base[1] - ux * half,
                arrow.hex()
            );
        }
    }
    if let Some([x, y]) = edge.label {
        let text = edge.total().to_string();
        let width = text.len() as f32 * 6.2 + 10.0;
        let _ = write!(
            svg,
            r#"<rect x="{:.1}" y="{:.1}" width="{width:.1}" height="14" rx="7" fill="{}" stroke="{}"/><text x="{x:.1}" y="{:.1}" font-family="{MONOSPACE}" font-size="10" text-anchor="middle" fill="{}">{text}</text>"#,
            x - width / 2.0,
            y - 7.0,
            palette::PANEL.hex(),
            arrow.hex(),
            y + 3.5,
            palette::TEXT.hex()
        );
    }
}

fn panel_shapes(svg: &mut String, panel: &Panel) {
    let (fill, border, title) = palette::PANEL_FRAME;
    let [l, t, r, b] = panel.rect;
    let _ = write!(
        svg,
        r#"<rect x="{l:.1}" y="{t:.1}" width="{:.1}" height="{:.1}" rx="8" fill="{}" stroke="{}" stroke-width="1"/><text x="{:.1}" y="{:.1}" font-family="{SANS}" font-size="10" letter-spacing="0.6" fill="{}">{}</text>"#,
        r - l,
        b - t,
        fill.hex(),
        border.hex(),
        l + 14.0,
        t + 18.0,
        title.hex(),
        xml_escape(&panel.title.to_uppercase())
    );
}

fn tag_shapes(svg: &mut String, tag: &Tag) {
    let (fill, border, text) = palette::tag(tag.kind, tag.include_only);
    let [l, t, r, b] = tag.rect;
    let _ = write!(
        svg,
        r#"<rect x="{l:.1}" y="{t:.1}" width="{:.1}" height="{:.1}" rx="3" fill="{}" stroke="{}" stroke-width="1"><title>{}</title></rect><text x="{:.1}" y="{:.1}" font-family="{MONOSPACE}" font-size="9" text-anchor="middle" fill="{}">{}</text>"#,
        r - l,
        b - t,
        fill.hex(),
        border.hex(),
        xml_escape(&tag.tooltip),
        tag.label_center()[0],
        b - 4.5,
        text.hex(),
        xml_escape(&tag.label)
    );
    if let Some(([x, y], radius)) = tag.mark() {
        let (circle, letter) = palette::INCLUDE_MARK;
        let _ = write!(
            svg,
            r#"<circle cx="{x:.1}" cy="{y:.1}" r="{radius:.1}" fill="{}"/><text x="{x:.1}" y="{:.1}" font-family="{SANS}" font-size="7.5" font-weight="bold" text-anchor="middle" fill="{}">i</text>"#,
            circle.hex(),
            y + 2.6,
            letter.hex()
        );
    }
}

fn node_shapes(svg: &mut String, node: &Node, tag_row: f32) {
    let look = palette::node(node.role);
    let [w, h] = node.size;
    let (x, y) = (node.center[0] - w / 2.0, node.center[1] - h / 2.0);
    let radius = if look.pill { h / 2.0 } else { 6.0 };
    let dash = if look.dashed {
        r#" stroke-dasharray="5 3""#
    } else {
        ""
    };
    let _ = write!(
        svg,
        r#"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" rx="{radius:.1}" fill="{}" stroke="{}" stroke-width="{}"{dash}/>"#,
        look.fill.hex(),
        look.border.hex(),
        look.border_width
    );
    if let Some(accent) = look.accent {
        let _ = write!(
            svg,
            r#"<rect x="{:.1}" y="{:.1}" width="4" height="{:.1}" rx="1.5" fill="{}"/>"#,
            x + 0.8,
            y + 0.8,
            h - 1.6,
            accent.hex()
        );
    }
    // Text is centred in the part of the box above the tags.
    let middle = node.center[1] - node.tag_row(tag_row) / 2.0;
    for tag in &node.tags {
        tag_shapes(svg, tag);
    }
    let text_width = w - 24.0;
    let title = elide(&node.title, (text_width / TITLE_ADVANCE) as usize);
    let subtitle = elide(&node.subtitle, (text_width / SUBTITLE_ADVANCE) as usize);
    let _ = write!(
        svg,
        r#"<text x="{:.1}" y="{:.1}" font-family="{MONOSPACE}" font-size="{TITLE_SIZE}" fill="{}">{}</text>"#,
        x + 12.0,
        middle - 2.0,
        look.title.hex(),
        xml_escape(&title)
    );
    let _ = write!(
        svg,
        r#"<text x="{:.1}" y="{:.1}" font-family="{SANS}" font-size="{SUBTITLE_SIZE}" fill="{}">{}</text>"#,
        x + 12.0,
        middle + 13.0,
        look.subtitle.hex(),
        xml_escape(&subtitle)
    );
    if let Some(badge) = &node.badge {
        let width = badge.chars().count() as f32 * 5.4 + 10.0;
        let (bx, by) = (x + w - width - 6.0, y - 7.0);
        let _ = write!(
            svg,
            r#"<rect x="{bx:.1}" y="{by:.1}" width="{width:.1}" height="13" rx="6" fill="{}"/><text x="{:.1}" y="{:.1}" font-family="{SANS}" font-size="9.5" text-anchor="middle" fill="{}">{}</text>"#,
            palette::ORANGE.hex(),
            bx + width / 2.0,
            by + 9.5,
            palette::CANVAS.hex(),
            xml_escape(badge)
        );
    }
}
