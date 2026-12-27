//! What the draw.io XML and the SVG drawing share.
//!
//! Exports put a header (title and description) above the graph, so scene
//! coordinates are shifted down by [`HEADER`].

use crate::scene::Scene;

/// Height of the title band above the graph.
pub(super) const HEADER: f32 = 64.0;

/// Escapes text for XML attributes and content.
pub(super) fn xml_escape(text: &str) -> String {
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
pub(super) fn elide(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Total size of an exported drawing.
pub(super) fn canvas_size(scene: &Scene) -> [f32; 2] {
    [
        scene.size[0].max(560.0).ceil(),
        (scene.size[1] + HEADER).ceil(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_elides() {
        assert_eq!(xml_escape("a<b & \"c\""), "a&lt;b &amp; &quot;c&quot;");
        assert_eq!(elide("abcdef", 4), "abc…");
        assert_eq!(elide("abc", 4), "abc");
    }
}
