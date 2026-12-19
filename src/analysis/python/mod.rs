//! Parses a Python project's sources with tree-sitter into raw facts.
//!
//! Modules: a package, a directory with `__init__.py`, is a module, with the
//! files of directories inside it that have none. Files outside every
//! package belong to the root module. A module is named after its import
//! name: `pantry/kitchen` for `pantry.kitchen`, wherever it is (`src/…`).
//!
//! Public interface: with an `__all__` in a package's `__init__.py`, the
//! names listed there and the public names of the submodules listed there;
//! without one, the names of the `__init__.py` and of its submodules not
//! starting with `_`. Methods of public classes are public unless their name
//! starts with `_` (`__dunder__` methods are public). Files outside packages
//! export what they define.
//!
//! Calls are resolved from what names are bound to, and from the classes of
//! objects where constructor calls, annotations and `self` tell: project
//! functions and classes make direct calls, methods of objects of known class
//! virtual ones, methods of objects of unknown class dependent calls to every
//! project method of that name. Function values in variables, parameters,
//! attributes and containers make indirect calls. Imported libraries and
//! built-ins make library calls; a project function handed to one is called
//! on the caller's behalf.
//!
//! The analysis runs in steps over all files, in this order ([`Workspace::facts`]):
//! - `layout`      where each file belongs: module, import name, package
//! - `outline`     functions, classes, parameters, assigned names, `__all__`;
//!   `imports` what import statements bind
//! - `classes`     bases, method order and overrides
//! - `visibility`  what packages export, so which functions are public
//! - `annotations` the classes type annotations name
//! - `walk`        statements, three times: twice to let types settle across
//!   files, then to record; `names` resolves names and slots, `eval`
//!   expressions and `calls` calls
//! - `record`      calls and flows as facts, and the facts of the project
//!
//! `builtins` lists what Python itself provides.
//!
//! Keys follow `facts`: functions `py:<module>.<qualified name>`, lambdas
//! `<enclosing key>@λ<line offset>:<column>`, module code
//! `py:<module>.[module code]`; slots `V|<function key>|<name>` for locals,
//! `V|py:<module>.<name>` for module variables and
//! `F|py:<module>.<Class>.<name>` for attributes.

mod annotations;
mod builtins;
mod calls;
mod classes;
mod eval;
mod imports;
mod layout;
mod names;
mod outline;
mod record;
mod visibility;
mod walk;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use tree_sitter::{LanguageError, Node, Parser, Tree};

use super::facts::{
    Access, CallFact, Callee, FlowFact, FnFact, FnKind, IndirectKind, LibraryCallFact,
    LibraryIncludeFact, Loc, SlotFact, SlotKindFact, TuFacts, Val,
};
use super::pyproject::Declared;

/// At most this many types are kept per expression or slot.
const MAX_TYPES: usize = 16;

/// The parsed sources of a Python project.
pub struct Workspace {
    root: PathBuf,
    /// Relative path → source.
    files: BTreeMap<String, Source>,
    parse_seconds: f64,
}

struct Source {
    text: String,
    tree: Tree,
}

impl Workspace {
    pub fn new(root: PathBuf) -> Self {
        Workspace {
            root,
            files: BTreeMap::new(),
            parse_seconds: 0.0,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Takes in `files` (absolute paths below the root): parses those that
    /// are new or changed and forgets those no longer listed. Returns how
    /// many were parsed.
    pub fn refresh(&mut self, files: &[PathBuf]) -> usize {
        let started = Instant::now();
        let mut listed = BTreeSet::new();
        let mut changed = Vec::new();
        for path in files {
            let Ok(relative) = path.strip_prefix(&self.root) else {
                continue;
            };
            let relative = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            listed.insert(relative.clone());
            if self.files.get(&relative).is_none_or(|s| s.text != text) {
                changed.push((relative, text));
            }
        }
        self.files.retain(|relative, _| listed.contains(relative));
        let parsed = match parse_all(&changed) {
            Ok(parsed) => parsed,
            Err(e) => {
                crate::warn!("cannot load the Python grammar: {e}");
                return 0;
            }
        };
        let mut count = 0;
        for ((relative, text), tree) in changed.into_iter().zip(parsed) {
            if let Some(tree) = tree {
                self.files.insert(relative, Source { text, tree });
                count += 1;
            }
        }
        self.parse_seconds = started.elapsed().as_secs_f64();
        count
    }

    /// The facts of the whole project.
    pub fn facts(&self, declared: &Declared) -> TuFacts {
        let started = Instant::now();
        let mut analysis = Analysis::new(&self.files, declared);
        analysis.outline();
        analysis.link_classes();
        analysis.visibility();
        analysis.annotations();
        for pass in 0..3 {
            analysis.record = pass == 2;
            analysis.walk_all();
        }
        let mut facts = analysis.finish();
        facts.main_file = self.root.clone();
        facts.parse_seconds = self.parse_seconds + started.elapsed().as_secs_f64();
        facts
    }
}

/// Parses the sources, on one thread per core; the trees come back in order.
fn parse_all(sources: &[(String, String)]) -> Result<Vec<Option<Tree>>, LanguageError> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, sources.len().max(1));
    let next = AtomicUsize::new(0);
    let mut trees: Vec<Option<Tree>> = (0..sources.len()).map(|_| None).collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                let next = &next;
                scope.spawn(move || {
                    let mut parser = Parser::new();
                    parser.set_language(&tree_sitter_python::LANGUAGE.into())?;
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some((_, text)) = sources.get(i) else {
                            break;
                        };
                        done.push((i, parser.parse(text, None)));
                    }
                    Ok(done)
                })
            })
            .collect();
        for worker in workers {
            let done = worker
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
            for (i, tree) in done {
                trees[i] = tree;
            }
        }
        Ok(trees)
    })
}

type FileId = usize;
type FnId = usize;
type ClassId = usize;

/// What a name is bound to, where that is known before running anything.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Binding {
    Function(FnId),
    Class(ClassId),
    /// A project module.
    Module(FileId),
    /// A directory of project modules without `__init__.py`.
    Package(String),
    /// A library module, function or class: library, dotted path.
    Lib(String, String),
    /// `from module import name`, resolved when used.
    From(FileId, String),
}

/// A piece of `__all__`: a name, or the `__all__` of what a name binds.
#[derive(Debug, Clone)]
enum AllPart {
    Name(String),
    Of(String),
}

#[derive(Debug, Clone)]
enum Star {
    Project(FileId),
    Lib(String, String),
}

struct File<'t> {
    relative: String,
    src: &'t str,
    root: Node<'t>,
    /// Import name: `pantry.kitchen.stove`; `pantry.kitchen` for its
    /// `__init__.py`; the path from the root (`scripts.tool`) outside
    /// packages.
    dotted: String,
    /// The package relative imports start from; none outside packages.
    package: Option<String>,
    /// The directory of a file outside packages: its sibling modules can be
    /// imported by name.
    script_dir: Option<String>,
    /// The module (graph) path.
    module: String,
    /// The first part of the path inside its module: the submodule it
    /// is, or is in; empty for `__init__.py`.
    submodule: String,
    is_init: bool,
    /// The `__init__.py` of its module.
    init: Option<String>,
    bindings: HashMap<String, Binding>,
    /// Names assigned at module level.
    assigned: HashSet<String>,
    all: Option<Vec<AllPart>>,
    stars: Vec<Star>,
    init_key: String,
}

#[derive(Debug, Clone, Default)]
struct Local {
    param: Option<usize>,
    var: bool,
    is_self: bool,
    binding: Option<Binding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParamKind {
    Plain,
    Args,
    Kwargs,
}

struct Param<'t> {
    name: String,
    kind: ParamKind,
    annotation: Option<Node<'t>>,
    default: Option<Node<'t>>,
    loc: Loc,
}

struct Func<'t> {
    key: String,
    name: String,
    qualified: String,
    signature: String,
    kind: FnKind,
    file: FileId,
    node: Node<'t>,
    loc: Loc,
    params: Vec<Param<'t>>,
    class: Option<ClassId>,
    enclosing: Option<FnId>,
    locals: HashMap<String, Local>,
    globals: HashSet<String>,
    nonlocals: HashSet<String>,
    is_static: bool,
    is_classmethod: bool,
    is_property: bool,
    is_abstract: bool,
    stub: Stub,
    returns: Option<Node<'t>>,
    public: bool,
    is_virtual: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stub {
    /// A body that does something.
    No,
    /// `...`, `pass` or only a docstring.
    Empty,
    /// `raise NotImplementedError`.
    NotImplemented,
}

struct Class<'t> {
    name: String,
    qualified: String,
    file: FileId,
    loc: Loc,
    base_nodes: Vec<Node<'t>>,
    outer: Option<ClassId>,
    enclosing: Option<FnId>,
    methods: HashMap<String, FnId>,
    /// Attributes assigned in the class body or through `self`, and where
    /// first.
    attrs: BTreeMap<String, Loc>,
    /// Class-level annotations: `name: Type`.
    annotations: Vec<(String, Node<'t>)>,
    bases: Vec<ClassId>,
    mro: Vec<ClassId>,
    protocol: bool,
    public: bool,
}

/// What an expression's value may be.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Ty {
    Module(FileId),
    Package(String),
    Class(ClassId),
    Instance(ClassId),
    Function(FnId),
    /// An instance method read from its class: the call passes the object.
    Unbound(FnId),
    /// A method bound to an object; `true` when the object may be of a
    /// subclass.
    Method(FnId, bool),
    /// `super()` in this class; `true` for an instance.
    Super(ClassId, bool),
    /// A library module, function or class: library, dotted path.
    Lib(String, String),
    /// An object from a library: library, what it came from.
    LibValue(String, String),
    /// A built-in function or type.
    Builtin(String),
    /// Something callable (`Callable[…]` annotations).
    Callable,
}

#[derive(Debug, Clone, Default)]
struct Eval {
    tys: Vec<Ty>,
    vals: Vec<Val>,
}

impl Eval {
    fn add(&mut self, other: Eval) {
        add_tys(&mut self.tys, other.tys);
        for v in other.vals {
            if !self.vals.contains(&v) {
                self.vals.push(v);
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.tys.is_empty() && self.vals.is_empty()
    }

    fn slots(&self) -> Vec<String> {
        self.vals
            .iter()
            .filter_map(|v| match v {
                Val::Slot(s) => Some(s.clone()),
                Val::Func(_) => None,
            })
            .collect()
    }
}

fn add_tys(into: &mut Vec<Ty>, tys: Vec<Ty>) {
    for ty in tys {
        if into.len() >= MAX_TYPES {
            return;
        }
        if !into.contains(&ty) {
            into.push(ty);
        }
    }
}

#[derive(Debug, Clone)]
enum Frame {
    Module(FileId),
    Class(ClassId),
    Function(FnId),
    Lambda {
        key: String,
        params: Vec<String>,
    },
    /// A lambda handed to a library: its body is part of the function
    /// around it, its parameters hold nothing known.
    Folded {
        params: Vec<String>,
    },
}

struct Owner {
    key: String,
    line: u32,
}

#[derive(Clone, Copy)]
enum Scope {
    Module,
    Class(ClassId),
    Function(FnId),
}

struct Analysis<'t> {
    declared: &'t Declared,
    files: Vec<File<'t>>,
    by_relative: HashMap<String, FileId>,
    by_dotted: HashMap<String, FileId>,
    /// Dotted names that are a directory of project modules.
    packages: HashSet<String>,
    funcs: Vec<Func<'t>>,
    classes: Vec<Class<'t>>,
    fn_of_node: HashMap<(FileId, usize), FnId>,
    class_of_node: HashMap<(FileId, usize), ClassId>,
    keys: HashSet<String>,
    /// Transitive overriders of each overridden method.
    overriders: HashMap<FnId, Vec<FnId>>,
    /// Transitive subclasses.
    subclasses: HashMap<ClassId, Vec<ClassId>>,
    /// Methods by name, without `__dunder__` ones.
    methods_by_name: HashMap<String, Vec<FnId>>,
    /// Attributes assigned from outside their class.
    extra_attrs: HashSet<(ClassId, String)>,
    /// What each module exports.
    exported: Vec<BTreeSet<String>>,
    slot_tys: HashMap<String, Vec<Ty>>,
    // ----- walking
    record: bool,
    file: FileId,
    frames: Vec<Frame>,
    owners: Vec<Owner>,
    facts: TuFacts,
    slots: HashSet<String>,
    lambdas: HashSet<String>,
    used_inits: BTreeSet<FileId>,
    includes: HashSet<(FileId, String)>,
}

// ----- tree helpers ------------------------------------------------------------

fn named<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|c| c.kind() != "comment")
        .collect()
}

fn fields<'t>(node: Node<'t>, name: &str) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children_by_field_name(name, &mut cursor).collect()
}

fn field<'t>(node: Node<'t>, name: &str) -> Option<Node<'t>> {
    node.child_by_field_name(name)
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn last_segment(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

fn is_dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

fn is_private(name: &str) -> bool {
    name.starts_with('_') && !is_dunder(name)
}

/// `a.b` → `a`; `a` → `` (`None` for the root).
fn parent_dir(dir: &str) -> Option<&str> {
    if dir.is_empty() {
        None
    } else {
        Some(dir.rsplit_once('/').map_or("", |(parent, _)| parent))
    }
}

/// `dir/name`, or `name` in the root.
fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn split_file(relative: &str) -> (&str, &str) {
    relative.rsplit_once('/').unwrap_or(("", relative))
}

impl Func<'_> {
    /// The name the function is defined with.
    fn name_only(&self) -> String {
        last_segment(&self.qualified).to_string()
    }
}
