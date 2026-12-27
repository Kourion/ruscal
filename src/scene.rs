//! The view contract between the graph builder and the UI.
//!
//! The UI sends a [`Request`] (a [`ViewRequest`] plus [`ViewOptions`]) and
//! receives a [`Scene`]: a laid-out graph
//! with everything needed to draw and inspect it (titles, positions, edge
//! routes, inspector details, navigation lists, status). The UI never sees
//! the analysis model; this module is plain data.
//!
//! Coordinates are in scene units (pixels at zoom 1), origin top-left.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::SystemTime;

/// Which view to show. Keys are stable across re-analyses, so a request
/// stays valid when the program is re-analysed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum ViewRequest {
    /// Modules and the calls between them.
    #[default]
    Overview,
    /// One module: callers, public interface, internals, outgoing calls.
    /// `focus` (a function key) narrows it to what one function reaches.
    Module { path: String, focus: Option<String> },
    /// How function values flow into indirect call sites. `focus` (a
    /// call-site key) narrows it to everything that reaches that site.
    Pointers { focus: Option<String> },
}

impl ViewRequest {
    /// Parses `modules`, `module:<path>[#<function>]` or
    /// `pointers[#<file:line>]`. The function may be a qualified name and
    /// the call site a `file:line`; the graph builder resolves them.
    pub fn parse(text: &str) -> Option<ViewRequest> {
        let (head, focus) = match text.split_once('#') {
            Some((head, focus)) => (head, Some(focus.to_string())),
            None => (text, None),
        };
        match head {
            "modules" | "overview" => Some(ViewRequest::Overview),
            "pointers" => Some(ViewRequest::Pointers { focus }),
            _ => head
                .strip_prefix("module:")
                .map(|path| ViewRequest::Module {
                    path: path.to_string(),
                    focus,
                }),
        }
    }
}

/// How every view is drawn.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ViewOptions {
    /// Modules called from almost everywhere, such as logging (module
    /// paths). Their arrows are left out: every box that calls one carries a
    /// tag with its name instead, and the module sits in the corner. The
    /// modules below one's directory are part of it, and its indirect calls
    /// leave the sidebar unless the view is the module itself.
    pub utilities: BTreeSet<String>,
    /// Which libraries appear as tags (and in the corner).
    pub libraries: LibraryTags,
    /// A module's view leaves out its functions that have no arrow to or
    /// from them, such as serialisation hooks only a library calls. Tags do
    /// not count as arrows. A focused function always stays.
    pub hide_unconnected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LibraryTags {
    None,
    /// Libraries the project adds: CMake packages, include directories,
    /// Rust crates, Python packages. Not the language's own `std` (Python's
    /// standard library and built-ins too) and `libc`.
    #[default]
    Added,
    /// Also `std` and `libc`.
    All,
}

impl LibraryTags {
    pub fn parse(text: &str) -> Option<LibraryTags> {
        match text {
            "none" => Some(LibraryTags::None),
            "added" => Some(LibraryTags::Added),
            "all" => Some(LibraryTags::All),
            _ => None,
        }
    }
}

/// What the UI asks the graph thread for: a view, drawn with these options.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Request {
    pub view: ViewRequest,
    pub options: ViewOptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeRole {
    /// A module in the overview.
    Module,
    /// Public function of the module being viewed.
    Interface,
    /// Internal function of the module being viewed.
    Internal,
    /// Function of another module that the viewed module calls.
    External,
    /// Another module that calls into the viewed module.
    Caller,
    /// A function whose address flows somewhere (pointer view).
    Source,
    /// Variable, field, parameter or return value holding function values.
    Slot,
    /// The callee position of an indirect call.
    CallSite,
    /// A utility module, set aside in the corner (no arrows).
    Utility,
    /// An external library, in the corner (no arrows).
    Library,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TagKind {
    /// The box calls a utility module.
    Utility,
    /// The box calls into a library.
    Library,
}

/// A small label inside the bottom of a box: "calls this utility module" or
/// "uses this library", in place of an arrow.
#[derive(Debug, Clone, PartialEq)]
pub struct Tag {
    pub label: String,
    pub kind: TagKind,
    /// The box includes the library's headers (imports its modules) but
    /// calls nothing in it. Such
    /// a tag carries a small "i" in its top right corner.
    pub include_only: bool,
    /// What the tag stands for, for the tooltip.
    pub tooltip: String,
    /// Where it is drawn: `[left, top, right, bottom]`. "+3" stands in for
    /// tags that do not fit.
    pub rect: [f32; 4],
}

impl Tag {
    /// Extra width of an include-only tag, so its mark clears the label.
    pub const MARK_ROOM: f32 = 5.0;

    /// Where the label is centred: left of the mark on an include-only tag.
    pub fn label_center(&self) -> [f32; 2] {
        let [l, t, r, b] = self.rect;
        let room = if self.include_only {
            Self::MARK_ROOM
        } else {
            0.0
        };
        [(l + r - room) / 2.0, (t + b) / 2.0]
    }

    /// Centre and radius of the "i" mark of an include-only tag, on its top
    /// right corner.
    pub fn mark(&self) -> Option<([f32; 2], f32)> {
        let [_, t, r, _] = self.rect;
        self.include_only.then_some(([r - 1.5, t + 1.5], 4.5))
    }
}

/// A framed group of boxes set aside from the graph, such as the utility
/// modules and libraries in the corner.
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub title: String,
    /// `[left, top, right, bottom]`.
    pub rect: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EdgeStyle {
    Direct,
    Virtual,
    /// Function pointer or member-function pointer.
    Pointer,
    /// std::function, template parameter, std::invoke.
    Callable,
    /// Template-dependent call resolved by name.
    Dependent,
    /// A call found only by name in the source text.
    ByName,
    /// A lambda is defined inside a function.
    Defines,
    /// A virtual method is overridden by another method.
    Overrides,
    /// A function value moves (pointer view).
    Flow,
}

impl EdgeStyle {
    pub fn label(self) -> &'static str {
        match self {
            EdgeStyle::Direct => "direct call",
            EdgeStyle::Virtual => "virtual dispatch",
            EdgeStyle::Pointer => "function / member pointer",
            EdgeStyle::Callable => "callable (std::function, closure, dyn Fn, template)",
            EdgeStyle::Dependent => "generic: any implementation",
            EdgeStyle::ByName => "found by name (code the compiler could not resolve)",
            EdgeStyle::Defines => "defines lambda",
            EdgeStyle::Overrides => "overridden by",
            EdgeStyle::Flow => "function value flows",
        }
    }
}

/// A place in the source the UI can open or copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRef {
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
    /// Short form for display, e.g. `core/bus.cpp:12`.
    pub label: String,
}

/// One line in the inspector.
#[derive(Debug, Clone, Default)]
pub struct Detail {
    pub heading: bool,
    pub label: String,
    pub text: String,
    pub link: Option<ViewRequest>,
    pub source: Option<SourceRef>,
}

#[derive(Debug, Clone)]
pub struct Node {
    /// Stable across re-analyses; used to keep the selection.
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub badge: Option<String>,
    pub role: NodeRole,
    pub center: [f32; 2],
    pub size: [f32; 2],
    /// Where a double-click leads.
    pub open: Option<ViewRequest>,
    pub source: Option<SourceRef>,
    pub details: Vec<Detail>,
    /// Utility modules and libraries this box calls, drawn inside it.
    pub tags: Vec<Tag>,
    /// The module this box stands for or belongs to, so the UI can offer to
    /// treat it as a utility.
    pub module: Option<String>,
}

impl Node {
    /// Utility modules and libraries sit in the corner, outside the graph
    /// (and keep no tag row).
    pub fn in_corner(&self) -> bool {
        matches!(self.role, NodeRole::Utility | NodeRole::Library)
    }

    /// Height kept free for tags at the bottom of this box.
    pub fn tag_row(&self, scene_tag_row: f32) -> f32 {
        if self.in_corner() { 0.0 } else { scene_tag_row }
    }
}

/// One kind of call bundled into an edge, drawn as its own line next to
/// the others.
#[derive(Debug, Clone, PartialEq)]
pub struct Strand {
    pub style: EdgeStyle,
    pub count: usize,
    /// This strand's route: the edge's route shifted sideways. Horizontal
    /// and vertical segments only.
    pub points: Vec<[f32; 2]>,
}

#[derive(Debug, Clone)]
pub struct Edge {
    pub key: String,
    pub from: usize,
    pub to: usize,
    pub strands: Vec<Strand>,
    /// Centre route from `from` to `to`, at least two points; horizontal and
    /// vertical segments only.
    pub points: Vec<[f32; 2]>,
    /// Centre of the call-count label, when the edge carries more than one
    /// call; placed clear of boxes and other labels.
    pub label: Option<[f32; 2]>,
    pub details: Vec<Detail>,
}

impl Edge {
    pub fn total(&self) -> usize {
        self.strands.iter().map(|s| s.count).sum()
    }
}

#[derive(Debug, Clone)]
pub struct Crumb {
    pub label: String,
    pub target: ViewRequest,
}

/// File formats a scene can be exported to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    /// SVG with the diagram embedded; draw.io opens it as an editable diagram.
    DrawioSvg,
    /// PNG with the diagram embedded; draw.io opens it as an editable diagram.
    DrawioPng,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::DrawioSvg => "drawio.svg",
            ExportFormat::DrawioPng => "drawio.png",
        }
    }

    /// The format a file name asks for: `*.svg` or `*.png`.
    pub fn for_path(path: &std::path::Path) -> Option<ExportFormat> {
        match path.extension()?.to_str()? {
            "svg" => Some(ExportFormat::DrawioSvg),
            "png" => Some(ExportFormat::DrawioPng),
            _ => None,
        }
    }
}

/// One row of the directory tree in the sidebar.
#[derive(Debug, Clone)]
pub struct NavEntry {
    pub depth: usize,
    pub label: String,
    /// The directory or module path, `/`-separated; empty for the root.
    pub path: String,
    /// `None` for directories that only group other modules.
    pub target: Option<ViewRequest>,
    pub public: usize,
    pub internal: usize,
    pub current: bool,
    /// Modules below this one that are part of it, because it is a utility
    /// module. Their functions are in the counts.
    pub folded: Vec<String>,
}

/// One indirect call site in the sidebar.
#[derive(Debug, Clone)]
pub struct SiteEntry {
    pub text: String,
    pub location: String,
    pub kind: String,
    pub targets: usize,
    pub target: ViewRequest,
    pub current: bool,
}

/// Whether a circular dependency joins modules or files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CycleLevel {
    #[default]
    Modules,
    Files,
}

/// How a loop of dependencies closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CycleKind {
    /// Every member is on a loop of plain links: includes, imports at
    /// module level and direct calls.
    Plain,
    /// Some members are on a loop of plain links ([`Cycle::plain`]); the
    /// others join it only through a trick.
    Partly,
    /// No loop of plain links: it closes only through a trick, such as a
    /// forward declaration, an import inside a function or a virtual call.
    Hidden,
}

/// Modules or files that depend on each other in a loop: a strongly
/// connected group of the dependency graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Cycle {
    /// Stable across re-analyses while the members stay the same.
    pub key: String,
    pub level: CycleLevel,
    /// Found with calls made at run time (virtual, through pointers or
    /// callables, generic) and calls found by name counted as links.
    pub runtime_calls: bool,
    pub kind: CycleKind,
    /// Module paths or files, sorted.
    pub members: Vec<String>,
    /// The members on loops of plain links.
    pub plain: Vec<String>,
    /// One shortest loop: each member depends on the next, and the last on
    /// the first.
    pub path: Vec<String>,
    /// The modules of the members (the members themselves for modules).
    pub modules: Vec<String>,
    /// The tricks the hidden links between members are made of, such as
    /// "forward declaration".
    pub tricks: Vec<String>,
    /// Tricks used on links that are plain anyway, such as a forward
    /// declaration in a header whose source includes the other header.
    pub also: Vec<String>,
    /// Something about the languages involved, such as Rust compiling a
    /// crate's modules together.
    pub note: Option<String>,
    /// Every link between two members.
    pub links: Vec<CycleLink>,
}

/// One member depends on another.
#[derive(Debug, Clone, PartialEq)]
pub struct CycleLink {
    pub from: String,
    pub to: String,
    /// Made only through tricks.
    pub hidden: bool,
    /// What makes the link, as "2 includes, 1 direct call".
    pub summary: String,
    /// The first place of each kind of link.
    pub evidence: Vec<CycleEvidence>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CycleEvidence {
    /// "include", "forward declaration", "virtual call".
    pub label: String,
    /// Whether this kind of link is a trick.
    pub trick: bool,
    pub source: SourceRef,
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub busy: bool,
    pub message: String,
    pub generation: u64,
    pub updated: Option<SystemTime>,
    pub modules: usize,
    pub functions: usize,
    pub calls: usize,
    pub indirect_sites: usize,
    /// Indirect sites for which no target was found.
    pub open_sites: usize,
    pub errors: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Scene {
    /// The view actually shown (may differ from the request if the request
    /// no longer matched the program).
    pub view: ViewRequest,
    pub title: String,
    /// One sentence on what the view shows.
    pub description: String,
    pub crumbs: Vec<Crumb>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub panels: Vec<Panel>,
    /// Height kept free at the bottom of every box for tags (0 without
    /// tags); text is centred above it.
    pub tag_row: f32,
    pub size: [f32; 2],
    pub nav: Vec<NavEntry>,
    pub sites: Vec<SiteEntry>,
    /// Indirect calls left out of `sites` because a utility module makes
    /// them.
    pub sites_hidden: usize,
    /// Functions left out of a module's view because nothing connects them
    /// ([`ViewOptions::hide_unconnected`]).
    pub unconnected_hidden: usize,
    pub status: Status,
    pub diagnostics: Vec<String>,
    /// Files import libraries (Python) rather than include them: the
    /// legend's words.
    pub imports: bool,
    /// Circular dependencies of the whole program, whatever the view: for
    /// modules and files, each with and without calls made at run time.
    pub cycles: Vec<Cycle>,
}
