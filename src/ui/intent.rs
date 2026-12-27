//! What the parts of the UI ask the app to do. The panels and the canvas
//! return intents instead of changing state themselves; `ui::App` applies
//! them in one place.

use crate::scene::{ExportFormat, LibraryTags, SourceRef, ViewRequest};

/// The selected node or edge, by its stable key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    Node(String),
    Edge(String),
}

#[derive(Debug, Clone)]
pub enum Intent {
    Navigate(ViewRequest),
    Back,
    Select(Option<Selection>),
    OpenSource(SourceRef),
    Copy(String),
    Fit,
    Export(ExportFormat),
    /// Treat this module as a utility (tags instead of arrows), or stop.
    ToggleUtility(String),
    SetLibraries(LibraryTags),
    /// Show or hide the functions with no arrow in a module's view.
    ToggleUnconnected,
}
