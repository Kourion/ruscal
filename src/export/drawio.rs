//! Scene → draw.io XML (`<mxfile>`).
//!
//! Every node becomes a rounded rectangle with the node's title and
//! subtitle; every strand of an edge becomes an orthogonal connector
//! (`edgeStyle=orthogonalEdgeStyle`) attached to fixed points on the two
//! boxes. draw.io stores a hand-shaped orthogonal connector as one waypoint
//! per inner segment; the routes are written the same way, so the connectors
//! keep their shape and stay orthogonal when boxes are moved in draw.io.
//! Tags are child cells of their box (they move with it); the corner panels
//! are plain boxes behind the others.

use std::fmt::Write;

use super::{HEADER, canvas_size, xml_escape};
use crate::palette;
use crate::scene::{Node, Panel, Scene};

const MONOSPACE: &str = "Courier New";

pub fn mxfile(scene: &Scene) -> String {
    let [width, height] = canvas_size(scene);
    let mut cells = String::new();
    title_cell(&mut cells, scene, width);
    for (i, panel) in scene.panels.iter().enumerate() {
        panel_cell(&mut cells, i, panel);
    }
    for (i, node) in scene.nodes.iter().enumerate() {
        node_cell(&mut cells, i, node, scene.tag_row);
    }
    for (i, edge) in scene.edges.iter().enumerate() {
        let (source, target) = (&scene.nodes[edge.from], &scene.nodes[edge.to]);
        let label = if edge.total() > 1 {
            edge.total().to_string()
        } else {
            String::new()
        };
        for (k, strand) in edge.strands.iter().enumerate() {
            let look = palette::edge(strand.style);
            let route: Vec<[f32; 2]> = strand
                .points
                .iter()
                .map(|p| [p[0], p[1] + HEADER])
                .collect();
            if route.len() < 2 {
                continue;
            }
            let (exit_x, exit_y) = anchor(source, route[0]);
            let (entry_x, entry_y) = anchor(target, route[route.len() - 1]);
            let mut style = format!(
                "edgeStyle=orthogonalEdgeStyle;rounded=0;orthogonalLoop=1;html=1;endArrow=block;endFill=1;endSize=5;\
                 strokeColor={};strokeWidth={};fontColor={};fontSize=10;labelBackgroundColor={};\
                 exitX={exit_x};exitY={exit_y};exitDx=0;exitDy=0;exitPerimeter=0;\
                 entryX={entry_x};entryY={entry_y};entryDx=0;entryDy=0;entryPerimeter=0;",
                look.color.hex(),
                look.width,
                palette::TEXT.hex(),
                palette::PANEL.hex(),
            );
            if let Some((dash, gap)) = look.dash {
                let _ = write!(style, "dashed=1;dashPattern={dash} {gap};");
            }
            let value = if k == 0 { label.as_str() } else { "" };
            // The count label goes where the layout placed it.
            let placement = edge
                .label
                .filter(|_| !value.is_empty())
                .map(|[x, y]| label_geometry(&route, [x, y + HEADER]));
            let _ = write!(
                cells,
                r#"<mxCell id="e{i}s{k}" value="{}" style="{}" edge="1" parent="1" source="n{}" target="n{}"><mxGeometry x="{}" relative="1" as="geometry">"#,
                xml_escape(value),
                xml_escape(&style),
                edge.from,
                edge.to,
                placement.map_or(0.0, |(along, _)| (along * 10000.0).round() / 10000.0),
            );
            let hints = segment_hints(&route);
            if !hints.is_empty() {
                cells.push_str(r#"<Array as="points">"#);
                for [x, y] in hints {
                    let _ = write!(cells, r#"<mxPoint x="{}" y="{}"/>"#, round(x), round(y));
                }
                cells.push_str("</Array>");
            }
            if let Some((_, [dx, dy])) = placement
                && (dx.abs() > 0.05 || dy.abs() > 0.05)
            {
                let _ = write!(
                    cells,
                    r#"<mxPoint x="{}" y="{}" as="offset"/>"#,
                    round(dx),
                    round(dy)
                );
            }
            cells.push_str("</mxGeometry></mxCell>");
        }
    }
    format!(
        r#"<mxfile host="callscope" agent="callscope {version}" type="device"><diagram id="callscope" name="{name}"><mxGraphModel dx="0" dy="0" grid="1" gridSize="10" guides="1" tooltips="1" connect="1" arrows="1" fold="1" page="0" pageScale="1" pageWidth="{w}" pageHeight="{h}" math="0" shadow="0" background="{bg}"><root><mxCell id="0"/><mxCell id="1" parent="0"/>{cells}</root></mxGraphModel></diagram></mxfile>"#,
        version = env!("CARGO_PKG_VERSION"),
        name = xml_escape(&scene.title),
        w = round(width),
        h = round(height),
        bg = palette::CANVAS.hex(),
    )
}

fn title_cell(cells: &mut String, scene: &Scene, width: f32) {
    let html = format!(
        r#"<b>{}</b><br><font style="font-size: 11px;" color="{}">{}</font>"#,
        html_escape(&scene.title),
        palette::TEXT_DIM.hex(),
        html_escape(&scene.description)
    );
    let style = format!(
        "text;html=1;align=left;verticalAlign=top;whiteSpace=wrap;fontSize=16;fontColor={};",
        palette::ORANGE.hex()
    );
    let _ = write!(
        cells,
        r#"<mxCell id="title" value="{}" style="{}" vertex="1" parent="1"><mxGeometry x="24" y="10" width="{}" height="48" as="geometry"/></mxCell>"#,
        xml_escape(&html),
        xml_escape(&style),
        round(width - 48.0)
    );
}

fn panel_cell(cells: &mut String, index: usize, panel: &Panel) {
    let (fill, border, title) = palette::PANEL_FRAME;
    let style = format!(
        "rounded=1;arcSize=4;absoluteArcSize=1;html=1;fillColor={};strokeColor={};fontColor={};\
         fontSize=10;align=left;verticalAlign=top;spacingLeft=12;spacingTop=2;",
        fill.hex(),
        border.hex(),
        title.hex()
    );
    let [l, t, r, b] = panel.rect;
    let _ = write!(
        cells,
        r#"<mxCell id="p{index}" value="{}" style="{}" vertex="1" parent="1"><mxGeometry x="{}" y="{}" width="{}" height="{}" as="geometry"/></mxCell>"#,
        xml_escape(&html_escape(&panel.title.to_uppercase())),
        xml_escape(&style),
        round(l),
        round(t + HEADER),
        round(r - l),
        round(b - t)
    );
}

fn node_cell(cells: &mut String, index: usize, node: &Node, tag_row: f32) {
    let look = palette::node(node.role);
    let mut subtitle = node.subtitle.clone();
    if let Some(badge) = &node.badge {
        subtitle.push_str(" · ");
        subtitle.push_str(badge);
    }
    let html = format!(
        r#"{}<br><font style="font-size: 10px;" color="{}">{}</font>"#,
        html_escape(&node.title),
        look.subtitle.hex(),
        html_escape(&subtitle)
    );
    let mut style = format!(
        "rounded=1;arcSize={};whiteSpace=wrap;html=1;fillColor={};strokeColor={};strokeWidth={};fontColor={};\
         fontFamily={MONOSPACE};fontSize=12;align=left;verticalAlign=middle;spacingLeft=12;spacingRight=6;",
        if look.pill { 50 } else { 12 },
        look.fill.hex(),
        look.border.hex(),
        look.border_width,
        look.title.hex(),
    );
    if look.dashed {
        style.push_str("dashed=1;dashPattern=5 3;");
    }
    if node.tag_row(tag_row) > 0.0 {
        let _ = write!(style, "spacingBottom={};", round(tag_row));
    }
    let [w, h] = node.size;
    let _ = write!(
        cells,
        r#"<mxCell id="n{index}" value="{}" style="{}" vertex="1" parent="1"><mxGeometry x="{}" y="{}" width="{}" height="{}" as="geometry"/></mxCell>"#,
        xml_escape(&html),
        xml_escape(&style),
        round(node.center[0] - w / 2.0),
        round(node.center[1] - h / 2.0 + HEADER),
        round(w),
        round(h)
    );
    // Tags: children of the box, so they move with it.
    let (left, top) = (node.center[0] - w / 2.0, node.center[1] - h / 2.0);
    for (k, tag) in node.tags.iter().enumerate() {
        let (fill, border, text) = palette::tag(tag.kind);
        let style = format!(
            "rounded=1;arcSize=20;html=1;fillColor={};strokeColor={};fontColor={};fontFamily={MONOSPACE};\
             fontSize=9;align=center;verticalAlign=middle;spacing=0;whiteSpace=nowrap;",
            fill.hex(),
            border.hex(),
            text.hex()
        );
        let [l, t, r, b] = tag.rect;
        let _ = write!(
            cells,
            r#"<mxCell id="n{index}t{k}" value="{}" style="{}" vertex="1" parent="n{index}"><mxGeometry x="{}" y="{}" width="{}" height="{}" as="geometry"/></mxCell>"#,
            xml_escape(&html_escape(&tag.label)),
            xml_escape(&style),
            round(l - left),
            round(t - top),
            round(r - l),
            round(b - t)
        );
    }
}

/// Where `point` (export coordinates) sits on `node`, as fractions of its
/// width and height.
fn anchor(node: &Node, point: [f32; 2]) -> (f32, f32) {
    let [w, h] = node.size;
    let left = node.center[0] - w / 2.0;
    let top = node.center[1] - h / 2.0 + HEADER;
    let fraction = |v: f32, start: f32, length: f32| {
        (((v - start) / length).clamp(0.0, 1.0) * 1000.0).round() / 1000.0
    };
    (fraction(point[0], left, w), fraction(point[1], top, h))
}

/// One waypoint per inner segment (its midpoint): draw.io's representation
/// of an orthogonal connector's shape.
fn segment_hints(route: &[[f32; 2]]) -> Vec<[f32; 2]> {
    if route.len() < 4 {
        // Straight, or a single bend: the end anchors already fix the shape;
        // for one bend the corner itself is the hint.
        return if route.len() == 3 {
            vec![route[1]]
        } else {
            Vec::new()
        };
    }
    route[1..route.len() - 1]
        .windows(2)
        .map(|w| [(w[0][0] + w[1][0]) / 2.0, (w[0][1] + w[1][1]) / 2.0])
        .collect()
}

/// Where point `at` lies along `route`, as draw.io's relative edge-label
/// position (-1 at the source, 0 halfway, 1 at the target) plus the offset
/// from that spot on the line to `at`.
fn label_geometry(route: &[[f32; 2]], at: [f32; 2]) -> (f32, [f32; 2]) {
    let lengths: Vec<f32> = route
        .windows(2)
        .map(|w| (w[1][0] - w[0][0]).abs() + (w[1][1] - w[0][1]).abs())
        .collect();
    let total: f32 = lengths.iter().sum();
    if total <= 0.0 {
        return (0.0, [0.0, 0.0]);
    }
    // (distance from `at`, length walked, nearest point)
    let mut nearest = (f32::INFINITY, 0.0, at);
    let mut walked = 0.0;
    for (w, &length) in route.windows(2).zip(&lengths) {
        let (a, b) = (w[0], w[1]);
        let t = if length > 0.0 {
            (((at[0] - a[0]) * (b[0] - a[0]) + (at[1] - a[1]) * (b[1] - a[1])) / (length * length))
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let distance = (at[0] - p[0]).hypot(at[1] - p[1]);
        if distance < nearest.0 {
            nearest = (distance, walked + t * length, p);
        }
        walked += length;
    }
    (
        2.0 * nearest.1 / total - 1.0,
        [at[0] - nearest.2[0], at[1] - nearest.2[1]],
    )
}

/// Escapes text for the HTML labels draw.io renders.
fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn round(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_geometry_measures_along_the_route() {
        let route = [[0.0, 0.0], [0.0, 100.0], [100.0, 100.0]];
        let (along, offset) = label_geometry(&route, [50.0, 101.5]);
        assert!((along - 0.5).abs() < 1e-4, "{along}");
        assert!(
            (offset[0]).abs() < 1e-4 && (offset[1] - 1.5).abs() < 1e-4,
            "{offset:?}"
        );
        assert_eq!(label_geometry(&route, [0.0, 0.0]).0, -1.0);
    }

    #[test]
    fn hints_sit_on_inner_segments() {
        let route = [[0.0, 0.0], [0.0, 10.0], [20.0, 10.0], [20.0, 30.0]];
        assert_eq!(segment_hints(&route), vec![[10.0, 10.0]]);
        let route = [
            [0.0, 0.0],
            [0.0, 10.0],
            [20.0, 10.0],
            [20.0, 30.0],
            [40.0, 30.0],
            [40.0, 50.0],
        ];
        assert_eq!(
            segment_hints(&route),
            vec![[10.0, 10.0], [20.0, 20.0], [30.0, 30.0]]
        );
    }
}
