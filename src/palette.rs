//! The colour scheme, independent of any renderer: graphite greys with
//! safety orange.
//!
//! Orange marks what matters: public interfaces, calls through pointers,
//! selection. Grey carries structure: internal code, direct calls, chrome.
//! The window (`ui`) and the exporters (`export`) both draw from here, so an
//! exported diagram looks like the app.

use crate::scene::{EdgeStyle, NodeRole, TagKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// `#rrggbb`.
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

pub const ORANGE: Rgb = Rgb(0xff, 0x8a, 0x1f);
pub const ORANGE_SOFT: Rgb = Rgb(0xff, 0xb3, 0x6b);
pub const ORANGE_DEEP: Rgb = Rgb(0xb8, 0x5a, 0x12);
pub const AMBER: Rgb = Rgb(0xe3, 0xb2, 0x4a);
pub const AMBER_DIM: Rgb = Rgb(0x8a, 0x6e, 0x34);

pub const CANVAS: Rgb = Rgb(0x1a, 0x1a, 0x1d);
pub const GRID: Rgb = Rgb(0x2c, 0x2c, 0x31);
pub const PANEL: Rgb = Rgb(0x22, 0x22, 0x26);
pub const PANEL_RAISED: Rgb = Rgb(0x2a, 0x2a, 0x2f);
pub const LINE: Rgb = Rgb(0x3a, 0x3a, 0x41);

pub const TEXT: Rgb = Rgb(0xdd, 0xdd, 0xe0);
pub const TEXT_DIM: Rgb = Rgb(0x96, 0x96, 0x9e);
pub const TEXT_FAINT: Rgb = Rgb(0x66, 0x66, 0x6e);
pub const ERROR: Rgb = Rgb(0xff, 0x6b, 0x5a);
/// Marks the circular dependency chosen in its window.
pub const CYCLE: Rgb = Rgb(0xf0, 0x6e, 0xc8);

/// How a node is drawn.
#[derive(Debug, Clone, Copy)]
pub struct NodeLook {
    pub fill: Rgb,
    pub border: Rgb,
    pub border_width: f32,
    pub dashed: bool,
    /// Colour of the accent bar on the leading side, if any.
    pub accent: Option<Rgb>,
    pub title: Rgb,
    pub subtitle: Rgb,
    /// Fully rounded ends (slots).
    pub pill: bool,
}

/// How one strand of an edge is drawn.
#[derive(Debug, Clone, Copy)]
pub struct EdgeLook {
    pub color: Rgb,
    pub width: f32,
    /// (dash, gap) lengths; `None` for solid.
    pub dash: Option<(f32, f32)>,
}

pub fn node(role: NodeRole) -> NodeLook {
    let base = NodeLook {
        fill: PANEL_RAISED,
        border: Rgb(0x55, 0x55, 0x5d),
        border_width: 1.2,
        dashed: false,
        accent: None,
        title: TEXT,
        subtitle: TEXT_DIM,
        pill: false,
    };
    match role {
        NodeRole::Module => NodeLook {
            fill: Rgb(0x29, 0x26, 0x24),
            border: ORANGE_DEEP,
            border_width: 1.5,
            accent: Some(ORANGE),
            ..base
        },
        NodeRole::Interface => NodeLook {
            fill: Rgb(0x34, 0x29, 0x1f),
            border: ORANGE,
            border_width: 1.6,
            accent: Some(ORANGE),
            title: Rgb(0xff, 0xe2, 0xc4),
            ..base
        },
        NodeRole::Internal => NodeLook {
            fill: Rgb(0x27, 0x27, 0x2b),
            ..base
        },
        NodeRole::External => NodeLook {
            fill: Rgb(0x1f, 0x1f, 0x22),
            border: Rgb(0x5c, 0x5c, 0x64),
            dashed: true,
            title: TEXT_DIM,
            subtitle: ORANGE_SOFT,
            ..base
        },
        NodeRole::Caller => NodeLook {
            fill: Rgb(0x2e, 0x2e, 0x34),
            border: Rgb(0x70, 0x70, 0x78),
            accent: Some(TEXT_DIM),
            ..base
        },
        NodeRole::Source => NodeLook {
            fill: Rgb(0x2b, 0x27, 0x22),
            border: ORANGE_SOFT,
            accent: Some(ORANGE_SOFT),
            ..base
        },
        NodeRole::Slot => NodeLook {
            fill: Rgb(0x25, 0x25, 0x29),
            border: AMBER,
            border_width: 1.1,
            pill: true,
            ..base
        },
        NodeRole::CallSite => NodeLook {
            fill: Rgb(0x38, 0x27, 0x18),
            border: ORANGE,
            border_width: 2.0,
            accent: Some(ORANGE),
            title: Rgb(0xff, 0xd9, 0xb3),
            ..base
        },
        NodeRole::Utility => NodeLook {
            fill: Rgb(0x26, 0x24, 0x22),
            border: AMBER_DIM,
            border_width: 1.2,
            accent: Some(AMBER),
            title: AMBER,
            ..base
        },
        NodeRole::Library => NodeLook {
            fill: Rgb(0x20, 0x20, 0x23),
            border: Rgb(0x4a, 0x4a, 0x52),
            border_width: 1.0,
            dashed: true,
            title: TEXT_DIM,
            subtitle: TEXT_FAINT,
            ..base
        },
    }
}

/// How a tag is drawn: (fill, border, text). A library tag that stands only
/// for `#include`s is fainter.
pub fn tag(kind: TagKind, include_only: bool) -> (Rgb, Rgb, Rgb) {
    match (kind, include_only) {
        (TagKind::Utility, _) => (Rgb(0x3a, 0x30, 0x1c), AMBER_DIM, AMBER),
        (TagKind::Library, false) => (Rgb(0x2a, 0x2a, 0x30), Rgb(0x50, 0x50, 0x58), TEXT_DIM),
        (TagKind::Library, true) => (Rgb(0x23, 0x23, 0x27), Rgb(0x46, 0x46, 0x4e), TEXT_FAINT),
    }
}

/// The "i" on an include-only tag: (circle, letter).
pub const INCLUDE_MARK: (Rgb, Rgb) = (TEXT_DIM, CANVAS);

/// The frame of a panel in the corner: (fill, border, title).
pub const PANEL_FRAME: (Rgb, Rgb, Rgb) = (Rgb(0x1e, 0x1e, 0x21), LINE, TEXT_FAINT);

pub fn edge(style: EdgeStyle) -> EdgeLook {
    match style {
        EdgeStyle::Direct => EdgeLook {
            color: Rgb(0x86, 0x86, 0x8f),
            width: 1.4,
            dash: None,
        },
        EdgeStyle::Virtual => EdgeLook {
            color: AMBER,
            width: 1.5,
            dash: Some((2.5, 3.0)),
        },
        EdgeStyle::Pointer => EdgeLook {
            color: ORANGE,
            width: 1.8,
            dash: Some((8.0, 4.0)),
        },
        EdgeStyle::Callable => EdgeLook {
            color: ORANGE_SOFT,
            width: 1.6,
            dash: Some((4.0, 3.5)),
        },
        EdgeStyle::Dependent => EdgeLook {
            color: TEXT_DIM,
            width: 1.2,
            dash: Some((1.5, 3.5)),
        },
        EdgeStyle::ByName => EdgeLook {
            color: TEXT_DIM,
            width: 1.3,
            dash: Some((7.0, 3.0)),
        },
        EdgeStyle::Defines => EdgeLook {
            color: TEXT_FAINT,
            width: 1.0,
            dash: Some((1.5, 4.0)),
        },
        EdgeStyle::Overrides => EdgeLook {
            color: AMBER_DIM,
            width: 1.0,
            dash: Some((6.0, 3.0)),
        },
        EdgeStyle::Flow => EdgeLook {
            color: ORANGE_SOFT,
            width: 1.5,
            dash: None,
        },
    }
}

pub fn role_label(role: NodeRole) -> &'static str {
    match role {
        NodeRole::Module => "module",
        NodeRole::Interface => "public interface function",
        NodeRole::Internal => "internal function",
        NodeRole::External => "function in another module",
        NodeRole::Caller => "module calling in",
        NodeRole::Source => "function whose address is taken",
        NodeRole::Slot => "variable / field / parameter",
        NodeRole::CallSite => "indirect call site",
        NodeRole::Utility => "utility module: callers carry its tag",
        NodeRole::Library => "library: users carry its tag",
    }
}
