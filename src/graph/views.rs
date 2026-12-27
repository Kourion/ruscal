//! Builds one view of a program: which nodes and edges to show, what they
//! say, and where they should go relative to each other. Positions are left
//! to the layout; this module only says which band (first, middle, last) and
//! which order each node prefers.
//!
//! Three views:
//! - **Overview**: one node per module (directory), edges bundle the calls
//!   between modules, split into strands by call kind.
//! - **Module**: the modules calling in (first band), the module's public and
//!   internal functions (middle), and the functions of other modules it
//!   calls (last band). With a focus function, only what that function
//!   reaches inside the module is shown, plus its callers.
//! - **Pointers**: functions whose address is taken (first band) flowing
//!   through variables, fields and parameters into indirect call sites (last
//!   band). With a focus site, only what reaches that site.
//!
//! Utility modules and libraries (see `ViewOptions`) get no arrows in the
//! overview and module views: every box that calls one carries a tag with
//! its name, and they are listed as boxes of their own after all the others
//! (`View::corner_from`), for the corner. In the overview a module that
//! includes a library's headers but calls nothing in it carries an
//! include-only tag, and every library the build links is listed, used or
//! not. A module view lists the libraries the module's files include. For a
//! Python program the same reads "imported" and "declared" ([`Words`]).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use crate::model::{
    CallKind, FlowSource, FunctionId, FunctionKind, Language, LibraryInclude, Location, Module,
    ModuleId, Program, SlotId, SlotKind, Visibility,
};
use crate::scene::{
    Crumb, Detail, Edge, EdgeStyle, LibraryTags, NavEntry, Node, NodeRole, Scene, SiteEntry,
    SourceRef, Status, Strand, Tag, TagKind, ViewOptions, ViewRequest,
};

/// How the views word what files do with a library: C++ files include its
/// headers and the build links it; Python files import its modules and the
/// project declares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Words {
    imports: bool,
}

impl Words {
    fn of(program: &Program) -> Self {
        Words {
            imports: program.languages.contains(&Language::Python),
        }
    }

    /// "included" / "imported".
    fn included(self) -> &'static str {
        if self.imports { "imported" } else { "included" }
    }

    /// "include" / "import".
    fn include(self) -> &'static str {
        if self.imports { "import" } else { "include" }
    }

    /// For a library the build files name but nothing uses.
    fn unused(self) -> &'static str {
        if self.imports {
            "declared, not used"
        } else {
            "linked, not used"
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    TopDown,
    LeftRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Band {
    First,
    Middle,
    Last,
}

/// Layout preference of one node.
#[derive(Debug, Clone, Copy)]
pub struct Placement {
    pub band: Band,
    /// Initial order within its layer (lower first).
    pub order: u32,
}

pub struct View {
    /// Scene without positions (centres are zero, edges have no points).
    pub scene: Scene,
    pub placements: Vec<Placement>,
    pub direction: Direction,
    /// Nodes from this index on are utility modules and libraries for the
    /// corner: no edges, not laid out with the graph.
    pub corner_from: usize,
}

/// The language's own libraries, tagged only with `LibraryTags::All`.
const STANDARD_LIBRARIES: &[&str] = &["std", "libc"];

const MAX_DETAIL_LINES: usize = 60;
/// Boxes never get wider than this; longer names are cut with an ellipsis.
const MAX_NODE_WIDTH: f32 = 300.0;

pub fn build(program: &Program, request: &ViewRequest, options: &ViewOptions) -> View {
    let status = status(program);
    let program = &*with_utility_directories(program, &options.utilities);
    let index = Index::new(program, options);
    let request = validate(program, &index, request);
    let mut builder = Builder::new(program, &index, options);
    let (direction, unit) = match &request {
        ViewRequest::Overview => {
            builder.overview();
            (Direction::TopDown, "module")
        }
        ViewRequest::Module { path, focus } => {
            builder.module(path, focus.as_deref());
            (Direction::LeftRight, "function")
        }
        ViewRequest::Pointers { focus } => {
            builder.pointers(focus.as_deref());
            (Direction::LeftRight, "function")
        }
    };
    let unconnected_hidden = builder.unconnected_hidden;
    let (nodes, edges, placements, corner_from) = builder.finish(unit);
    let (sites, sites_hidden) = site_list(program, &index, &request);
    let scene = Scene {
        title: title(program, &request),
        description: description(&request),
        crumbs: crumbs(program, &request),
        nodes,
        edges,
        panels: Vec::new(),
        tag_row: 0.0,
        size: [0.0, 0.0],
        nav: navigation(program, &index, &request),
        sites,
        sites_hidden,
        unconnected_hidden,
        status,
        diagnostics: program.diagnostics.iter().map(diagnostic_line).collect(),
        imports: Words::of(program).imports,
        cycles: Vec::new(),
        view: request,
    };
    View {
        scene,
        placements,
        direction,
        corner_from,
    }
}

/// Resolves the request against the program: focus given as a name or
/// location becomes a key, a module folded into a utility module becomes
/// that module, and parts that no longer exist are dropped.
fn validate(program: &Program, index: &Index, request: &ViewRequest) -> ViewRequest {
    match request {
        ViewRequest::Overview => ViewRequest::Overview,
        ViewRequest::Module { path, focus } => {
            let path = if path == "(root)" { "" } else { path.as_str() };
            match program.module_by_path(path) {
                None => ViewRequest::Overview,
                Some(module) => {
                    let module = index.shown_as[module];
                    let focus = focus
                        .as_deref()
                        .and_then(|wanted| find_function(program, wanted))
                        .filter(|&f| index.module_of[f] == module)
                        .map(|f| program.functions[f].key.clone());
                    ViewRequest::Module {
                        path: program.modules[module].path.clone(),
                        focus,
                    }
                }
            }
        }
        ViewRequest::Pointers { focus } => {
            let focus = focus
                .as_deref()
                .and_then(|wanted| find_site(program, wanted))
                .map(|s| program.slots[s].key.clone());
            ViewRequest::Pointers { focus }
        }
    }
}

/// A function by key or qualified name.
fn find_function(program: &Program, wanted: &str) -> Option<FunctionId> {
    program
        .function_by_key(wanted)
        .or_else(|| program.functions.iter().position(|f| f.qualified == wanted))
}

/// An indirect call site by slot key, `file:line` or call text.
fn find_site(program: &Program, wanted: &str) -> Option<SlotId> {
    if let Some(slot) = program
        .slot_by_key(wanted)
        .filter(|&s| program.slots[s].kind == SlotKind::CallSite)
    {
        return Some(slot);
    }
    program
        .indirect_sites
        .iter()
        .find(|s| s.site.short() == wanted || s.text == wanted)
        .map(|s| s.slot)
}

// ----- lookup tables -----------------------------------------------------------

struct Index {
    calls_from: Vec<Vec<usize>>,
    calls_to: Vec<Vec<usize>>,
    /// Indirect sites per target function.
    sites_reaching: Vec<Vec<usize>>,
    /// Flows whose source is the function (its address is taken there).
    taken: Vec<Vec<usize>>,
    flows_into: Vec<Vec<usize>>,
    flows_out_of: Vec<Vec<usize>>,
    site_of_slot: HashMap<SlotId, usize>,
    library_calls_from: Vec<Vec<usize>>,
    /// The module each module is shown as: itself, or the utility module
    /// whose directory holds it ([`fold`]).
    shown_as: Vec<ModuleId>,
    /// The module each function is shown in: `shown_as` of its own.
    module_of: Vec<ModuleId>,
    /// The utility modules, none of them folded into another.
    utilities: HashSet<ModuleId>,
}

impl Index {
    fn new(program: &Program, options: &ViewOptions) -> Self {
        let functions = program.functions.len();
        let slots = program.slots.len();
        let shown_as = fold(program, &options.utilities);
        let utilities = (0..program.modules.len())
            .filter(|&m| shown_as[m] == m && options.utilities.contains(&program.modules[m].path))
            .collect();
        let mut index = Index {
            calls_from: vec![Vec::new(); functions],
            calls_to: vec![Vec::new(); functions],
            sites_reaching: vec![Vec::new(); functions],
            taken: vec![Vec::new(); functions],
            flows_into: vec![Vec::new(); slots],
            flows_out_of: vec![Vec::new(); slots],
            site_of_slot: HashMap::new(),
            library_calls_from: vec![Vec::new(); functions],
            module_of: program
                .functions
                .iter()
                .map(|f| shown_as[f.module])
                .collect(),
            shown_as,
            utilities,
        };
        for (i, call) in program.library_calls.iter().enumerate() {
            index.library_calls_from[call.caller].push(i);
        }
        for (i, call) in program.calls.iter().enumerate() {
            index.calls_from[call.caller].push(i);
            index.calls_to[call.callee].push(i);
        }
        for (i, site) in program.indirect_sites.iter().enumerate() {
            index.site_of_slot.insert(site.slot, i);
            for &target in &site.targets {
                index.sites_reaching[target].push(i);
            }
        }
        for (i, flow) in program.flows.iter().enumerate() {
            index.flows_into[flow.to].push(i);
            match flow.from {
                FlowSource::Function(f) => index.taken[f].push(i),
                FlowSource::Slot(s) => index.flows_out_of[s].push(i),
            }
        }
        index
    }

    /// The functions shown in `module`: its own and those of the modules
    /// folded into it.
    fn functions_in(&self, module: ModuleId) -> impl Iterator<Item = FunctionId> + '_ {
        (0..self.module_of.len()).filter(move |&f| self.module_of[f] == module)
    }

    /// The modules shown as `module`: itself and those folded into it.
    fn folded_into(&self, module: ModuleId) -> impl Iterator<Item = ModuleId> + '_ {
        (0..self.shown_as.len()).filter(move |&m| self.shown_as[m] == module)
    }
}

/// The program with a module without files for each utility that names a
/// directory holding modules but no files of its own, such as `third_party`
/// over `third_party/a` and `third_party/b`. [`fold`] then folds the modules
/// below it into it, as into any utility module. The program is copied only
/// when there is such a utility.
pub(super) fn with_utility_directories<'p>(
    program: &'p Program,
    utilities: &BTreeSet<String>,
) -> Cow<'p, Program> {
    let directories: Vec<&String> = utilities
        .iter()
        .filter(|u| !u.is_empty() && program.module_by_path(u).is_none())
        .filter(|u| program.modules.iter().any(|m| within(&m.path, u)))
        // An outer utility takes this one in.
        .filter(|u| {
            !utilities
                .iter()
                .any(|o| !o.is_empty() && o != *u && within(u, o))
        })
        .collect();
    if directories.is_empty() {
        return Cow::Borrowed(program);
    }
    let mut program = program.clone();
    program
        .modules
        .extend(directories.into_iter().map(|path| Module {
            path: path.clone(),
            files: Vec::new(),
        }));
    Cow::Owned(program)
}

/// Whether module path `path` is `directory` or lies below it.
fn within(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Which module each module is shown as. A utility module takes in the
/// modules below its directory, so with `util` a utility, `util/math` and
/// `util/text/ascii` are part of it in every view. The outermost utility
/// wins. The root holds no other module: as a utility it stands alone.
pub(super) fn fold(program: &Program, utilities: &BTreeSet<String>) -> Vec<ModuleId> {
    let parents: Vec<(ModuleId, &str)> = program
        .modules
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.path.is_empty() && utilities.contains(&m.path))
        .map(|(i, m)| (i, m.path.as_str()))
        .collect();
    program
        .modules
        .iter()
        .enumerate()
        .map(|(i, m)| {
            parents
                .iter()
                .filter(|(_, parent)| within(&m.path, parent))
                .min_by_key(|(_, parent)| parent.len())
                .map_or(i, |&(parent, _)| parent)
        })
        .collect()
}

// ----- building ------------------------------------------------------------------

#[derive(Default)]
struct EdgeDraft {
    strands: BTreeMap<EdgeStyle, usize>,
    details: Vec<Detail>,
}

/// What one tag on one box stands for.
#[derive(Default)]
struct TagDraft {
    calls: usize,
    /// Called functions (for the tooltip).
    functions: BTreeSet<String>,
    /// The box's `#include`s of the library: (site, header, found).
    includes: Vec<(String, String, bool)>,
}

/// A utility module or library used in the view, and by whom.
#[derive(Default)]
struct CornerDraft<'p> {
    /// Calling boxes' titles → number of calls.
    users: BTreeMap<String, usize>,
    functions: BTreeSet<String>,
    /// Titles of the boxes (or, in a module view, the module) whose files
    /// include the library.
    includers: BTreeSet<String>,
    includes: Vec<&'p LibraryInclude>,
}

impl CornerDraft<'_> {
    /// Includers that call nothing in the library.
    fn include_only(&self) -> impl Iterator<Item = &String> {
        self.includers
            .iter()
            .filter(|i| !self.users.contains_key(*i))
    }
}

struct Builder<'p> {
    program: &'p Program,
    index: &'p Index,
    options: &'p ViewOptions,
    /// Utility modules (never the module being viewed), each standing for
    /// the modules folded into it.
    utilities: HashSet<ModuleId>,
    nodes: Vec<Node>,
    placements: Vec<Placement>,
    node_ids: HashMap<String, usize>,
    edges: BTreeMap<(usize, usize), EdgeDraft>,
    tags: BTreeMap<usize, BTreeMap<(u8, String), TagDraft>>,
    used_utilities: BTreeMap<ModuleId, CornerDraft<'p>>,
    used_libraries: BTreeMap<usize, CornerDraft<'p>>,
    /// Whether includes belong to boxes (the overview's modules) rather
    /// than to the module being viewed.
    includes_by_box: bool,
    /// Functions of the viewed module left out because nothing connects
    /// them.
    unconnected_hidden: usize,
}

impl<'p> Builder<'p> {
    fn new(program: &'p Program, index: &'p Index, options: &'p ViewOptions) -> Self {
        Builder {
            program,
            index,
            options,
            utilities: index.utilities.clone(),
            nodes: Vec::new(),
            placements: Vec::new(),
            node_ids: HashMap::new(),
            edges: BTreeMap::new(),
            tags: BTreeMap::new(),
            used_utilities: BTreeMap::new(),
            used_libraries: BTreeMap::new(),
            includes_by_box: false,
            unconnected_hidden: 0,
        }
    }

    fn shows_library(&self, library: usize) -> bool {
        let name = self.program.libraries[library].name.as_str();
        match self.options.libraries {
            LibraryTags::None => false,
            LibraryTags::Added => !STANDARD_LIBRARIES.contains(&name),
            LibraryTags::All => true,
        }
    }

    /// `node` calls utility module `module` (through `function`).
    fn utility_tag(&mut self, node: usize, module: ModuleId, function: FunctionId) {
        let program = self.program;
        let name = program.modules[module].display_name().to_string();
        let callee = function_title(program, function);
        let draft = self
            .tags
            .entry(node)
            .or_default()
            .entry((0, name))
            .or_default();
        draft.calls += 1;
        draft.functions.insert(callee.clone());
        let user = self.nodes[node].title.clone();
        let corner = self.used_utilities.entry(module).or_default();
        *corner.users.entry(user).or_default() += 1;
        corner.functions.insert(callee);
    }

    /// `node` calls into library call `call`'s library.
    fn library_tag(&mut self, node: usize, call: usize) {
        let user = self.nodes[node].title.clone();
        self.library_use(Some(node), user, call);
    }

    /// `user` calls into library call `call`'s library; `node`, if any,
    /// carries a tag for it. A utility module in the corner carries none.
    fn library_use(&mut self, node: Option<usize>, user: String, call: usize) {
        let program = self.program;
        let call = &program.library_calls[call];
        if !self.shows_library(call.library) {
            return;
        }
        if let Some(node) = node {
            let name = program.libraries[call.library].name.clone();
            let draft = self
                .tags
                .entry(node)
                .or_default()
                .entry((1, name))
                .or_default();
            draft.calls += 1;
            draft.functions.insert(call.function.clone());
        }
        let corner = self.used_libraries.entry(call.library).or_default();
        *corner.users.entry(user).or_default() += 1;
        corner.functions.insert(call.function.clone());
    }

    /// `includer`'s files include library include `include`'s library;
    /// `node`, if any, carries a tag for it.
    fn library_include(&mut self, node: Option<usize>, includer: String, include: usize) {
        let program = self.program;
        let include = &program.library_includes[include];
        if !self.shows_library(include.library) {
            return;
        }
        if let Some(node) = node {
            let name = program.libraries[include.library].name.clone();
            self.tags
                .entry(node)
                .or_default()
                .entry((1, name))
                .or_default()
                .includes
                .push((include.site.short(), include.header.clone(), include.found));
        }
        let corner = self.used_libraries.entry(include.library).or_default();
        corner.includers.insert(includer);
        corner.includes.push(include);
    }

    /// Boxes for the utility modules and libraries the view uses.
    fn corner_nodes(&mut self, unit: &str) -> Vec<Node> {
        let program = self.program;
        let index = self.index;
        let mut corner = Vec::new();
        for (&module, draft) in &self.used_utilities {
            let path = program.modules[module].path.clone();
            let title = program.modules[module].display_name().to_string();
            let subtitle = format!("used by {}", plural(draft.users.len(), unit));
            let mut details = vec![Detail::heading("Utility module (shown as tags)")];
            details.extend(users_details(draft));
            details.extend(module_details(program, index, module));
            corner.push(Node {
                key: format!("u:{path}"),
                size: node_size(&title, &subtitle, 120.0, 46.0),
                title,
                subtitle,
                badge: None,
                role: NodeRole::Utility,
                center: [0.0; 2],
                open: Some(ViewRequest::Module {
                    path: path.clone(),
                    focus: None,
                }),
                source: None,
                details,
                tags: Vec::new(),
                module: Some(path),
            });
        }
        // Libraries called first, then those only included, then those only
        // linked; by name within each group.
        let mut libraries = Vec::new();
        for (&library, draft) in &self.used_libraries {
            let title = program.libraries[library].name.clone();
            let group = match (draft.users.is_empty(), draft.includers.is_empty()) {
                (false, _) => 0,
                (true, false) => 1,
                (true, true) => 2,
            };
            let include_only = draft.include_only().count();
            let words = Words::of(program);
            let subtitle = match (draft.users.len(), self.includes_by_box) {
                (0, _) if draft.includers.is_empty() => words.unused().to_string(),
                (0, true) => format!(
                    "{} by {}, no calls",
                    words.included(),
                    plural(include_only, "module")
                ),
                (0, false) => format!("{}, no calls", words.included()),
                (users, true) if include_only > 0 => format!(
                    "used by {} · {include_only} {} only",
                    plural(users, unit),
                    words.include()
                ),
                (users, _) => format!("used by {}", plural(users, unit)),
            };
            let mut details = vec![Detail::heading("Library (external, not analysed)")];
            details.extend(library_details(
                program,
                library,
                draft,
                self.includes_by_box,
            ));
            let order = (group, title.to_lowercase());
            libraries.push((
                order,
                Node {
                    key: format!("l:{title}"),
                    size: node_size(&title, &subtitle, 120.0, 46.0),
                    title,
                    subtitle,
                    badge: None,
                    role: NodeRole::Library,
                    center: [0.0; 2],
                    open: None,
                    source: None,
                    details,
                    tags: Vec::new(),
                    module: None,
                },
            ));
        }
        libraries.sort_by(|a, b| a.0.cmp(&b.0));
        corner.extend(libraries.into_iter().map(|(_, node)| node));
        corner
    }

    fn finish(mut self, unit: &str) -> (Vec<Node>, Vec<Edge>, Vec<Placement>, usize) {
        for (node, tags) in std::mem::take(&mut self.tags) {
            let widths = tags
                .iter()
                .map(|((_, label), draft)| tag_width(label, draft.calls == 0));
            let widest = widths.clone().fold(0.0, f32::max);
            let wanted = widths.map(|w| w + TAG_GAP).sum::<f32>() + 24.0;
            // Tags widen a box a little; what still does not fit becomes "+N".
            let n = &mut self.nodes[node];
            n.size[0] = n.size[0].max(wanted.min(TAG_WIDTH_CAP)).max(widest + 24.0);
            n.tags = tags
                .into_iter()
                .map(|((kind, label), draft)| tag(kind, label, draft, Words::of(self.program)))
                .collect();
            // Include-only tags after the others, so "+N" hides them first.
            n.tags.sort_by_key(|t| t.include_only);
        }
        let corner = self.corner_nodes(unit);
        let corner_from = self.nodes.len();
        for node in corner {
            self.placements.push(Placement {
                band: Band::Middle,
                order: 0,
            });
            self.nodes.push(node);
        }
        let (nodes, edges, placements) = self.finish_graph();
        (nodes, edges, placements, corner_from)
    }

    fn finish_graph(self) -> (Vec<Node>, Vec<Edge>, Vec<Placement>) {
        let edges = self
            .edges
            .into_iter()
            .map(|((from, to), draft)| Edge {
                key: format!("{}->{}", self.nodes[from].key, self.nodes[to].key),
                from,
                to,
                strands: draft
                    .strands
                    .into_iter()
                    .map(|(style, count)| Strand {
                        style,
                        count,
                        points: Vec::new(),
                    })
                    .collect(),
                points: Vec::new(),
                label: None,
                details: draft.details,
            })
            .collect();
        (self.nodes, edges, self.placements)
    }

    /// Adds a node unless one with this key exists; returns its index.
    fn node(&mut self, key: String, make: impl FnOnce() -> (Node, Placement)) -> usize {
        if let Some(&id) = self.node_ids.get(&key) {
            return id;
        }
        let (node, placement) = make();
        let id = self.nodes.len();
        self.node_ids.insert(key, id);
        self.nodes.push(node);
        self.placements.push(placement);
        id
    }

    fn edge(&mut self, from: usize, to: usize, style: EdgeStyle, detail: Option<Detail>) {
        let draft = self.edges.entry((from, to)).or_default();
        *draft.strands.entry(style).or_default() += 1;
        if let Some(detail) = detail
            && draft.details.len() < MAX_DETAIL_LINES
        {
            draft.details.push(detail);
        }
    }

    // ----- overview -----------------------------------------------------------

    fn overview(&mut self) {
        let program = self.program;
        let index = self.index;
        for module in 0..program.modules.len() {
            if index.shown_as[module] == module && !self.utilities.contains(&module) {
                self.module_node(module);
            }
        }
        for call in &program.calls {
            let from = index.module_of[call.caller];
            let to = index.module_of[call.callee];
            if from == to || self.utilities.contains(&from) {
                continue;
            }
            if self.utilities.contains(&to) {
                let a = self.module_node(from);
                self.utility_tag(a, to, call.callee);
                continue;
            }
            let (a, b) = (self.module_node(from), self.module_node(to));
            if self.edges.get(&(a, b)).is_none_or(|d| d.details.is_empty()) {
                let heading = format!(
                    "{} → {}",
                    program.modules[from].display_name(),
                    program.modules[to].display_name()
                );
                self.edges
                    .entry((a, b))
                    .or_default()
                    .details
                    .push(Detail::heading(heading));
            }
            let detail = Detail {
                label: call.kind.label().to_string(),
                text: format!(
                    "{} → {}",
                    function_title(program, call.caller),
                    function_title(program, call.callee)
                ),
                link: Some(focus_on(program, index, call.callee)),
                source: Some(source(program, &call.site)),
                ..Detail::default()
            };
            self.edge(a, b, call_style(call.kind), Some(detail));
        }
        self.includes_by_box = true;
        for (i, call) in program.library_calls.iter().enumerate() {
            let module = index.module_of[call.caller];
            if self.utilities.contains(&module) {
                let user = program.modules[module].display_name().to_string();
                self.library_use(None, user, i);
            } else {
                let node = self.module_node(module);
                self.library_tag(node, i);
            }
        }
        for (i, include) in program.library_includes.iter().enumerate() {
            let module = index.shown_as[include.module];
            let includer = program.modules[module].display_name().to_string();
            let node = (!self.utilities.contains(&module)).then(|| self.module_node(module));
            self.library_include(node, includer, i);
        }
        // Every library the build links, used or not.
        for (library, l) in program.libraries.iter().enumerate() {
            if l.is_linked() && self.shows_library(library) {
                self.used_libraries.entry(library).or_default();
            }
        }
    }

    fn module_node(&mut self, module: ModuleId) -> usize {
        let program = self.program;
        let index = self.index;
        let path = program.modules[module].path.clone();
        self.node(format!("m:{path}"), || {
            let public = index
                .functions_in(module)
                .filter(|&f| is_public(program, f))
                .count();
            let internal = index.functions_in(module).count() - public;
            let sites = program
                .indirect_sites
                .iter()
                .filter(|s| index.module_of[s.caller] == module)
                .count();
            let title = program.modules[module].display_name().to_string();
            let subtitle = format!("{public} public · {internal} internal");
            let node = Node {
                key: format!("m:{path}"),
                size: node_size(&title, &subtitle, 170.0, 58.0),
                title,
                subtitle,
                badge: (sites > 0).then(|| format!("{sites} indirect")),
                role: NodeRole::Module,
                center: [0.0; 2],
                open: Some(ViewRequest::Module {
                    path: path.clone(),
                    focus: None,
                }),
                source: None,
                details: module_details(program, index, module),
                tags: Vec::new(),
                module: Some(path.clone()),
            };
            (
                node,
                Placement {
                    band: Band::Middle,
                    order: module as u32,
                },
            )
        })
    }

    // ----- one module ---------------------------------------------------------

    fn module(&mut self, path: &str, focus: Option<&str>) {
        let program = self.program;
        let index = self.index;
        let Some(module) = program.module_by_path(path).map(|m| index.shown_as[m]) else {
            return;
        };
        let focus = focus.and_then(|k| program.function_by_key(k));
        let mut visible: BTreeSet<FunctionId> = match focus {
            Some(start) => reachable_inside(program, index, start, module),
            None => index.functions_in(module).collect(),
        };
        self.utilities.remove(&module);
        if self.options.hide_unconnected {
            let linked = self.linked(module, &visible, focus);
            let before = visible.len();
            visible.retain(|f| linked.contains(f) || Some(*f) == focus);
            self.unconnected_hidden = before - visible.len();
        }
        for &function in &visible {
            self.member_node(function);
        }
        for &function in &visible {
            if let Some(enclosing) = program.functions[function].enclosing
                && visible.contains(&enclosing)
            {
                let (a, b) = (self.member_node(enclosing), self.member_node(function));
                self.edge(a, b, EdgeStyle::Defines, None);
            }
            // Class structure: a virtual method points at its overrides.
            for &overrider in &program.functions[function].overridden_by {
                if visible.contains(&overrider) {
                    let (a, b) = (self.member_node(function), self.member_node(overrider));
                    self.edge(a, b, EdgeStyle::Overrides, None);
                }
            }
        }
        for (i, call) in program.calls.iter().enumerate() {
            let caller_module = index.module_of[call.caller];
            let callee_module = index.module_of[call.callee];
            let caller_inside = caller_module == module;
            let callee_inside = callee_module == module;
            let detail = Some(call_detail(program, index, i));
            if caller_inside && visible.contains(&call.caller) {
                let from = self.member_node(call.caller);
                if self.utilities.contains(&callee_module) {
                    self.utility_tag(from, callee_module, call.callee);
                    continue;
                }
                let to = if callee_inside {
                    if !visible.contains(&call.callee) {
                        continue;
                    }
                    self.member_node(call.callee)
                } else {
                    self.external_node(call.callee)
                };
                self.edge(from, to, call_style(call.kind), detail);
            } else if !caller_inside && callee_inside && visible.contains(&call.callee) {
                if focus.is_some_and(|f| f != call.callee)
                    || self.utilities.contains(&caller_module)
                {
                    continue;
                }
                let from = self.caller_node(caller_module);
                let to = self.member_node(call.callee);
                self.edge(from, to, call_style(call.kind), detail);
            }
        }
        for &function in &visible {
            let node = self.member_node(function);
            for &call in &self.index.library_calls_from[function] {
                self.library_tag(node, call);
            }
        }
        // The libraries the module's files include, for the corner.
        if focus.is_none() {
            let name = program.modules[module].display_name().to_string();
            for (i, include) in program.library_includes.iter().enumerate() {
                if index.shown_as[include.module] == module {
                    self.library_include(None, name.clone(), i);
                }
            }
        }
    }

    /// The functions of `visible` that the module's view draws an arrow to
    /// or from: the same arrows [`Builder::module`] draws, a call to itself
    /// and tags left out.
    fn linked(
        &self,
        module: ModuleId,
        visible: &BTreeSet<FunctionId>,
        focus: Option<FunctionId>,
    ) -> HashSet<FunctionId> {
        let program = self.program;
        let index = self.index;
        let mut linked = HashSet::new();
        let link = |linked: &mut HashSet<FunctionId>, a: FunctionId, b: FunctionId| {
            if a != b {
                linked.insert(a);
                linked.insert(b);
            }
        };
        for &function in visible {
            let f = &program.functions[function];
            if let Some(enclosing) = f.enclosing
                && visible.contains(&enclosing)
            {
                link(&mut linked, enclosing, function);
            }
            for &overrider in &f.overridden_by {
                if visible.contains(&overrider) {
                    link(&mut linked, function, overrider);
                }
            }
        }
        for call in &program.calls {
            let caller_module = index.module_of[call.caller];
            let callee_module = index.module_of[call.callee];
            if caller_module == module && visible.contains(&call.caller) {
                if self.utilities.contains(&callee_module) {
                    continue;
                }
                if callee_module != module {
                    linked.insert(call.caller);
                } else if visible.contains(&call.callee) {
                    link(&mut linked, call.caller, call.callee);
                }
            } else if caller_module != module
                && callee_module == module
                && visible.contains(&call.callee)
                && focus.is_none_or(|f| f == call.callee)
                && !self.utilities.contains(&caller_module)
            {
                linked.insert(call.callee);
            }
        }
        linked
    }

    fn member_node(&mut self, function: FunctionId) -> usize {
        let program = self.program;
        let index = self.index;
        self.node(format!("f:{}", program.functions[function].key), || {
            let f = &program.functions[function];
            let public = is_public(program, function);
            let title = function_title(program, function);
            let visibility = if public { "public" } else { "internal" };
            let subtitle = format!("{} · {visibility}", file_line(&f.location));
            let indirect = index.sites_reaching[function].len();
            let node = Node {
                key: format!("f:{}", f.key),
                size: node_size(&title, &subtitle, 120.0, 50.0),
                title,
                subtitle,
                badge: (indirect > 0).then(|| "ptr target".to_string()),
                role: if public {
                    NodeRole::Interface
                } else {
                    NodeRole::Internal
                },
                center: [0.0; 2],
                open: Some(focus_on(program, index, function)),
                source: Some(source(program, &f.location)),
                details: function_details(program, index, function),
                tags: Vec::new(),
                module: None,
            };
            let order = if public {
                function as u32
            } else {
                100_000 + function as u32
            };
            (
                node,
                Placement {
                    band: Band::Middle,
                    order,
                },
            )
        })
    }

    fn external_node(&mut self, function: FunctionId) -> usize {
        let program = self.program;
        let index = self.index;
        self.node(format!("x:{}", program.functions[function].key), || {
            let f = &program.functions[function];
            let module = index.module_of[function];
            let title = function_title(program, function);
            let subtitle = format!("→ {}", program.modules[module].display_name());
            let node = Node {
                key: format!("x:{}", f.key),
                size: node_size(&title, &subtitle, 120.0, 50.0),
                title,
                subtitle,
                badge: None,
                role: NodeRole::External,
                center: [0.0; 2],
                open: Some(focus_on(program, index, function)),
                source: Some(source(program, &f.location)),
                details: function_details(program, index, function),
                tags: Vec::new(),
                module: Some(program.modules[module].path.clone()),
            };
            (
                node,
                Placement {
                    band: Band::Last,
                    order: (module * 100_000 + function) as u32,
                },
            )
        })
    }

    fn caller_node(&mut self, module: ModuleId) -> usize {
        let program = self.program;
        let index = self.index;
        let path = program.modules[module].path.clone();
        self.node(format!("c:{path}"), || {
            let title = program.modules[module].display_name().to_string();
            let subtitle = "calls in".to_string();
            let node = Node {
                key: format!("c:{path}"),
                size: node_size(&title, &subtitle, 120.0, 50.0),
                title,
                subtitle,
                badge: None,
                role: NodeRole::Caller,
                center: [0.0; 2],
                open: Some(ViewRequest::Module {
                    path: path.clone(),
                    focus: None,
                }),
                source: None,
                details: module_details(program, index, module),
                tags: Vec::new(),
                module: Some(path.clone()),
            };
            (
                node,
                Placement {
                    band: Band::First,
                    order: module as u32,
                },
            )
        })
    }

    // ----- function-pointer flow ----------------------------------------------

    fn pointers(&mut self, focus: Option<&str>) {
        let program = self.program;
        let carries = |slot: SlotId| !program.slots[slot].targets.is_empty();
        // Flows that carry function values, optionally limited to the
        // backward slice of the focused call site.
        let relevant: Vec<usize> = match focus.and_then(|k| program.slot_by_key(k)) {
            Some(site) => {
                let mut seen = HashSet::from([site]);
                let mut queue = VecDeque::from([site]);
                let mut flows = Vec::new();
                while let Some(slot) = queue.pop_front() {
                    for &flow in &self.index.flows_into[slot] {
                        flows.push(flow);
                        if let FlowSource::Slot(from) = program.flows[flow].from
                            && seen.insert(from)
                        {
                            queue.push_back(from);
                        }
                    }
                }
                if flows.is_empty() {
                    self.slot_node(site);
                }
                flows
            }
            None => (0..program.flows.len())
                .filter(|&f| carries(program.flows[f].to))
                .collect(),
        };
        for flow in relevant {
            let flow_data = &program.flows[flow];
            let from = match flow_data.from {
                FlowSource::Function(function) => self.source_node(function),
                FlowSource::Slot(slot) if carries(slot) => self.slot_node(slot),
                FlowSource::Slot(_) => continue,
            };
            let to = self.slot_node(flow_data.to);
            let detail = Detail {
                label: "flow".to_string(),
                text: format!("{} → {}", self.nodes[from].title, self.nodes[to].title),
                link: None,
                source: flow_data.site.as_ref().map(|s| source(program, s)),
                ..Detail::default()
            };
            self.edge(from, to, EdgeStyle::Flow, Some(detail));
        }
    }

    fn source_node(&mut self, function: FunctionId) -> usize {
        let program = self.program;
        let index = self.index;
        self.node(format!("src:{}", program.functions[function].key), || {
            let f = &program.functions[function];
            let title = function_title(program, function);
            let subtitle = format!(
                "{} · {}",
                program.modules[index.module_of[function]].display_name(),
                file_line(&f.location)
            );
            let node = Node {
                key: format!("src:{}", f.key),
                size: node_size(&title, &subtitle, 120.0, 50.0),
                title,
                subtitle,
                badge: None,
                role: NodeRole::Source,
                center: [0.0; 2],
                open: Some(focus_on(program, index, function)),
                source: Some(source(program, &f.location)),
                details: function_details(program, index, function),
                tags: Vec::new(),
                module: None,
            };
            (
                node,
                Placement {
                    band: Band::First,
                    order: function as u32,
                },
            )
        })
    }

    fn slot_node(&mut self, slot: SlotId) -> usize {
        let program = self.program;
        let index = self.index;
        self.node(format!("s:{}", program.slots[slot].key), || {
            let s = &program.slots[slot];
            let is_site = s.kind == SlotKind::CallSite;
            let title = s.name.clone();
            let place = s.location.as_ref().map(file_line).unwrap_or_default();
            let subtitle = if is_site {
                let caller = s
                    .owner
                    .map(|f| function_title(program, f))
                    .unwrap_or_default();
                format!("in {caller} · {place}")
            } else {
                format!("{} · {place}", s.kind.label())
            };
            let node = Node {
                key: format!("s:{}", s.key),
                size: node_size(&title, &subtitle, 120.0, 50.0),
                title,
                subtitle,
                badge: Some(format!("{} fn", s.targets.len())),
                role: if is_site {
                    NodeRole::CallSite
                } else {
                    NodeRole::Slot
                },
                center: [0.0; 2],
                open: is_site.then(|| ViewRequest::Pointers {
                    focus: Some(s.key.clone()),
                }),
                source: s.location.as_ref().map(|l| source(program, l)),
                details: slot_details(program, index, slot),
                tags: Vec::new(),
                module: None,
            };
            let band = if is_site { Band::Last } else { Band::Middle };
            (
                node,
                Placement {
                    band,
                    order: slot as u32,
                },
            )
        })
    }
}

// ----- selection helpers ---------------------------------------------------------

fn is_public(program: &Program, function: FunctionId) -> bool {
    program.functions[function].visibility == Visibility::Public
}

/// Functions of `module` (with the modules folded into it) reachable from
/// `start` through calls that stay in the module.
fn reachable_inside(
    program: &Program,
    index: &Index,
    start: FunctionId,
    module: ModuleId,
) -> BTreeSet<FunctionId> {
    let mut seen = BTreeSet::from([start]);
    let mut queue = VecDeque::from([start]);
    while let Some(function) = queue.pop_front() {
        for &call in &index.calls_from[function] {
            let callee = program.calls[call].callee;
            if index.module_of[callee] == module && seen.insert(callee) {
                queue.push_back(callee);
            }
        }
        // Lambdas written inside a reachable function belong to its story,
        // and so do the overrides of a reachable virtual method.
        for (lambda, f) in program.functions.iter().enumerate() {
            if f.enclosing == Some(function) && seen.insert(lambda) {
                queue.push_back(lambda);
            }
        }
        for &overrider in &program.functions[function].overridden_by {
            if index.module_of[overrider] == module && seen.insert(overrider) {
                queue.push_back(overrider);
            }
        }
    }
    seen
}

fn call_style(kind: CallKind) -> EdgeStyle {
    match kind {
        CallKind::Direct => EdgeStyle::Direct,
        CallKind::Virtual => EdgeStyle::Virtual,
        CallKind::FunctionPointer | CallKind::MemberPointer => EdgeStyle::Pointer,
        CallKind::Callable => EdgeStyle::Callable,
        CallKind::Dependent => EdgeStyle::Dependent,
        CallKind::ByName => EdgeStyle::ByName,
    }
}

/// The view of `function`'s module, in focus on it.
fn focus_on(program: &Program, index: &Index, function: FunctionId) -> ViewRequest {
    ViewRequest::Module {
        path: program.modules[index.module_of[function]].path.clone(),
        focus: Some(program.functions[function].key.clone()),
    }
}

// ----- text --------------------------------------------------------------------------

/// Short display name: the last two name components, or `λ in <function>`.
fn function_title(program: &Program, function: FunctionId) -> String {
    let f = &program.functions[function];
    match f.kind {
        FunctionKind::Lambda => match f.enclosing {
            Some(outer) => format!("λ in {}", program.functions[outer].name),
            None => "λ".to_string(),
        },
        FunctionKind::StaticInit => f.qualified.clone(),
        _ => {
            let separator = if f.location.file.ends_with(".py") {
                "."
            } else {
                "::"
            };
            let parts: Vec<&str> = f.qualified.split(separator).collect();
            parts[parts.len().saturating_sub(2)..].join(separator)
        }
    }
}

fn file_line(location: &Location) -> String {
    let name = location.file.rsplit('/').next().unwrap_or(&location.file);
    format!("{name}:{}", location.line)
}

pub(super) fn source(program: &Program, location: &Location) -> SourceRef {
    SourceRef {
        path: program.root.join(&location.file),
        line: location.line,
        column: location.column,
        label: location.short(),
    }
}

/// Estimated node size for monospace titles (13 px) and smaller subtitles.
/// Height of a tag, the gap between tags, and the strip kept free for them
/// at the bottom of a box.
pub const TAG_HEIGHT: f32 = 15.0;
pub const TAG_GAP: f32 = 4.0;
pub const TAG_ROW: f32 = TAG_HEIGHT + 8.0;
/// Boxes grow for their tags up to this width (every box of a view takes
/// the widest one's size, so this keeps the graph compact).
const TAG_WIDTH_CAP: f32 = 230.0;

/// Width of a tag with this label (9 px monospace), with room for the mark
/// of an include-only tag.
pub fn tag_width(label: &str, include_only: bool) -> f32 {
    let mark = if include_only { Tag::MARK_ROOM } else { 0.0 };
    label.chars().count() as f32 * 5.6 + 12.0 + mark
}

/// The tag for one utility module (`kind` 0) or library (`kind` 1) on one
/// box. A library the box includes but does not call gets an include-only
/// tag, whose tooltip lists the includes instead of the functions called.
fn tag(kind: u8, label: String, draft: TagDraft, words: Words) -> Tag {
    let include_only = draft.calls == 0 && !draft.includes.is_empty();
    let (kind, what) = if kind == 0 {
        (TagKind::Utility, "utility module")
    } else {
        (TagKind::Library, "library")
    };
    let tooltip = if include_only {
        let sites: Vec<String> = draft
            .includes
            .iter()
            .take(6)
            .map(|(site, header, _)| format!("{site} {header}"))
            .collect();
        let missing = draft.includes.iter().any(|(_, _, found)| !found);
        let why = if missing {
            "included, but its header was not found, so calls into it are unknown"
        } else if words.imports {
            "imported, nothing in it called"
        } else {
            "included, nothing in it called"
        };
        format!("{what} {label}, {why}: {}", sites.join(", "))
    } else {
        let names: Vec<&str> = draft.functions.iter().take(6).map(String::as_str).collect();
        let more = draft.functions.len().saturating_sub(names.len());
        let list = if more > 0 {
            format!("{} and {more} more", names.join(", "))
        } else {
            names.join(", ")
        };
        format!("{what} {label}: {list}")
    };
    Tag {
        tooltip,
        label,
        kind,
        include_only,
        rect: [0.0; 4],
    }
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        format!("1 {word}")
    } else {
        format!("{count} {word}s")
    }
}

/// How the build links a library, who uses and includes it, and which of
/// its functions they call. `includes_by_box`: the includers are boxes of
/// the view (the overview's modules), so those that call nothing are listed.
fn library_details(
    program: &Program,
    library: usize,
    draft: &CornerDraft,
    includes_by_box: bool,
) -> Vec<Detail> {
    let mut details = Vec::new();
    let words = Words::of(program);
    let linked = &program.libraries[library].linked_as;
    if !linked.is_empty() {
        details.push(Detail::heading(if words.imports {
            "Declared by the project as"
        } else {
            "Linked by the build as"
        }));
        details.extend(linked.iter().map(|name| Detail::line("", name)));
    }
    if !draft.users.is_empty() {
        details.extend(users_details(draft));
    }
    let include_only: Vec<&String> = draft.include_only().collect();
    if includes_by_box && !include_only.is_empty() {
        details.push(Detail::heading(format!(
            "{} without calls by ({})",
            if words.imports {
                "Imported"
            } else {
                "Included"
            },
            include_only.len()
        )));
        details.extend(include_only.iter().map(|user| Detail::line("", user)));
    }
    if !draft.includes.is_empty() {
        details.push(Detail::heading(format!(
            "{} ({})",
            if words.imports { "Imports" } else { "Includes" },
            draft.includes.len()
        )));
        for include in draft.includes.iter().take(MAX_DETAIL_LINES) {
            let text = if include.found {
                include.header.clone()
            } else {
                format!("{} (not found)", include.header)
            };
            details.push(Detail {
                label: include.site.short(),
                text,
                source: Some(source(program, &include.site)),
                ..Detail::default()
            });
        }
    }
    if draft.users.is_empty() && draft.includes.is_empty() {
        details.push(Detail::line(
            "",
            &format!("Nothing in the project {}s or calls it.", words.include()),
        ));
    }
    details
}

/// Who uses a utility module or library, and which of its functions.
fn users_details(draft: &CornerDraft) -> Vec<Detail> {
    let mut details = vec![Detail::heading("Used by")];
    for (user, calls) in &draft.users {
        details.push(Detail::line(&plural(*calls, "call"), user));
    }
    details.push(Detail::heading("Functions called"));
    for function in draft.functions.iter().take(MAX_DETAIL_LINES) {
        details.push(Detail::line("", function));
    }
    if draft.functions.len() > MAX_DETAIL_LINES {
        details.push(Detail::line(
            "",
            &format!("… and {} more", draft.functions.len() - MAX_DETAIL_LINES),
        ));
    }
    details
}

fn node_size(title: &str, subtitle: &str, min_width: f32, height: f32) -> [f32; 2] {
    let title_width = title.chars().count() as f32 * 7.9;
    let subtitle_width = subtitle.chars().count() as f32 * 6.3;
    [
        (title_width.max(subtitle_width) + 34.0).clamp(min_width, MAX_NODE_WIDTH),
        height,
    ]
}

fn kind_text(program: &Program, function: FunctionId) -> String {
    let f = &program.functions[function];
    let kind = match f.kind {
        FunctionKind::Free => "function",
        FunctionKind::Method => "method",
        FunctionKind::StaticMethod => "static method",
        FunctionKind::Constructor => "constructor",
        FunctionKind::Destructor => "destructor",
        FunctionKind::Lambda => "lambda",
        FunctionKind::StaticInit if f.location.file.ends_with(".py") => "module code",
        FunctionKind::StaticInit => "static initialisation",
    };
    let visibility = if f.visibility == Visibility::Public {
        "public interface"
    } else {
        "internal"
    };
    let mut text = format!("{kind} · {visibility}");
    if f.is_virtual {
        text.push_str(" · virtual");
    }
    if !f.has_body {
        text.push_str(" · declared only");
    }
    text
}

fn call_detail(program: &Program, index: &Index, call: usize) -> Detail {
    let call = &program.calls[call];
    let via = call
        .via
        .map(|slot| format!("  via {}", program.slots[slot].name))
        .unwrap_or_default();
    Detail {
        label: call.kind.label().to_string(),
        text: format!(
            "{} → {}{via}",
            function_title(program, call.caller),
            function_title(program, call.callee)
        ),
        link: Some(focus_on(program, index, call.callee)),
        source: Some(source(program, &call.site)),
        ..Detail::default()
    }
}

fn function_details(program: &Program, index: &Index, function: FunctionId) -> Vec<Detail> {
    let f = &program.functions[function];
    let module = index.module_of[function];
    let mut details = vec![
        Detail::heading(f.qualified.clone()),
        Detail::line("signature", &f.signature),
        Detail::line("kind", &kind_text(program, function)),
        Detail {
            source: Some(source(program, &f.location)),
            ..Detail::line("location", &f.location.short())
        },
        Detail {
            link: Some(ViewRequest::Module {
                path: program.modules[module].path.clone(),
                focus: None,
            }),
            ..Detail::line("module", program.modules[module].display_name())
        },
    ];
    if let Some(outer) = f.enclosing {
        details.push(Detail {
            link: Some(focus_on(program, index, outer)),
            ..Detail::line("written in", &program.functions[outer].qualified)
        });
    }
    for &overrider in &f.overridden_by {
        details.push(Detail {
            link: Some(focus_on(program, index, overrider)),
            source: Some(source(program, &program.functions[overrider].location)),
            ..Detail::line("overridden by", &program.functions[overrider].qualified)
        });
    }
    let mut section = |heading: &str, calls: &[usize], other: &dyn Fn(usize) -> FunctionId| {
        if calls.is_empty() {
            return;
        }
        let mut grouped: BTreeMap<(FunctionId, CallKind), (usize, Location)> = BTreeMap::new();
        for &call in calls {
            let c = &program.calls[call];
            grouped
                .entry((other(call), c.kind))
                .or_insert((0, c.site.clone()))
                .0 += 1;
        }
        details.push(Detail::heading(format!("{heading} ({})", grouped.len())));
        for ((peer, kind), (count, site)) in grouped.into_iter().take(MAX_DETAIL_LINES) {
            let peer_module = index.module_of[peer];
            let mut text = function_title(program, peer);
            if peer_module != module {
                text.push_str(&format!(
                    "  [{}]",
                    program.modules[peer_module].display_name()
                ));
            }
            if count > 1 {
                text.push_str(&format!("  ×{count}"));
            }
            details.push(Detail {
                label: kind.label().to_string(),
                text,
                link: Some(focus_on(program, index, peer)),
                source: Some(source(program, &site)),
                ..Detail::default()
            });
        }
    };
    section("Called by", &index.calls_to[function], &|c| {
        program.calls[c].caller
    });
    section("Calls", &index.calls_from[function], &|c| {
        program.calls[c].callee
    });
    if !index.sites_reaching[function].is_empty() {
        details.push(Detail::heading("Reached through pointers from"));
        for &site in &index.sites_reaching[function] {
            let s = &program.indirect_sites[site];
            details.push(Detail {
                label: s.kind.label().to_string(),
                text: format!("{}  in {}", s.text, function_title(program, s.caller)),
                link: Some(ViewRequest::Pointers {
                    focus: Some(program.slots[s.slot].key.clone()),
                }),
                source: Some(source(program, &s.site)),
                ..Detail::default()
            });
        }
    }
    if !index.taken[function].is_empty() {
        details.push(Detail::heading("Address taken / passed at"));
        for &flow in index.taken[function].iter().take(MAX_DETAIL_LINES) {
            let flow = &program.flows[flow];
            details.push(Detail {
                label: "into".to_string(),
                text: program.slots[flow.to].name.clone(),
                source: flow.site.as_ref().map(|s| source(program, s)),
                ..Detail::default()
            });
        }
    }
    let library_calls = &index.library_calls_from[function];
    if !library_calls.is_empty() {
        details.push(Detail::heading(format!(
            "Libraries called ({})",
            library_calls.len()
        )));
        for &call in library_calls.iter().take(MAX_DETAIL_LINES) {
            let call = &program.library_calls[call];
            details.push(Detail {
                label: program.libraries[call.library].name.clone(),
                text: call.function.clone(),
                source: Some(source(program, &call.site)),
                ..Detail::default()
            });
        }
    }
    details
}

/// A module, with the modules folded into it.
fn module_details(program: &Program, index: &Index, module: ModuleId) -> Vec<Detail> {
    let m = &program.modules[module];
    let mut details = vec![Detail::heading(format!("Module {}", m.display_name()))];
    let folded: Vec<ModuleId> = index.folded_into(module).filter(|&f| f != module).collect();
    if !folded.is_empty() {
        details.push(Detail::heading(format!(
            "Folded in, below its directory ({})",
            folded.len()
        )));
        details.extend(
            folded
                .iter()
                .map(|&f| Detail::line("", program.modules[f].display_name())),
        );
    }
    let files: Vec<&String> = index
        .folded_into(module)
        .flat_map(|f| &program.modules[f].files)
        .collect();
    details.push(Detail::heading(format!("Files ({})", files.len())));
    for file in files {
        let location = Location {
            file: file.clone(),
            line: 1,
            column: 1,
        };
        details.push(Detail {
            source: Some(source(program, &location)),
            ..Detail::line("", file)
        });
    }
    let public: Vec<FunctionId> = index
        .functions_in(module)
        .filter(|&f| is_public(program, f))
        .collect();
    details.push(Detail::heading(format!(
        "Public interface ({})",
        public.len()
    )));
    for function in public {
        details.push(Detail {
            link: Some(focus_on(program, index, function)),
            source: Some(source(program, &program.functions[function].location)),
            ..Detail::line("", &function_title(program, function))
        });
    }
    let mut used_by: BTreeMap<ModuleId, usize> = BTreeMap::new();
    let mut uses: BTreeMap<ModuleId, usize> = BTreeMap::new();
    for function in index.functions_in(module) {
        for &call in &index.calls_to[function] {
            let other = index.module_of[program.calls[call].caller];
            if other != module {
                *used_by.entry(other).or_default() += 1;
            }
        }
        for &call in &index.calls_from[function] {
            let other = index.module_of[program.calls[call].callee];
            if other != module {
                *uses.entry(other).or_default() += 1;
            }
        }
    }
    let includes: Vec<&LibraryInclude> = program
        .library_includes
        .iter()
        .filter(|i| index.shown_as[i.module] == module)
        .filter(|i| !STANDARD_LIBRARIES.contains(&program.libraries[i.library].name.as_str()))
        .collect();
    if !includes.is_empty() {
        details.push(Detail::heading(format!(
            "Libraries {} ({})",
            Words::of(program).included(),
            includes.len()
        )));
        for include in includes.into_iter().take(MAX_DETAIL_LINES) {
            details.push(Detail {
                label: program.libraries[include.library].name.clone(),
                text: include.header.clone(),
                source: Some(source(program, &include.site)),
                ..Detail::default()
            });
        }
    }
    for (heading, peers) in [("Called from", used_by), ("Calls into", uses)] {
        if peers.is_empty() {
            continue;
        }
        details.push(Detail::heading(heading));
        for (peer, count) in peers {
            details.push(Detail {
                link: Some(ViewRequest::Module {
                    path: program.modules[peer].path.clone(),
                    focus: None,
                }),
                ..Detail::line(
                    &format!("{count} calls"),
                    program.modules[peer].display_name(),
                )
            });
        }
    }
    let sites: Vec<_> = program
        .indirect_sites
        .iter()
        .filter(|s| index.module_of[s.caller] == module)
        .collect();
    if !sites.is_empty() {
        details.push(Detail::heading(format!(
            "Indirect calls made here ({})",
            sites.len()
        )));
        for site in sites {
            details.push(Detail {
                label: format!("{} targets", site.targets.len()),
                text: site.text.clone(),
                link: Some(ViewRequest::Pointers {
                    focus: Some(program.slots[site.slot].key.clone()),
                }),
                source: Some(source(program, &site.site)),
                ..Detail::default()
            });
        }
    }
    details
}

fn slot_details(program: &Program, index: &Index, slot: SlotId) -> Vec<Detail> {
    let s = &program.slots[slot];
    let mut details = vec![
        Detail::heading(s.name.clone()),
        Detail::line("kind", s.kind.label()),
    ];
    if let Some(location) = &s.location {
        details.push(Detail {
            source: Some(source(program, location)),
            ..Detail::line("at", &location.short())
        });
    }
    if let Some(owner) = s.owner {
        details.push(Detail {
            link: Some(focus_on(program, index, owner)),
            ..Detail::line("in", &program.functions[owner].qualified)
        });
    }
    if let Some(&site) = index.site_of_slot.get(&slot) {
        details.push(Detail::line(
            "call kind",
            program.indirect_sites[site].kind.label(),
        ));
    }
    details.push(Detail::heading(format!("May hold ({})", s.targets.len())));
    for &target in &s.targets {
        details.push(Detail {
            link: Some(focus_on(program, index, target)),
            source: Some(source(program, &program.functions[target].location)),
            ..Detail::line("", &program.functions[target].qualified)
        });
    }
    let incoming = &index.flows_into[slot];
    if !incoming.is_empty() {
        details.push(Detail::heading("Receives from"));
        for &flow in incoming.iter().take(MAX_DETAIL_LINES) {
            let flow = &program.flows[flow];
            let text = match flow.from {
                FlowSource::Function(f) => format!("&{}", program.functions[f].qualified),
                FlowSource::Slot(other) => program.slots[other].name.clone(),
            };
            details.push(Detail {
                source: flow.site.as_ref().map(|l| source(program, l)),
                ..Detail::line("", &text)
            });
        }
    }
    let outgoing = &index.flows_out_of[slot];
    if !outgoing.is_empty() {
        details.push(Detail::heading("Flows into"));
        for &flow in outgoing.iter().take(MAX_DETAIL_LINES) {
            let flow = &program.flows[flow];
            details.push(Detail {
                source: flow.site.as_ref().map(|l| source(program, l)),
                ..Detail::line("", &program.slots[flow.to].name)
            });
        }
    }
    details
}

impl Detail {
    fn heading(text: impl Into<String>) -> Detail {
        Detail {
            heading: true,
            text: text.into(),
            ..Detail::default()
        }
    }

    fn line(label: &str, text: &str) -> Detail {
        Detail {
            label: label.to_string(),
            text: text.to_string(),
            ..Detail::default()
        }
    }
}

// ----- scene chrome --------------------------------------------------------------------

fn title(program: &Program, request: &ViewRequest) -> String {
    match request {
        ViewRequest::Overview => "Modules".to_string(),
        ViewRequest::Module { path, focus: None } => format!("Module {}", display_path(path)),
        ViewRequest::Module {
            path,
            focus: Some(key),
        } => {
            let name = program
                .function_by_key(key)
                .map(|f| function_title(program, f))
                .unwrap_or_default();
            format!("{name} in {}", display_path(path))
        }
        ViewRequest::Pointers { focus: None } => "Function pointers".to_string(),
        ViewRequest::Pointers { focus: Some(key) } => {
            let name = program
                .slot_by_key(key)
                .map(|s| program.slots[s].name.clone())
                .unwrap_or_default();
            format!("What reaches {name}")
        }
    }
}

fn description(request: &ViewRequest) -> String {
    match request {
        ViewRequest::Overview => {
            "Each box is a module: a directory in C++, a Rust module in Rust. Arrows bundle the calls from one module into another, split by how they dispatch."
        }
        ViewRequest::Module { focus: None, .. } => {
            "Modules calling in on the left, this module's public (orange) and internal (grey) functions in the middle, functions of other modules it calls on the right."
        }
        ViewRequest::Module { focus: Some(_), .. } => {
            "Everything the focused function reaches inside its module, its callers, and where it leaves the module."
        }
        ViewRequest::Pointers { focus: None } => {
            "Functions whose address is taken (left) flowing through variables, fields and parameters into indirect call sites (right)."
        }
        ViewRequest::Pointers { focus: Some(_) } => {
            "Every path by which a function value can arrive at this call site; the functions on the left are its possible targets."
        }
    }
    .to_string()
}

fn display_path(path: &str) -> &str {
    if path.is_empty() { "(root)" } else { path }
}

fn crumbs(program: &Program, request: &ViewRequest) -> Vec<Crumb> {
    match request {
        ViewRequest::Overview => vec![Crumb {
            label: "Modules".into(),
            target: ViewRequest::Overview,
        }],
        ViewRequest::Module { path, focus } => {
            let mut crumbs = vec![
                Crumb {
                    label: "Modules".into(),
                    target: ViewRequest::Overview,
                },
                Crumb {
                    label: display_path(path).into(),
                    target: ViewRequest::Module {
                        path: path.clone(),
                        focus: None,
                    },
                },
            ];
            if let Some(function) = focus.as_ref().and_then(|k| program.function_by_key(k)) {
                crumbs.push(Crumb {
                    label: function_title(program, function),
                    target: request.clone(),
                });
            }
            crumbs
        }
        ViewRequest::Pointers { focus } => {
            let mut crumbs = vec![Crumb {
                label: "Function pointers".into(),
                target: ViewRequest::Pointers { focus: None },
            }];
            if let Some(slot) = focus.as_ref().and_then(|k| program.slot_by_key(k)) {
                crumbs.push(Crumb {
                    label: program.slots[slot].name.clone(),
                    target: request.clone(),
                });
            }
            crumbs
        }
    }
}

/// The module directory tree for the sidebar. A module folded into a
/// utility module is part of that module's entry.
fn navigation(program: &Program, index: &Index, request: &ViewRequest) -> Vec<NavEntry> {
    let current = match request {
        ViewRequest::Module { path, .. } => Some(path.as_str()),
        _ => None,
    };
    let mut order: Vec<ModuleId> = (0..program.modules.len())
        .filter(|&m| index.shown_as[m] == m)
        .collect();
    order.sort_by_key(|&m| {
        program.modules[m]
            .path
            .split('/')
            .map(str::to_string)
            .collect::<Vec<_>>()
    });
    let mut entries = Vec::new();
    let mut listed: HashSet<String> = HashSet::new();
    for module in order {
        let path = &program.modules[module].path;
        let parts: Vec<&str> = if path.is_empty() {
            vec![]
        } else {
            path.split('/').collect()
        };
        for depth in 0..parts.len().saturating_sub(1) {
            let prefix = parts[..=depth].join("/");
            if program.module_by_path(&prefix).is_none() && listed.insert(prefix.clone()) {
                entries.push(NavEntry {
                    depth,
                    label: parts[depth].to_string(),
                    path: prefix,
                    target: None,
                    public: 0,
                    internal: 0,
                    current: false,
                    folded: Vec::new(),
                });
            }
        }
        listed.insert(path.clone());
        let public = index
            .functions_in(module)
            .filter(|&f| is_public(program, f))
            .count();
        entries.push(NavEntry {
            depth: parts.len().saturating_sub(1),
            label: parts.last().map_or("(root)".to_string(), |p| p.to_string()),
            path: path.clone(),
            target: Some(ViewRequest::Module {
                path: path.clone(),
                focus: None,
            }),
            public,
            internal: index.functions_in(module).count() - public,
            current: current == Some(path.as_str()),
            folded: index
                .folded_into(module)
                .filter(|&m| m != module)
                .map(|m| program.modules[m].path.clone())
                .collect(),
        });
    }
    entries
}

/// The indirect calls for the sidebar, and how many were left out: those
/// made in a utility module, unless the view is that module or in focus on
/// the call.
fn site_list(program: &Program, index: &Index, request: &ViewRequest) -> (Vec<SiteEntry>, usize) {
    let (viewed, focus) = match request {
        ViewRequest::Module { path, .. } => (program.module_by_path(path), None),
        ViewRequest::Pointers { focus: Some(key) } => (None, Some(key.as_str())),
        _ => (None, None),
    };
    let mut hidden = 0;
    let mut sites = Vec::new();
    for site in &program.indirect_sites {
        let key = &program.slots[site.slot].key;
        let current = focus == Some(key.as_str());
        let module = index.module_of[site.caller];
        if index.utilities.contains(&module) && viewed != Some(module) && !current {
            hidden += 1;
            continue;
        }
        sites.push(SiteEntry {
            text: site.text.clone(),
            location: site.site.short(),
            kind: site.kind.label().to_string(),
            targets: site.targets.len(),
            target: ViewRequest::Pointers {
                focus: Some(key.clone()),
            },
            current,
        });
    }
    (sites, hidden)
}

fn status(program: &Program) -> Status {
    Status {
        busy: false,
        message: String::new(),
        generation: program.generation,
        updated: None,
        modules: program.modules.len(),
        functions: program.functions.len(),
        calls: program.calls.len(),
        indirect_sites: program.indirect_sites.len(),
        open_sites: program
            .indirect_sites
            .iter()
            .filter(|s| s.targets.is_empty())
            .count(),
        errors: program.diagnostics.len(),
    }
}

fn diagnostic_line(diagnostic: &crate::model::Diagnostic) -> String {
    match &diagnostic.location {
        Some(location) => format!("{}: {}", location.short(), diagnostic.message),
        None => diagnostic.message.clone(),
    }
}
