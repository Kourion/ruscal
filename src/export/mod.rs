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
//! - `page`   what both drawings share: the canvas size, the header band
//!   above the graph, and escaping and shortening text

mod drawio;
mod page;
mod png;
mod svg;

use std::path::Path;

use crate::scene::{ExportFormat, Scene};

/// Writes `scene` to `path` in `format`.
pub fn write(scene: &Scene, path: &Path, format: ExportFormat) -> Result<(), String> {
    let diagram = drawio::mxfile(scene);
    let bytes = match format {
        ExportFormat::DrawioSvg => svg::render(scene, Some(&diagram)).into_bytes(),
        ExportFormat::DrawioPng => png::encode(&svg::render(scene, None), &diagram)?,
    };
    std::fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// A file name for the scene, e.g. `ruscal-module-core.drawio.svg`.
pub fn file_name(scene: &Scene, format: ExportFormat) -> String {
    let mut slug = String::from("ruscal");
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
            "ruscal-modules-rules-ruleengine-evaluate.drawio.png"
        );
    }
}
