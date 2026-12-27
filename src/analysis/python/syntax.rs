//! Helpers over tree-sitter nodes and over how Python names are spelt. They
//! know nothing of the analysis.

use super::*;

pub(super) fn named<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    // Compared by id: reading each child's kind as text costs more.
    static COMMENT: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    let comment = *COMMENT.get_or_init(|| {
        tree_sitter::Language::from(tree_sitter_python::LANGUAGE).id_for_node_kind("comment", true)
    });
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|c| c.kind_id() != comment)
        .collect()
}

pub(super) fn fields<'t>(node: Node<'t>, name: &str) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children_by_field_name(name, &mut cursor).collect()
}

pub(super) fn field<'t>(node: Node<'t>, name: &str) -> Option<Node<'t>> {
    node.child_by_field_name(name)
}

pub(super) fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn last_segment(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

pub(super) fn is_dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

impl Func<'_> {
    /// The name the function is defined with.
    pub(super) fn name_only(&self) -> String {
        last_segment(&self.qualified).to_string()
    }
}
