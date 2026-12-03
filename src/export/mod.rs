//! Exports a laid-out scene as a draw.io diagram.
//!
//! Both formats are ordinary image files that also carry the diagram:
//! - `.drawio.svg`: an SVG drawing of the graph; the draw.io XML sits in the
//!   root element's `content` attribute.
//! - `.drawio.png`: a PNG rendering; the draw.io XML sits in a `tEXt` chunk
//!   named `mxfile`.
//!
//! Any image viewer shows the picture; draw.io (desktop or diagrams.net)
//! opens either file as an editable diagram with one shape per box and one
//! orthogonal connector per edge strand.
//!
//! Module group:
//! - `drawio` scene → draw.io XML (`mxfile`)
//! - `svg`    scene → SVG drawing in the app's colours
//! - `png`    SVG → PNG, with the XML embedded
//!
//! Shared geometry: exports put a header (title and description) above the
//! graph, so scene coordinates are shifted down by [`HEADER`].

mod drawio;
mod png;
mod svg;

use std::path::Path;

use crate::scene::{ExportFormat, Scene};

/// Height of the title band above the graph.
const HEADER: f32 = 64.0;

/// Writes `scene` to `path` in `format`.
pub fn write(scene: &Scene, path: &Path, format: ExportFormat) -> Result<(), String> {
    let diagram = drawio::mxfile(scene);
    let bytes = match format {
        ExportFormat::DrawioSvg => svg::render(scene, Some(&diagram)).into_bytes(),
        ExportFormat::DrawioPng => png::encode(&svg::render(scene, None), &diagram)?,
    };
    std::fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// A file name for the scene, e.g. `callscope-module-core.drawio.svg`.
pub fn file_name(scene: &Scene, format: ExportFormat) -> String {
    let mut slug = String::from("callscope");
    for crumb in &scene.crumbs {
        slug.push('-');
        let mut last_dash = false;
        for c in crumb.label.to_lowercase().chars() {
            if c.is_ascii_alphanumeric() {
                slug.push(c);
                last_dash = false;
            } else if !last_dash {
                slug.push('-');
                last_dash = true;
            }
        }
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    format!("{slug}.{}", format.extension())
}

/// Escapes text for XML attributes and content.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' => out.push_str("&#10;"),
            c => out.push(c),
        }
    }
    out
}

/// Cuts `text` to `max` characters, ending with an ellipsis if cut.
fn elide(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Total size of an exported drawing.
fn canvas_size(scene: &Scene) -> [f32; 2] {
    [
        scene.size[0].max(560.0).ceil(),
        (scene.size[1] + HEADER).ceil(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Crumb;

    #[test]
    fn names_follow_the_breadcrumbs() {
        let scene = Scene {
            crumbs: vec![
                Crumb {
                    label: "Modules".into(),
                    target: Default::default(),
                },
                Crumb {
                    label: "rules".into(),
                    target: Default::default(),
                },
                Crumb {
                    label: "RuleEngine::evaluate".into(),
                    target: Default::default(),
                },
            ],
            ..Scene::default()
        };
        assert_eq!(
            file_name(&scene, ExportFormat::DrawioPng),
            "callscope-modules-rules-ruleengine-evaluate.drawio.png"
        );
    }

    #[test]
    fn escapes_and_elides() {
        assert_eq!(xml_escape("a<b & \"c\""), "a&lt;b &amp; &quot;c&quot;");
        assert_eq!(elide("abcdef", 4), "abc…");
        assert_eq!(elide("abc", 4), "abc");
    }
}
