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
//! Keys follow `facts`: functions `py:<module>.<qualified name>`, lambdas
//! `<enclosing key>@λ<line offset>:<column>`, module code
//! `py:<module>.[module code]`; slots `V|<function key>|<name>` for locals,
//! `V|py:<module>.<name>` for module variables and
//! `F|py:<module>.<Class>.<name>` for attributes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use tree_sitter::{Node, Parser, Tree};

use super::facts::{
    Access, CallFact, Callee, FlowFact, FnFact, FnKind, IndirectKind, LibraryCallFact,
    LibraryIncludeFact, Loc, SlotFact, SlotKindFact, TuFacts, Val,
};
use super::pyproject::Declared;

/// Top-level modules of the standard library (CPython 3.13, and those
/// removed in recent versions).
const STDLIB: &str = "__future__ _thread abc aifc antigravity argparse array ast asynchat asyncio asyncore \
    atexit audioop base64 bdb binascii bisect builtins bz2 cProfile calendar cgi cgitb \
    chunk cmath cmd code codecs codeop collections colorsys compileall concurrent \
    configparser contextlib contextvars copy copyreg crypt csv ctypes curses dataclasses \
    datetime dbm decimal difflib dis distutils doctest email encodings ensurepip enum \
    errno faulthandler fcntl filecmp fileinput fnmatch fractions ftplib functools gc \
    genericpath getopt getpass gettext glob graphlib grp gzip hashlib heapq hmac html http \
    idlelib imaplib imghdr imp importlib inspect io ipaddress itertools json keyword \
    lib2to3 linecache locale logging lzma mailbox mailcap marshal math mimetypes mmap \
    modulefinder msilib msvcrt multiprocessing netrc nis nntplib nt ntpath nturl2path \
    numbers opcode operator optparse os ossaudiodev pathlib pdb pickle pickletools pipes \
    pkgutil platform plistlib poplib posix posixpath pprint profile pstats pty pwd \
    py_compile pyclbr pydoc pydoc_data pyexpat queue quopri random re readline reprlib \
    resource rlcompleter runpy sched secrets select selectors shelve shlex shutil signal \
    site smtpd smtplib sndhdr socket socketserver spwd sqlite3 sre_compile sre_constants \
    sre_parse ssl stat statistics string stringprep struct subprocess sunau symtable sys \
    sysconfig syslog tabnanny tarfile telnetlib tempfile termios textwrap this threading \
    time timeit tkinter token tokenize tomllib trace traceback tracemalloc tty turtle \
    turtledemo types typing unicodedata unittest urllib uu uuid venv warnings wave weakref \
    webbrowser winreg winsound wsgiref xdrlib xml xmlrpc zipapp zipfile zipimport zlib \
    zoneinfo";

/// Built-in functions and types.
const BUILTINS: &str = "abs aiter all anext any ascii bin bool breakpoint bytearray bytes callable chr \
    classmethod compile complex delattr dict dir divmod enumerate eval exec exit filter \
    float format frozenset getattr globals hasattr hash help hex id input int isinstance \
    issubclass iter len list locals map max memoryview min next object oct open ord pow \
    print property quit range repr reversed round set setattr slice sorted staticmethod \
    str sum super tuple type vars zip __import__ NotImplemented Ellipsis";

/// Methods of the built-in types `str`, `bytes`, `list`, `dict`, `set` and
/// `tuple`: called on an object of unknown type, they are taken for these.
const VALUE_METHODS: &str = "add append capitalize casefold center clear copy count decode difference \
    difference_update discard encode endswith expandtabs extend find format format_map \
    fromkeys get index insert intersection intersection_update isalnum isalpha isascii \
    isdecimal isdigit isdisjoint isidentifier islower isnumeric isprintable isspace \
    issubset issuperset istitle isupper items join keys ljust lower lstrip partition pop \
    popitem remove removeprefix removesuffix replace reverse rfind rindex rjust rpartition \
    rsplit rstrip setdefault sort split splitlines startswith strip swapcase \
    symmetric_difference symmetric_difference_update title translate union update upper \
    values zfill";

/// Container methods that store their arguments in the container.
const INSERTS: &str =
    "append extend insert add update setdefault appendleft extendleft put put_nowait";

/// Container methods that hand out what the container holds.
const GETTERS: &str = "get pop popleft popitem setdefault values items copy get_nowait";

/// Library functions that hand their arguments back (wrapped) instead of
/// calling them.
const WRAPPERS: &str = "partial partialmethod wraps cast copy deepcopy list tuple set frozenset dict sorted \
    reversed iter next chain OrderedDict defaultdict deque ChainMap MappingProxyType field \
    staticmethod classmethod property cached_property cache lru_cache";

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
        let mut parser = Parser::new();
        if let Err(e) = parser.set_language(&tree_sitter_python::LANGUAGE.into()) {
            crate::warn!("cannot load the Python grammar: {e}");
            return 0;
        }
        let mut count = 0;
        for (relative, text) in changed {
            if let Some(tree) = parser.parse(&text, None) {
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

/// Whether `name` is one of the whitespace-separated words of `list`.
fn listed(list: &str, name: &str) -> bool {
    list.split_whitespace().any(|w| w == name)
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

fn elide(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max - 1).collect::<String>())
    }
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

fn is_builtin(name: &str) -> bool {
    listed(BUILTINS, name)
        || (name.starts_with(|c: char| c.is_ascii_uppercase())
            && [
                "Error",
                "Exception",
                "Warning",
                "Exit",
                "Interrupt",
                "Iteration",
            ]
            .iter()
            .any(|s| name.ends_with(s)))
}

impl<'t> Analysis<'t> {
    fn new(sources: &'t BTreeMap<String, Source>, declared: &'t Declared) -> Self {
        let is_package = |dir: &str| sources.contains_key(&join(dir, "__init__.py"));
        let to_dotted = |path: &str| -> String {
            let path = path.strip_suffix(".py").unwrap_or(path);
            let path = path.strip_suffix("__init__").unwrap_or(path);
            path.trim_end_matches('/').replace('/', ".")
        };
        let mut files = Vec::new();
        let mut by_relative = HashMap::new();
        let mut by_dotted: HashMap<String, FileId> = HashMap::new();
        let mut packages = HashSet::new();
        for (relative, source) in sources {
            let (dir, name) = split_file(relative);
            let is_init = name == "__init__.py";
            // The package the file is in, and the directory its top package
            // is in: import names start there.
            let mut module_dir = Some(dir);
            while let Some(d) = module_dir.filter(|d| !is_package(d)) {
                module_dir = parent_dir(d);
            }
            let (dotted, module, submodule) = match module_dir {
                Some(m) => {
                    let mut top = m;
                    while let Some(p) = parent_dir(top).filter(|p| is_package(p)) {
                        top = p;
                    }
                    let base = parent_dir(top).unwrap_or("");
                    let strip = |path: &'t str| {
                        path.strip_prefix(base)
                            .map_or(path, |p| p.trim_start_matches('/'))
                    };
                    let dotted = to_dotted(strip(relative));
                    let rest = relative[m.len()..].trim_start_matches('/');
                    let first = rest.split('/').next().unwrap_or(rest);
                    let submodule = if is_init && m == dir { "" } else { first };
                    let submodule = submodule.strip_suffix(".py").unwrap_or(submodule);
                    (
                        dotted,
                        to_dotted(strip(m)).replace('.', "/"),
                        submodule.to_string(),
                    )
                }
                None => (to_dotted(relative), String::new(), String::new()),
            };
            let id = files.len();
            if module_dir.is_some() {
                by_dotted.entry(dotted.clone()).or_insert(id);
                let parts: Vec<&str> = dotted.split('.').collect();
                packages.extend((1..parts.len()).map(|n| parts[..n].join(".")));
            }
            let package = module_dir.map(|_| match dotted.rsplit_once('.') {
                _ if is_init => dotted.clone(),
                Some((parent, _)) => parent.to_string(),
                None => String::new(),
            });
            by_relative.insert(relative.clone(), id);
            files.push(File {
                relative: relative.clone(),
                src: &source.text,
                root: source.tree.root_node(),
                init_key: format!("py:{dotted}.[module code]"),
                dotted,
                package,
                script_dir: module_dir.is_none().then(|| dir.to_string()),
                module,
                submodule,
                is_init,
                init: module_dir.map(|m| join(m, "__init__.py")),
                bindings: HashMap::new(),
                assigned: HashSet::new(),
                all: None,
                stars: Vec::new(),
            });
        }
        for (id, file) in files.iter().enumerate() {
            by_dotted.entry(to_dotted(&file.relative)).or_insert(id);
        }
        Analysis {
            declared,
            files,
            by_relative,
            by_dotted,
            packages,
            funcs: Vec::new(),
            classes: Vec::new(),
            fn_of_node: HashMap::new(),
            class_of_node: HashMap::new(),
            keys: HashSet::new(),
            overriders: HashMap::new(),
            subclasses: HashMap::new(),
            methods_by_name: HashMap::new(),
            extra_attrs: HashSet::new(),
            exported: Vec::new(),
            slot_tys: HashMap::new(),
            record: false,
            file: 0,
            frames: Vec::new(),
            owners: Vec::new(),
            facts: TuFacts::default(),
            slots: HashSet::new(),
            lambdas: HashSet::new(),
            used_inits: BTreeSet::new(),
            includes: HashSet::new(),
        }
    }

    fn text(&self, file: FileId, node: Node) -> &'t str {
        let src: &'t str = self.files[file].src;
        src.get(node.byte_range()).unwrap_or("")
    }

    fn loc_in(&self, file: FileId, node: Node) -> Loc {
        let p = node.start_position();
        Loc {
            file: self.files[file].relative.clone(),
            line: p.row as u32 + 1,
            column: p.column as u32 + 1,
        }
    }

    fn loc(&self, node: Node) -> Loc {
        self.loc_in(self.file, node)
    }

    fn library_of(&self, dotted: &str) -> String {
        let top = dotted.split('.').next().unwrap_or(dotted);
        if listed(STDLIB, top) {
            "std".to_string()
        } else {
            self.declared.library_of(dotted)
        }
    }

    // ----- outline -----------------------------------------------------------

    fn outline(&mut self) {
        for file in 0..self.files.len() {
            let root = self.files[file].root;
            let prefix = self.files[file].dotted.clone();
            self.outline_children(file, root, Scope::Module, &prefix, None);
            if root.has_error()
                && let Some((node, missing)) = first_error(root)
            {
                let message = if missing {
                    format!("syntax error: missing {}", node.kind())
                } else {
                    "syntax error".to_string()
                };
                let loc = self.loc_in(file, node);
                self.facts.diagnostics.push((Some(loc), message));
            }
        }
        for (f, func) in self.funcs.iter().enumerate() {
            if func.class.is_some() && !is_dunder(&func.name_only()) {
                self.methods_by_name
                    .entry(func.name_only())
                    .or_default()
                    .push(f);
            }
        }
        self.exported = (0..self.files.len()).map(|f| self.exports(f, 0)).collect();
    }

    fn outline_children(
        &mut self,
        file: FileId,
        node: Node<'t>,
        scope: Scope,
        prefix: &str,
        enclosing: Option<FnId>,
    ) {
        for child in named(node) {
            self.outline_node(file, child, scope, prefix, enclosing);
        }
    }

    fn outline_node(
        &mut self,
        file: FileId,
        node: Node<'t>,
        scope: Scope,
        prefix: &str,
        enclosing: Option<FnId>,
    ) {
        match node.kind() {
            "function_definition" => {
                self.outline_function(file, node, Vec::new(), scope, prefix, enclosing)
            }
            "class_definition" => {
                self.outline_class(file, node, Vec::new(), scope, prefix, enclosing)
            }
            "decorated_definition" => {
                let decorators: Vec<Node<'t>> = named(node)
                    .into_iter()
                    .filter(|c| c.kind() == "decorator")
                    .collect();
                if let Some(definition) = field(node, "definition") {
                    for decorator in &decorators {
                        self.outline_children(file, *decorator, scope, prefix, enclosing);
                    }
                    match definition.kind() {
                        "function_definition" => self.outline_function(
                            file, definition, decorators, scope, prefix, enclosing,
                        ),
                        "class_definition" => self
                            .outline_class(file, definition, decorators, scope, prefix, enclosing),
                        _ => {}
                    }
                }
            }
            "lambda" => {}
            "import_statement" | "import_from_statement" => self.outline_import(file, node, scope),
            "global_statement" | "nonlocal_statement" => {
                if let Scope::Function(f) = scope {
                    let global = node.kind() == "global_statement";
                    for name in named(node) {
                        let name = self.text(file, name).to_string();
                        if global {
                            self.funcs[f].globals.insert(name.clone());
                            self.files[file].assigned.insert(name);
                        } else {
                            self.funcs[f].nonlocals.insert(name);
                        }
                    }
                }
            }
            "assignment" => {
                let mut targets = Vec::new();
                let mut current = node;
                loop {
                    if let Some(left) = field(current, "left") {
                        targets.push(left);
                    }
                    match field(current, "right") {
                        Some(right) if right.kind() == "assignment" => current = right,
                        Some(right) => {
                            self.outline_node(file, right, scope, prefix, enclosing);
                            break;
                        }
                        None => break,
                    }
                }
                for target in &targets {
                    self.declare(file, *target, scope);
                }
                let annotation = field(node, "type");
                if let (Scope::Class(c), Some(annotation), [target]) =
                    (scope, annotation, targets.as_slice())
                    && target.kind() == "identifier"
                {
                    let name = self.text(file, *target).to_string();
                    self.classes[c].annotations.push((name, annotation));
                }
                if matches!(scope, Scope::Module)
                    && let [target] = targets.as_slice()
                    && self.text(file, *target) == "__all__"
                    && let Some(right) = field(current, "right")
                {
                    let parts = self.all_parts(file, right);
                    self.files[file].all = Some(parts);
                }
            }
            "augmented_assignment" => {
                if let Some(left) = field(node, "left") {
                    self.declare(file, left, scope);
                    if matches!(scope, Scope::Module)
                        && self.text(file, left) == "__all__"
                        && let Some(right) = field(node, "right")
                    {
                        let parts = self.all_parts(file, right);
                        self.files[file]
                            .all
                            .get_or_insert_with(Vec::new)
                            .extend(parts);
                    }
                }
                if let Some(right) = field(node, "right") {
                    self.outline_node(file, right, scope, prefix, enclosing);
                }
            }
            "for_statement" | "for_in_clause" => {
                if let Some(left) = field(node, "left") {
                    self.declare(file, left, scope);
                }
                self.outline_children(file, node, scope, prefix, enclosing);
            }
            "as_pattern" => {
                if let Some(alias) = field(node, "alias") {
                    self.declare(file, alias, scope);
                }
                self.outline_children(file, node, scope, prefix, enclosing);
            }
            "named_expression" => {
                if let Some(name) = field(node, "name") {
                    self.declare(file, name, scope);
                }
                self.outline_children(file, node, scope, prefix, enclosing);
            }
            _ => self.outline_children(file, node, scope, prefix, enclosing),
        }
    }

    /// Records that a target is assigned in `scope`.
    fn declare(&mut self, file: FileId, target: Node<'t>, scope: Scope) {
        match target.kind() {
            "identifier" => {
                let name = self.text(file, target).to_string();
                match scope {
                    Scope::Module => {
                        self.files[file].assigned.insert(name);
                    }
                    Scope::Class(c) => {
                        let loc = self.loc_in(file, target);
                        self.classes[c].attrs.entry(name).or_insert(loc);
                    }
                    Scope::Function(f) => {
                        if self.funcs[f].globals.contains(&name) {
                            self.files[file].assigned.insert(name);
                        } else {
                            self.funcs[f].locals.entry(name).or_default().var = true;
                        }
                    }
                }
            }
            "attribute" => {
                // `self.x = …` declares an attribute of the class.
                if let Scope::Function(f) = scope
                    && let Some(c) = self.funcs[f].class
                    && let Some(object) = field(target, "object")
                    && object.kind() == "identifier"
                    && let Some(attribute) = field(target, "attribute")
                {
                    let object = self.text(file, object);
                    let is_self = self.funcs[f].locals.get(object).is_some_and(|l| l.is_self);
                    if is_self {
                        let name = self.text(file, attribute).to_string();
                        let loc = self.loc_in(file, attribute);
                        self.classes[c].attrs.entry(name).or_insert(loc);
                    }
                }
            }
            "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "tuple"
            | "list"
            | "expression_list"
            | "parenthesized_expression"
            | "list_splat_pattern"
            | "list_splat"
            | "as_pattern_target" => {
                for child in named(target) {
                    self.declare(file, child, scope);
                }
            }
            _ => {}
        }
    }

    fn all_parts(&self, file: FileId, node: Node<'t>) -> Vec<AllPart> {
        match node.kind() {
            "list" | "tuple" | "set" | "parenthesized_expression" | "expression_list" => {
                named(node)
                    .into_iter()
                    .flat_map(|c| self.all_parts(file, c))
                    .collect()
            }
            "string" => {
                let content: String = named(node)
                    .into_iter()
                    .filter(|c| c.kind() == "string_content")
                    .map(|c| self.text(file, c))
                    .collect();
                vec![AllPart::Name(content)]
            }
            "binary_operator" => named(node)
                .into_iter()
                .flat_map(|c| self.all_parts(file, c))
                .collect(),
            "attribute"
                if field(node, "attribute").is_some_and(|a| self.text(file, a) == "__all__") =>
            {
                field(node, "object")
                    .map(|o| vec![AllPart::Of(self.text(file, o).to_string())])
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    fn bind(&mut self, file: FileId, scope: Scope, name: String, binding: Binding) {
        match scope {
            Scope::Module => {
                self.files[file].bindings.insert(name, binding);
            }
            Scope::Class(_) => {}
            Scope::Function(f) => {
                self.funcs[f].locals.entry(name).or_default().binding = Some(binding);
            }
        }
    }

    fn include(&mut self, file: FileId, node: Node<'t>, library: &str, header: &str) {
        if self.includes.insert((file, library.to_string())) {
            let site = self.loc_in(file, node);
            self.facts.library_includes.push(LibraryIncludeFact {
                site,
                library: library.to_string(),
                header: header.to_string(),
                found: true,
            });
        }
    }

    fn outline_import(&mut self, file: FileId, node: Node<'t>, scope: Scope) {
        // A library module: bound to `name`, imported in `file`.
        let library = |this: &mut Self, dotted: &str, path: String| {
            let library = this.library_of(dotted);
            this.include(file, node, &library, dotted);
            Binding::Lib(library, path)
        };
        if node.kind() == "import_statement" {
            for name in fields(node, "name") {
                let (dotted, alias) = match name.kind() {
                    "aliased_import" => (field(name, "name"), field(name, "alias")),
                    _ => (Some(name), None),
                };
                let Some(dotted) = dotted.map(|d| self.text(file, d)) else {
                    continue;
                };
                let top = dotted.split('.').next().unwrap_or(dotted);
                // `import a.b` binds `a`; `import a.b as c` binds `a.b`.
                let (bound, path) = match alias {
                    Some(alias) => (self.text(file, alias), dotted),
                    None => (top, top),
                };
                let binding = match self.resolve_module(file, dotted) {
                    Some(_) => self.resolve_module(file, path),
                    None => Some(library(self, dotted, path.to_string())),
                };
                if let Some(binding) = binding {
                    self.bind(file, scope, bound.to_string(), binding);
                }
            }
            return;
        }
        // from … import …
        let Some(module_node) = field(node, "module_name") else {
            return;
        };
        let text = self.text(file, module_node);
        let level = text.chars().take_while(|c| *c == '.').count();
        let dotted = if level > 0 {
            let Some(package) = self.files[file].package.clone() else {
                return;
            };
            let mut parts: Vec<&str> = package.split('.').filter(|p| !p.is_empty()).collect();
            parts.truncate(parts.len() + 1 - level.min(parts.len() + 1));
            parts.extend(Some(text[level..].trim()).filter(|r| !r.is_empty()));
            parts.join(".")
        } else {
            text.to_string()
        };
        let names: Vec<(String, String)> = fields(node, "name")
            .into_iter()
            .filter_map(|name| {
                let (name, alias) = match name.kind() {
                    "aliased_import" => (field(name, "name")?, field(name, "alias")?),
                    _ => (name, name),
                };
                Some((
                    self.text(file, name).to_string(),
                    self.text(file, alias).to_string(),
                ))
            })
            .collect();
        let star = named(node).iter().any(|c| c.kind() == "wildcard_import");
        match self.resolve_module(file, &dotted) {
            Some(Binding::Module(m)) => {
                for (name, alias) in names {
                    self.bind(file, scope, alias, Binding::From(m, name));
                }
                if star {
                    self.files[file].stars.push(Star::Project(m));
                }
            }
            Some(Binding::Package(package)) => {
                for (name, alias) in names {
                    if let Some(binding) = self.resolve_module(file, &format!("{package}.{name}")) {
                        self.bind(file, scope, alias, binding);
                    }
                }
            }
            Some(_) => {}
            None if level > 0 || dotted.is_empty() || dotted == "__future__" => {}
            None => {
                for (name, alias) in names {
                    let binding = library(self, &dotted, format!("{dotted}.{name}"));
                    self.bind(file, scope, alias, binding);
                }
                if star {
                    let library = self.library_of(&dotted);
                    self.include(file, node, &library, &dotted);
                    self.files[file].stars.push(Star::Lib(library, dotted));
                }
            }
        }
    }

    /// The project module (or directory of modules) `dotted` names, seen
    /// from `file`.
    fn resolve_module(&self, file: FileId, dotted: &str) -> Option<Binding> {
        if dotted.is_empty() {
            return None;
        }
        if let Some(dir) = &self.files[file].script_dir {
            let path = dotted.replace('.', "/");
            let path = if dir.is_empty() {
                path
            } else {
                format!("{dir}/{path}")
            };
            for candidate in [format!("{path}.py"), format!("{path}/__init__.py")] {
                if let Some(&id) = self.by_relative.get(&candidate) {
                    return Some(Binding::Module(id));
                }
            }
        }
        if let Some(&id) = self.by_dotted.get(dotted) {
            return Some(Binding::Module(id));
        }
        if self.packages.contains(dotted) {
            return Some(Binding::Package(dotted.to_string()));
        }
        None
    }

    fn unique_key(&mut self, qualified: &str, line: u32) -> String {
        let mut key = format!("py:{qualified}");
        if self.keys.contains(&key) {
            key = format!("py:{qualified}~{line}");
        }
        self.keys.insert(key.clone());
        key
    }

    fn decorator_names(&self, file: FileId, decorators: &[Node<'t>]) -> Vec<String> {
        decorators
            .iter()
            .filter_map(|d| named(*d).into_iter().next())
            .map(|expression| {
                let expression = if expression.kind() == "call" {
                    field(expression, "function").unwrap_or(expression)
                } else {
                    expression
                };
                self.text(file, expression).to_string()
            })
            .collect()
    }

    fn outline_function(
        &mut self,
        file: FileId,
        node: Node<'t>,
        decorators: Vec<Node<'t>>,
        scope: Scope,
        prefix: &str,
        enclosing: Option<FnId>,
    ) {
        let Some(name_node) = field(node, "name") else {
            return;
        };
        let name = self.text(file, name_node).to_string();
        let decorator_names = self.decorator_names(file, &decorators);
        let has = |wanted: &[&str]| {
            decorator_names
                .iter()
                .any(|d| wanted.contains(&last_segment(d)))
        };
        if has(&["overload"]) {
            // A signature for type checkers; the definition follows.
            return;
        }
        let is_static = has(&["staticmethod"]);
        let is_classmethod = has(&["classmethod"]);
        let is_property = has(&["property", "cached_property", "abstractproperty"]);
        let is_accessor = decorator_names
            .iter()
            .any(|d| d.ends_with(".setter") || d.ends_with(".deleter"));
        let class = match scope {
            Scope::Class(c) => Some(c),
            _ => None,
        };
        let kind = match class {
            Some(_) if name == "__init__" => FnKind::Constructor,
            Some(_) if name == "__del__" => FnKind::Destructor,
            Some(_) if is_static || is_classmethod => FnKind::StaticMethod,
            Some(_) => FnKind::Method,
            None => FnKind::Free,
        };
        let qualified = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        let loc = self.loc_in(file, name_node);
        let key = self.unique_key(&qualified, loc.line);
        let mut params = Vec::new();
        let mut self_name = None;
        if let Some(parameters) = field(node, "parameters") {
            for (index, p) in named(parameters).into_iter().enumerate() {
                let Some(param) = self.param(file, p) else {
                    continue;
                };
                if index == 0 && class.is_some() && !is_static && param.kind == ParamKind::Plain {
                    self_name = Some(param.name);
                    continue;
                }
                params.push(param);
            }
        }
        let mut locals: HashMap<String, Local> = HashMap::new();
        for (i, p) in params.iter().enumerate() {
            locals.entry(p.name.clone()).or_default().param = Some(i);
        }
        if let Some(s) = &self_name {
            locals.entry(s.clone()).or_default().is_self = true;
        }
        let body = field(node, "body");
        let header_end = body.map_or(node.end_byte(), |b| b.start_byte());
        let src = self.files[file].src;
        let signature = collapse(src.get(node.start_byte()..header_end).unwrap_or(""))
            .trim_end_matches(':')
            .trim_end()
            .to_string();
        let stub = body.map_or(Stub::Empty, |b| self.stub(file, b));
        let id = self.funcs.len();
        self.funcs.push(Func {
            key,
            name: String::new(),
            qualified: qualified.clone(),
            signature,
            kind,
            file,
            node,
            loc,
            params,
            class,
            enclosing,
            locals,
            globals: HashSet::new(),
            nonlocals: HashSet::new(),
            is_static,
            is_classmethod,
            is_property,
            is_abstract: has(&["abstractmethod", "abstractproperty"]),
            stub,
            returns: field(node, "return_type"),
            public: false,
            is_virtual: false,
        });
        self.funcs[id].name = short_name(&qualified);
        self.fn_of_node.insert((file, node.id()), id);
        let previous = match scope {
            Scope::Module => self.files[file].bindings.get(&name).cloned(),
            Scope::Class(c) => self.classes[c]
                .methods
                .get(&name)
                .map(|&f| Binding::Function(f)),
            Scope::Function(f) => self.funcs[f]
                .locals
                .get(&name)
                .and_then(|l| l.binding.clone()),
        };
        if !(is_accessor && matches!(previous, Some(Binding::Function(_)))) {
            match scope {
                Scope::Class(c) => {
                    self.classes[c].methods.insert(name, id);
                }
                _ => self.bind(file, scope, name, Binding::Function(id)),
            }
        }
        if let Some(body) = body {
            self.outline_children(file, body, Scope::Function(id), &qualified, Some(id));
        }
    }

    fn param(&self, file: FileId, node: Node<'t>) -> Option<Param<'t>> {
        let loc = self.loc_in(file, node);
        let identifier = |n: Node<'t>| -> Option<(String, ParamKind)> {
            match n.kind() {
                "identifier" => Some((self.text(file, n).to_string(), ParamKind::Plain)),
                "list_splat_pattern" => named(n)
                    .into_iter()
                    .next()
                    .map(|i| (self.text(file, i).to_string(), ParamKind::Args)),
                "dictionary_splat_pattern" => named(n)
                    .into_iter()
                    .next()
                    .map(|i| (self.text(file, i).to_string(), ParamKind::Kwargs)),
                _ => None,
            }
        };
        let (name, kind, annotation, default) = match node.kind() {
            "identifier" | "list_splat_pattern" | "dictionary_splat_pattern" => {
                let (name, kind) = identifier(node)?;
                (name, kind, None, None)
            }
            "typed_parameter" => {
                let (name, kind) = named(node).into_iter().find_map(identifier)?;
                (name, kind, field(node, "type"), None)
            }
            "default_parameter" | "typed_default_parameter" => {
                let (name, kind) = identifier(field(node, "name")?)?;
                (name, kind, field(node, "type"), field(node, "value"))
            }
            _ => return None,
        };
        Some(Param {
            name,
            kind,
            annotation,
            default,
            loc,
        })
    }

    fn stub(&self, file: FileId, body: Node<'t>) -> Stub {
        let mut statements = named(body);
        if let Some(first) = statements.first()
            && first.kind() == "expression_statement"
            && named(*first).iter().all(|c| c.kind() == "string")
        {
            statements.remove(0);
        }
        let mut stub = Stub::Empty;
        for statement in statements {
            match statement.kind() {
                "pass_statement" => {}
                "expression_statement"
                    if named(statement).iter().all(|c| c.kind() == "ellipsis") => {}
                "raise_statement" if self.text(file, statement).contains("NotImplementedError") => {
                    stub = Stub::NotImplemented;
                }
                _ => return Stub::No,
            }
        }
        stub
    }

    fn outline_class(
        &mut self,
        file: FileId,
        node: Node<'t>,
        _decorators: Vec<Node<'t>>,
        scope: Scope,
        prefix: &str,
        enclosing: Option<FnId>,
    ) {
        let Some(name_node) = field(node, "name") else {
            return;
        };
        let name = self.text(file, name_node).to_string();
        let qualified = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        let mut base_nodes = Vec::new();
        if let Some(superclasses) = field(node, "superclasses") {
            base_nodes.extend(
                named(superclasses)
                    .into_iter()
                    .filter(|b| b.kind() != "keyword_argument"),
            );
        }
        let outer = match scope {
            Scope::Class(c) => Some(c),
            _ => None,
        };
        let id = self.classes.len();
        self.classes.push(Class {
            name: name.clone(),
            qualified: qualified.clone(),
            file,
            loc: self.loc_in(file, name_node),
            base_nodes,
            outer,
            enclosing,
            methods: HashMap::new(),
            attrs: BTreeMap::new(),
            annotations: Vec::new(),
            bases: Vec::new(),
            mro: Vec::new(),
            protocol: false,
            public: false,
        });
        self.class_of_node.insert((file, node.id()), id);
        if !matches!(scope, Scope::Class(_)) {
            self.bind(file, scope, name, Binding::Class(id));
        }
        if let Some(body) = field(node, "body") {
            self.outline_children(file, body, Scope::Class(id), &qualified, enclosing);
        }
    }

    // ----- classes -------------------------------------------------------------

    fn link_classes(&mut self) {
        for c in 0..self.classes.len() {
            let file = self.classes[c].file;
            let enclosing = self.classes[c].enclosing;
            let outer = self.classes[c].outer;
            for base in self.classes[c].base_nodes.clone() {
                let base = if base.kind() == "subscript" {
                    field(base, "value").unwrap_or(base)
                } else {
                    base
                };
                let text = self.text(file, base);
                if matches!(last_segment(text), "Protocol" | "ABC") {
                    self.classes[c].protocol = true;
                }
                for ty in self.static_eval(file, enclosing, outer, base).tys {
                    if let Ty::Class(b) = ty
                        && b != c
                    {
                        self.classes[c].bases.push(b);
                    }
                }
            }
        }
        for c in 0..self.classes.len() {
            let mro = self.linearize(c);
            self.classes[c].mro = mro;
        }
        // Subclasses, transitively.
        for c in 0..self.classes.len() {
            for &base in &self.classes[c].mro[1..] {
                self.subclasses.entry(base).or_default().push(c);
            }
        }
        // Overrides: the next definition in the MRO.
        let mut direct: BTreeMap<FnId, BTreeSet<FnId>> = BTreeMap::new();
        for c in 0..self.classes.len() {
            let mut names: Vec<(&String, &FnId)> = self.classes[c].methods.iter().collect();
            names.sort();
            for (name, &f) in names {
                if name == "__init__" || name == "__new__" {
                    continue;
                }
                for &b in &self.classes[c].mro[1..] {
                    if let Some(&g) = self.classes[b].methods.get(name) {
                        direct.entry(g).or_default().insert(f);
                        self.facts
                            .overrides
                            .push((self.funcs[f].key.clone(), self.funcs[g].key.clone()));
                        self.funcs[f].is_virtual = true;
                        self.funcs[g].is_virtual = true;
                        break;
                    }
                }
            }
        }
        for &base in direct.keys() {
            let mut all = BTreeSet::new();
            let mut stack: Vec<FnId> = direct[&base].iter().copied().collect();
            while let Some(next) = stack.pop() {
                if all.insert(next) {
                    stack.extend(direct.get(&next).into_iter().flatten().copied());
                }
            }
            self.overriders.insert(base, all.into_iter().collect());
        }
        for f in 0..self.funcs.len() {
            let protocol = self.funcs[f]
                .class
                .is_some_and(|c| self.classes[c].protocol);
            let func = &mut self.funcs[f];
            func.is_abstract |= func.stub == Stub::NotImplemented
                || (protocol && func.stub == Stub::Empty && func.class.is_some());
            if func.is_abstract && func.class.is_some() {
                func.is_virtual = true;
            }
        }
    }

    /// The class and its project bases, depth first, each once.
    fn linearize(&self, c: ClassId) -> Vec<ClassId> {
        let mut out = Vec::new();
        let mut stack = vec![c];
        while let Some(next) = stack.pop() {
            if !out.contains(&next) {
                out.push(next);
                stack.extend(self.classes[next].bases.iter().rev());
            }
        }
        out
    }

    fn find_method(&self, c: ClassId, name: &str) -> Option<FnId> {
        self.classes[c]
            .mro
            .iter()
            .find_map(|&k| self.classes[k].methods.get(name).copied())
    }

    /// The class whose attribute `name` objects of class `c` use.
    fn attr_owner(&self, c: ClassId, name: &str) -> Option<ClassId> {
        self.classes[c].mro.iter().copied().find(|&k| {
            self.classes[k].attrs.contains_key(name)
                || self.extra_attrs.contains(&(k, name.to_string()))
        })
    }

    fn field_key(&self, c: ClassId, name: &str) -> String {
        format!("F|py:{}.{name}", self.classes[c].qualified)
    }

    fn global_key(&self, file: FileId, name: &str) -> String {
        format!("V|py:{}.{name}", self.files[file].dotted)
    }

    // ----- visibility ----------------------------------------------------------

    fn visibility(&mut self) {
        for c in 0..self.classes.len() {
            let public = self.class_public(c);
            self.classes[c].public = public;
        }
        for f in 0..self.funcs.len() {
            let func = &self.funcs[f];
            let public = if func.enclosing.is_some() {
                false
            } else if let Some(c) = func.class {
                self.classes[c].public && !is_private(&func.name_only())
            } else {
                self.item_public(func.file, &func.name_only(), &Binding::Function(f))
            };
            self.funcs[f].public = public;
        }
    }

    fn exports(&self, file: FileId, depth: usize) -> BTreeSet<String> {
        let f = &self.files[file];
        match &f.all {
            Some(parts) if depth < 8 => {
                let mut out = BTreeSet::new();
                for part in parts {
                    match part {
                        AllPart::Name(name) => {
                            out.insert(name.clone());
                        }
                        AllPart::Of(name) => {
                            // A module imported, or a submodule of the
                            // package (`from .shapes import *` binds `shapes`).
                            let module =
                                match self.resolve_binding(f.bindings.get(name).cloned(), 0) {
                                    Some(Binding::Module(m)) => Some(m),
                                    _ if f.is_init => {
                                        self.by_dotted.get(&format!("{}.{name}", f.dotted)).copied()
                                    }
                                    _ => None,
                                };
                            if let Some(m) = module {
                                out.extend(self.exports(m, depth + 1));
                            }
                        }
                    }
                }
                out
            }
            _ => f
                .bindings
                .keys()
                .chain(&f.assigned)
                .filter(|n| !n.starts_with('_'))
                .cloned()
                .collect(),
        }
    }

    /// Follows `from … import …` to what it binds.
    fn resolve_binding(&self, binding: Option<Binding>, depth: usize) -> Option<Binding> {
        match binding? {
            Binding::From(m, name) if depth < 8 => {
                let file = &self.files[m];
                match file.bindings.get(&name) {
                    Some(b) => self.resolve_binding(Some(b.clone()), depth + 1),
                    None => {
                        let dotted = format!("{}.{name}", file.dotted);
                        if file.is_init
                            && let Some(&id) = self.by_dotted.get(&dotted)
                        {
                            return Some(Binding::Module(id));
                        }
                        for star in &file.stars {
                            if let Star::Project(s) = star
                                && self.files[*s].bindings.contains_key(&name)
                            {
                                return self
                                    .resolve_binding(Some(Binding::From(*s, name)), depth + 1);
                            }
                        }
                        None
                    }
                }
            }
            Binding::From(..) => None,
            other => Some(other),
        }
    }

    /// Whether the item `name` of `file`, bound to `item`, is visible
    /// outside its module.
    fn item_public(&self, file: FileId, name: &str, item: &Binding) -> bool {
        let f = &self.files[file];
        let own = self.exported[file].contains(name);
        if f.package.is_none() || f.is_init {
            return own;
        }
        let Some(&init) = f.init.as_ref().and_then(|i| self.by_relative.get(i)) else {
            return own && !f.submodule.starts_with('_');
        };
        let init_file = &self.files[init];
        let re_exported = init_file
            .bindings
            .get(name)
            .is_some_and(|b| self.resolve_binding(Some(b.clone()), 0).as_ref() == Some(item))
            || init_file.stars.iter().any(|star| match star {
                Star::Project(s) => {
                    self.exported[*s].contains(name)
                        && self
                            .resolve_binding(Some(Binding::From(*s, name.to_string())), 0)
                            .as_ref()
                            == Some(item)
                }
                Star::Lib(..) => false,
            });
        match &init_file.all {
            Some(_) => {
                let listed = &self.exported[init];
                (listed.contains(name) && re_exported) || (listed.contains(&f.submodule) && own)
            }
            None => {
                (re_exported && !name.starts_with('_')) || (own && !f.submodule.starts_with('_'))
            }
        }
    }

    fn class_public(&self, c: ClassId) -> bool {
        let class = &self.classes[c];
        if class.enclosing.is_some() {
            return false;
        }
        match class.outer {
            Some(outer) => self.class_public(outer) && !class.name.starts_with('_'),
            None => self.item_public(class.file, &class.name, &Binding::Class(c)),
        }
    }

    // ----- annotations ---------------------------------------------------------

    fn annotations(&mut self) {
        for f in 0..self.funcs.len() {
            let file = self.funcs[f].file;
            let enclosing = self.funcs[f].enclosing;
            let key = self.funcs[f].key.clone();
            let annotated: Vec<(usize, Node<'t>)> = self.funcs[f]
                .params
                .iter()
                .enumerate()
                .filter_map(|(i, p)| Some((i, p.annotation?)))
                .collect();
            for (i, annotation) in annotated {
                let tys = self.annotation(file, enclosing, annotation);
                self.add_slot_tys(&format!("P|{key}|{i}"), tys);
            }
            if let Some(returns) = self.funcs[f].returns {
                let tys = self.annotation(file, enclosing, returns);
                self.add_slot_tys(&format!("R|{key}"), tys);
            }
        }
        for c in 0..self.classes.len() {
            let file = self.classes[c].file;
            let enclosing = self.classes[c].enclosing;
            for (name, annotation) in self.classes[c].annotations.clone() {
                let tys = self.annotation(file, enclosing, annotation);
                let key = self.field_key(c, &name);
                self.add_slot_tys(&key, tys);
            }
        }
    }

    /// The types an annotation names: the classes named, and for a generic
    /// container (`list[Stove]`, `Optional["Oven"]`) those of its parameters.
    fn annotation(&mut self, file: FileId, enclosing: Option<FnId>, node: Node<'t>) -> Vec<Ty> {
        let mut out = Vec::new();
        match node.kind() {
            "string" => {
                // A forward reference: every dotted name in it.
                let text = self
                    .text(file, node)
                    .trim_matches(|c| c == '"' || c == '\'');
                for name in text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')) {
                    if !name.is_empty() {
                        add_tys(&mut out, self.dotted_instance(file, enclosing, name));
                    }
                }
            }
            "identifier" | "attribute" => {
                if last_segment(self.text(file, node)) == "Callable" {
                    return vec![Ty::Callable];
                }
                out = instances(self.static_eval(file, enclosing, None, node).tys);
            }
            "generic_type" | "subscript" => {
                let children = named(node);
                let (base, params) = if node.kind() == "subscript" {
                    (field(node, "value"), fields(node, "subscript"))
                } else {
                    let params = children.iter().find(|c| c.kind() == "type_parameter");
                    (
                        children.first().copied(),
                        params.map(|p| named(*p)).unwrap_or_default(),
                    )
                };
                let Some(base) = base else { return out };
                let name = last_segment(self.text(file, base));
                if matches!(name, "Callable" | "Literal") {
                    return if name == "Callable" {
                        vec![Ty::Callable]
                    } else {
                        out
                    };
                }
                out = instances(self.static_eval(file, enclosing, None, base).tys);
                if !out.is_empty() {
                    return out;
                }
                for param in params {
                    add_tys(&mut out, self.annotation(file, enclosing, param));
                }
                if matches!(name, "type" | "Type") {
                    out = out
                        .into_iter()
                        .filter_map(|t| match t {
                            Ty::Instance(c) => Some(Ty::Class(c)),
                            _ => None,
                        })
                        .collect();
                }
            }
            _ => {
                for child in named(node) {
                    add_tys(&mut out, self.annotation(file, enclosing, child));
                }
            }
        }
        out
    }

    fn dotted_instance(&mut self, file: FileId, enclosing: Option<FnId>, dotted: &str) -> Vec<Ty> {
        let mut parts = dotted.split('.');
        let Some(first) = parts.next() else {
            return Vec::new();
        };
        let saved = self.enter(file, enclosing, None);
        let mut current = self.lookup(first.trim());
        for part in parts {
            current = self.attribute_of(&current, part.trim(), None);
        }
        self.leave(saved);
        instances(current.tys)
    }

    // ----- walking ---------------------------------------------------------------

    /// Evaluates `node` with nothing recorded, in the scope of `file`, the
    /// function `enclosing` and the class `class`.
    fn static_eval(
        &mut self,
        file: FileId,
        enclosing: Option<FnId>,
        class: Option<ClassId>,
        node: Node<'t>,
    ) -> Eval {
        let saved = self.enter(file, enclosing, class);
        let record = std::mem::replace(&mut self.record, false);
        let out = self.eval(node);
        self.record = record;
        self.leave(saved);
        out
    }

    fn enter(
        &mut self,
        file: FileId,
        enclosing: Option<FnId>,
        class: Option<ClassId>,
    ) -> (FileId, Vec<Frame>, Vec<Owner>) {
        let mut frames = vec![Frame::Module(file)];
        let mut chain = Vec::new();
        let mut e = enclosing;
        while let Some(f) = e {
            chain.push(f);
            e = self.funcs[f].enclosing;
        }
        frames.extend(chain.into_iter().rev().map(Frame::Function));
        frames.extend(class.map(Frame::Class));
        let owner = match enclosing {
            Some(f) => Owner {
                key: self.funcs[f].key.clone(),
                line: self.funcs[f].loc.line,
            },
            None => Owner {
                key: self.files[file].init_key.clone(),
                line: 1,
            },
        };
        (
            std::mem::replace(&mut self.file, file),
            std::mem::replace(&mut self.frames, frames),
            std::mem::replace(&mut self.owners, vec![owner]),
        )
    }

    fn leave(&mut self, saved: (FileId, Vec<Frame>, Vec<Owner>)) {
        (self.file, self.frames, self.owners) = saved;
    }

    fn walk_all(&mut self) {
        for file in 0..self.files.len() {
            let saved = self.enter(file, None, None);
            let root = self.files[file].root;
            self.walk(root);
            self.leave(saved);
        }
        for f in 0..self.funcs.len() {
            let file = self.funcs[f].file;
            let saved = self.enter(file, Some(f), None);
            if self.record {
                let key = self.funcs[f].key.clone();
                for (i, param) in self.funcs[f].params.iter().enumerate() {
                    let slot = SlotFact {
                        key: format!("P|{key}|{i}"),
                        name: param.name.clone(),
                        kind: SlotKindFact::Parameter,
                        loc: param.loc.clone(),
                        owner: Some(key.clone()),
                    };
                    if self.slots.insert(slot.key.clone()) {
                        self.facts.slots.push(slot);
                    }
                }
            }
            if let Some(body) = field(self.funcs[f].node, "body") {
                self.walk(body);
            }
            self.leave(saved);
        }
    }

    fn owner_key(&self) -> String {
        self.owners
            .last()
            .map(|o| o.key.clone())
            .unwrap_or_default()
    }

    /// The function the code being walked belongs to (not a lambda).
    fn current_function(&self) -> Option<FnId> {
        self.frames.iter().rev().find_map(|f| match f {
            Frame::Function(f) => Some(*f),
            _ => None,
        })
    }

    fn walk(&mut self, node: Node<'t>) {
        match node.kind() {
            "expression_statement" => {
                for child in named(node) {
                    self.statement_expression(child);
                }
            }
            "assignment" | "augmented_assignment" => self.statement_expression(node),
            "return_statement" => {
                if let Some(value) = named(node).into_iter().next() {
                    let e = self.eval(value);
                    self.returned(e, node);
                }
            }
            "for_statement" => {
                let items = match field(node, "right") {
                    Some(right) => self.eval(right),
                    None => Eval::default(),
                };
                if let Some(left) = field(node, "left") {
                    self.assign(left, &items);
                }
                if let Some(body) = field(node, "body") {
                    self.walk(body);
                }
                if let Some(alternative) = field(node, "alternative") {
                    self.walk(alternative);
                }
            }
            "with_statement" => {
                for child in named(node) {
                    match child.kind() {
                        "with_clause" => {
                            for item in named(child) {
                                self.with_item(item);
                            }
                        }
                        "block" => self.walk(child),
                        _ => {}
                    }
                }
            }
            "function_definition" => self.define_function(node, Vec::new()),
            "class_definition" => self.define_class(node, Vec::new()),
            "decorated_definition" => {
                let decorators: Vec<Node<'t>> = named(node)
                    .into_iter()
                    .filter(|c| c.kind() == "decorator")
                    .collect();
                if let Some(definition) = field(node, "definition") {
                    match definition.kind() {
                        "function_definition" => self.define_function(definition, decorators),
                        "class_definition" => self.define_class(definition, decorators),
                        _ => {}
                    }
                }
            }
            "import_statement"
            | "import_from_statement"
            | "future_import_statement"
            | "global_statement"
            | "nonlocal_statement"
            | "pass_statement"
            | "break_statement"
            | "continue_statement"
            | "type_alias_statement"
            | "comment" => {}
            _ => {
                self.eval(node);
            }
        }
    }

    fn with_item(&mut self, item: Node<'t>) {
        let Some(value) = field(item, "value").or_else(|| named(item).into_iter().next()) else {
            return;
        };
        if value.kind() == "as_pattern" {
            let children = named(value);
            let e = match children.first() {
                Some(expression) => self.eval(*expression),
                None => Eval::default(),
            };
            if let Some(alias) = field(value, "alias") {
                self.assign(alias, &e);
            }
        } else {
            self.eval(value);
        }
    }

    fn statement_expression(&mut self, node: Node<'t>) {
        match node.kind() {
            "assignment" => {
                let mut targets = Vec::new();
                let mut current = node;
                let mut annotation = None;
                loop {
                    if let Some(left) = field(current, "left") {
                        targets.push(left);
                    }
                    if annotation.is_none() {
                        annotation = field(current, "type");
                    }
                    match field(current, "right") {
                        Some(right) if right.kind() == "assignment" => current = right,
                        _ => break,
                    }
                }
                let right = field(current, "right");
                let mut e = match right {
                    Some(right) => self.eval(right),
                    None => Eval::default(),
                };
                if let Some(annotation) = annotation {
                    let enclosing = self.current_function();
                    let file = self.file;
                    let tys = self.annotation(file, enclosing, annotation);
                    add_tys(&mut e.tys, tys);
                }
                for target in targets {
                    self.assign(target, &e);
                }
            }
            "augmented_assignment" => {
                let e = match field(node, "right") {
                    Some(right) => self.eval(right),
                    None => Eval::default(),
                };
                if let Some(left) = field(node, "left") {
                    self.assign(left, &e);
                }
            }
            _ => {
                self.eval(node);
            }
        }
    }

    fn returned(&mut self, e: Eval, site: Node<'t>) {
        let Some(owner) = self.owners.last() else {
            return;
        };
        if self.files[self.file].init_key == owner.key {
            return;
        }
        let key = format!("R|{}", owner.key);
        let loc = self.loc(site);
        self.add_slot_tys(&key, e.tys);
        self.flow(&key, e.vals, &loc);
    }

    /// Evaluates decorators: a project function used as one is called with
    /// what it decorates (`function`, a key), a library one is a library call.
    fn decorate(&mut self, decorators: Vec<Node<'t>>, function: Option<&str>) {
        for decorator in decorators {
            let Some(expression) = named(decorator).into_iter().next() else {
                continue;
            };
            let e = self.eval(expression);
            let site = self.loc(expression);
            for ty in e.tys {
                match ty {
                    Ty::Function(g) | Ty::Method(g, _) => {
                        let mut args = vec![Vec::new(); self.funcs[g].params.len().max(1)];
                        args[0].extend(function.map(|key| Val::Func(key.to_string())));
                        let key = self.funcs[g].key.clone();
                        let callee = Callee::Direct {
                            key,
                            dynamic: false,
                        };
                        self.record_call(callee, args, site.clone(), String::new());
                    }
                    Ty::Lib(library, path) if expression.kind() != "call" => {
                        self.library_call(&library, &path, &site);
                    }
                    Ty::Builtin(name)
                        if !matches!(
                            name.as_str(),
                            "staticmethod" | "classmethod" | "property"
                        ) =>
                    {
                        self.library_call("std", &name, &site);
                    }
                    _ => {}
                }
            }
        }
    }

    fn define_function(&mut self, node: Node<'t>, decorators: Vec<Node<'t>>) {
        let Some(&f) = self.fn_of_node.get(&(self.file, node.id())) else {
            // An `@overload`: its decorators still run.
            return self.decorate(decorators, None);
        };
        let key = self.funcs[f].key.clone();
        self.decorate(decorators, Some(&key));
        let defaults: Vec<(usize, Node<'t>)> = self.funcs[f]
            .params
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some((i, p.default?)))
            .collect();
        for (i, default) in defaults {
            let e = self.eval(default);
            let slot = format!("P|{key}|{i}");
            let loc = self.loc(default);
            self.add_slot_tys(&slot, e.tys);
            self.flow(&slot, e.vals, &loc);
        }
    }

    fn define_class(&mut self, node: Node<'t>, decorators: Vec<Node<'t>>) {
        self.decorate(decorators, None);
        if let Some(superclasses) = field(node, "superclasses") {
            for base in named(superclasses) {
                self.eval(base);
            }
        }
        if let (Some(&c), Some(body)) = (
            self.class_of_node.get(&(self.file, node.id())),
            field(node, "body"),
        ) {
            self.frames.push(Frame::Class(c));
            self.walk(body);
            self.frames.pop();
        }
    }

    // ----- names -----------------------------------------------------------------

    fn slot_eval(&self, key: &str) -> Eval {
        Eval {
            tys: self.slot_tys.get(key).cloned().unwrap_or_default(),
            vals: vec![Val::Slot(key.to_string())],
        }
    }

    fn add_slot_tys(&mut self, key: &str, tys: Vec<Ty>) {
        add_tys(self.slot_tys.entry(key.to_string()).or_default(), tys);
    }

    /// The value of a name where the walk is.
    fn lookup(&mut self, name: &str) -> Eval {
        let innermost = self.frames.len().saturating_sub(1);
        for i in (0..self.frames.len()).rev() {
            match self.frames[i].clone() {
                Frame::Folded { params } => {
                    if params.iter().any(|p| p == name) {
                        return Eval::default();
                    }
                }
                Frame::Lambda { key, params } => {
                    if let Some(index) = params.iter().position(|p| p == name) {
                        return self.slot_eval(&format!("P|{key}|{index}"));
                    }
                }
                Frame::Class(c) => {
                    if i != innermost {
                        continue;
                    }
                    let class = &self.classes[c];
                    if let Some(&f) = class.methods.get(name) {
                        return self.function_value(f);
                    }
                    if class.attrs.contains_key(name) {
                        let key = self.field_key(c, name);
                        return self.slot_eval(&key);
                    }
                }
                Frame::Function(f) => {
                    let func = &self.funcs[f];
                    if func.globals.contains(name) {
                        let file = func.file;
                        return self.module_name(file, name);
                    }
                    if func.nonlocals.contains(name) {
                        continue;
                    }
                    if let Some(local) = func.locals.get(name).cloned() {
                        return self.local_value(f, name, &local);
                    }
                }
                Frame::Module(file) => return self.module_name(file, name),
            }
        }
        Eval::default()
    }

    fn local_value(&mut self, f: FnId, name: &str, local: &Local) -> Eval {
        if local.is_self {
            let Some(c) = self.funcs[f].class else {
                return Eval::default();
            };
            let ty = if self.funcs[f].is_classmethod {
                Ty::Class(c)
            } else {
                Ty::Instance(c)
            };
            return Eval {
                tys: vec![ty],
                vals: Vec::new(),
            };
        }
        let key = self.funcs[f].key.clone();
        let mut e = Eval::default();
        if let Some(i) = local.param {
            e.add(self.slot_eval(&format!("P|{key}|{i}")));
        }
        if local.var {
            e.add(self.slot_eval(&format!("V|{key}|{name}")));
        }
        if let Some(binding) = &local.binding {
            e.add(self.binding_value(binding, 0));
        }
        e
    }

    fn module_name(&mut self, file: FileId, name: &str) -> Eval {
        let e = self.module_member(file, name, 0);
        if !e.is_empty() {
            return e;
        }
        if is_builtin(name) {
            return Eval {
                tys: vec![Ty::Builtin(name.to_string())],
                vals: Vec::new(),
            };
        }
        // A name from `from library import *`.
        let libraries: Vec<(String, String)> = self.files[file]
            .stars
            .iter()
            .filter_map(|s| match s {
                Star::Lib(library, path) => Some((library.clone(), path.clone())),
                Star::Project(_) => None,
            })
            .collect();
        if let [(library, path)] = libraries.as_slice() {
            return Eval {
                tys: vec![Ty::Lib(library.clone(), format!("{path}.{name}"))],
                vals: Vec::new(),
            };
        }
        Eval::default()
    }

    /// `name` in the namespace of the module `file`.
    fn module_member(&mut self, file: FileId, name: &str, depth: usize) -> Eval {
        if depth > 8 {
            return Eval::default();
        }
        let mut e = Eval::default();
        if let Some(binding) = self.files[file].bindings.get(name).cloned() {
            e.add(self.binding_value(&binding, depth + 1));
        }
        if self.files[file].assigned.contains(name) {
            let key = self.global_key(file, name);
            e.add(self.slot_eval(&key));
        }
        if !e.is_empty() {
            return e;
        }
        if self.files[file].is_init {
            let dotted = format!("{}.{name}", self.files[file].dotted);
            if let Some(&m) = self.by_dotted.get(&dotted) {
                return Eval {
                    tys: vec![Ty::Module(m)],
                    vals: Vec::new(),
                };
            }
        }
        for star in self.files[file].stars.clone() {
            if let Star::Project(s) = star
                && self.exported.get(s).is_some_and(|e| e.contains(name))
            {
                return self.module_member(s, name, depth + 1);
            }
        }
        Eval::default()
    }

    fn binding_value(&mut self, binding: &Binding, depth: usize) -> Eval {
        match binding {
            Binding::Function(f) => self.function_value(*f),
            Binding::Class(c) => self.class_value(*c),
            Binding::Module(m) => Eval {
                tys: vec![Ty::Module(*m)],
                vals: Vec::new(),
            },
            Binding::Package(p) => Eval {
                tys: vec![Ty::Package(p.clone())],
                vals: Vec::new(),
            },
            Binding::Lib(library, path) => Eval {
                tys: vec![Ty::Lib(library.clone(), path.clone())],
                vals: Vec::new(),
            },
            Binding::From(m, name) => self.module_member(*m, name, depth + 1),
        }
    }

    fn function_value(&self, f: FnId) -> Eval {
        Eval {
            tys: vec![Ty::Function(f)],
            vals: vec![Val::Func(self.funcs[f].key.clone())],
        }
    }

    /// A class as a value: calling it calls its `__init__`.
    fn class_value(&self, c: ClassId) -> Eval {
        Eval {
            tys: vec![Ty::Class(c)],
            vals: self
                .find_method(c, "__init__")
                .map(|f| Val::Func(self.funcs[f].key.clone()))
                .into_iter()
                .collect(),
        }
    }

    /// Where assigning `name` stores the value, declaring the slot.
    fn name_slot(&mut self, name: &str, site: &Loc) -> Option<String> {
        let innermost = self.frames.len().checked_sub(1)?;
        match self.frames[innermost].clone() {
            Frame::Folded { .. } => None,
            Frame::Lambda { key, params } => params
                .iter()
                .position(|p| p == name)
                .map(|i| format!("P|{key}|{i}")),
            Frame::Class(c) => {
                let key = self.field_key(c, name);
                self.declare_field(c, name);
                Some(key)
            }
            Frame::Module(file) => Some(self.declare_global(file, name, site)),
            Frame::Function(f) => {
                let func = &self.funcs[f];
                if func.globals.contains(name) {
                    let file = func.file;
                    return Some(self.declare_global(file, name, site));
                }
                let mut target = f;
                if func.nonlocals.contains(name) {
                    let mut e = func.enclosing;
                    while let Some(outer) = e {
                        if self.funcs[outer]
                            .locals
                            .get(name)
                            .is_some_and(|l| l.var || l.param.is_some())
                            && !self.funcs[outer].nonlocals.contains(name)
                        {
                            break;
                        }
                        e = self.funcs[outer].enclosing;
                    }
                    target = e?;
                }
                let func = &self.funcs[target];
                let key = func.key.clone();
                let local = func.locals.get(name)?;
                if let Some(i) = local.param {
                    return Some(format!("P|{key}|{i}"));
                }
                if local.is_self {
                    return None;
                }
                let slot = format!("V|{key}|{name}");
                self.declare_slot(SlotFact {
                    key: slot.clone(),
                    name: name.to_string(),
                    kind: SlotKindFact::Local,
                    loc: site.clone(),
                    owner: Some(key),
                });
                Some(slot)
            }
        }
    }

    fn declare_slot(&mut self, slot: SlotFact) {
        if self.record && self.slots.insert(slot.key.clone()) {
            self.facts.slots.push(slot);
        }
    }

    fn declare_global(&mut self, file: FileId, name: &str, site: &Loc) -> String {
        let key = self.global_key(file, name);
        self.declare_slot(SlotFact {
            key: key.clone(),
            name: format!("{}.{name}", self.files[file].dotted),
            kind: SlotKindFact::Global,
            loc: site.clone(),
            owner: None,
        });
        key
    }

    fn declare_field(&mut self, c: ClassId, name: &str) -> String {
        let key = self.field_key(c, name);
        let loc = self.classes[c]
            .attrs
            .get(name)
            .cloned()
            .unwrap_or_else(|| self.classes[c].loc.clone());
        self.declare_slot(SlotFact {
            key: key.clone(),
            name: format!("{}.{name}", self.classes[c].name),
            kind: SlotKindFact::Field,
            loc,
            owner: None,
        });
        key
    }

    // ----- expressions -----------------------------------------------------------

    fn eval(&mut self, node: Node<'t>) -> Eval {
        match node.kind() {
            "identifier" => {
                let name = self.text(self.file, node);
                self.lookup(name)
            }
            "attribute" => {
                let Some(object) = field(node, "object") else {
                    return Eval::default();
                };
                let receiver = self.eval(object);
                let Some(attribute) = field(node, "attribute") else {
                    return Eval::default();
                };
                let name = self.text(self.file, attribute);
                self.attribute_of(&receiver, name, Some(attribute))
            }
            "call" => self.call(node),
            "subscript" => {
                let container = match field(node, "value") {
                    Some(value) => self.eval(value),
                    None => Eval::default(),
                };
                for index in fields(node, "subscript") {
                    self.eval(index);
                }
                // A container stands for what it holds.
                container
            }
            "parenthesized_expression"
            | "await"
            | "list_splat"
            | "dictionary_splat"
            | "parenthesized_list_splat"
            | "keyword_argument"
            | "expression_statement"
            | "list"
            | "tuple"
            | "set"
            | "expression_list"
            | "pattern_list"
            | "boolean_operator" => {
                let mut e = Eval::default();
                for child in named(node) {
                    if node.kind() == "keyword_argument" && Some(child) == field(node, "name") {
                        continue;
                    }
                    e.add(self.eval(child));
                }
                e
            }
            "dictionary" => {
                let mut items = Eval::default();
                for child in named(node) {
                    match child.kind() {
                        "pair" => {
                            if let Some(key) = field(child, "key") {
                                self.eval(key);
                            }
                            if let Some(value) = field(child, "value") {
                                items.add(self.eval(value));
                            }
                        }
                        _ => items.add(self.eval(child)),
                    }
                }
                items
            }
            "list_comprehension"
            | "set_comprehension"
            | "generator_expression"
            | "dictionary_comprehension" => self.comprehension(node),
            "lambda" => self.lambda(node),
            "conditional_expression" => {
                let children = named(node);
                let mut e = Eval::default();
                for (i, child) in children.into_iter().enumerate() {
                    let value = self.eval(child);
                    if i != 1 {
                        e.add(value);
                    }
                }
                e
            }
            "binary_operator" => {
                let left = field(node, "left")
                    .map(|l| self.eval(l))
                    .unwrap_or_default();
                let right = field(node, "right")
                    .map(|r| self.eval(r))
                    .unwrap_or_default();
                if field(node, "operator").is_some_and(|o| o.kind() == "+") {
                    let mut e = left;
                    e.add(right);
                    e
                } else {
                    Eval::default()
                }
            }
            "named_expression" => {
                let e = match field(node, "value") {
                    Some(v) => self.eval(v),
                    None => Eval::default(),
                };
                if let Some(name) = field(node, "name") {
                    self.assign(name, &e);
                }
                e
            }
            "string" | "concatenated_string" => {
                self.interpolations(node);
                Eval::default()
            }
            "yield" => {
                let mut e = Eval::default();
                for child in named(node) {
                    e.add(self.eval(child));
                }
                self.returned(e, node);
                Eval::default()
            }
            "true" | "false" | "none" | "ellipsis" | "comment" | "escape_sequence" => {
                Eval::default()
            }
            "function_definition" | "class_definition" | "decorated_definition" => {
                // Inside a syntax error.
                self.walk(node);
                Eval::default()
            }
            _ => {
                for child in named(node) {
                    self.walk(child);
                }
                Eval::default()
            }
        }
    }

    fn interpolations(&mut self, node: Node<'t>) {
        for child in named(node) {
            match child.kind() {
                "interpolation" => {
                    if let Some(expression) = field(child, "expression") {
                        self.eval(expression);
                    }
                }
                "string" => self.interpolations(child),
                _ => {}
            }
        }
    }

    fn comprehension(&mut self, node: Node<'t>) -> Eval {
        for child in named(node) {
            match child.kind() {
                "for_in_clause" => {
                    let mut items = Eval::default();
                    for right in fields(child, "right") {
                        let e = self.eval(right);
                        items.add(e);
                    }
                    if let Some(left) = field(child, "left") {
                        self.assign(left, &items);
                    }
                }
                "if_clause" => {
                    for condition in named(child) {
                        self.eval(condition);
                    }
                }
                _ => {}
            }
        }
        match field(node, "body") {
            Some(body) if body.kind() == "pair" => {
                if let Some(key) = field(body, "key") {
                    self.eval(key);
                }
                field(body, "value")
                    .map(|v| self.eval(v))
                    .unwrap_or_default()
            }
            Some(body) => self.eval(body),
            None => Eval::default(),
        }
    }

    fn lambda_params(&self, node: Node<'t>) -> Vec<(String, Option<Node<'t>>, Loc)> {
        let Some(parameters) = field(node, "parameters") else {
            return Vec::new();
        };
        named(parameters)
            .into_iter()
            .filter_map(|p| {
                let param = self.param(self.file, p)?;
                Some((param.name, param.default, param.loc))
            })
            .collect()
    }

    fn lambda(&mut self, node: Node<'t>) -> Eval {
        let Some(owner) = self.owners.last() else {
            return Eval::default();
        };
        let loc = self.loc(node);
        let key = format!(
            "{}@λ{}:{}",
            owner.key,
            i64::from(loc.line) - i64::from(owner.line),
            loc.column
        );
        let enclosing = owner.key.clone();
        let params = self.lambda_params(node);
        if self.record && self.lambdas.insert(key.clone()) {
            let file_name = loc.file.rsplit('/').next().unwrap_or(&loc.file).to_string();
            let signature = field(node, "parameters")
                .map(|p| collapse(self.text(self.file, p)))
                .unwrap_or_default();
            let signature = format!("lambda {signature}").trim_end().to_string();
            let qualified = format!("λ@{file_name}:{}", loc.line);
            self.facts.functions.push(FnFact {
                enclosing: Some(enclosing),
                ..fn_fact(&key, "λ", &qualified, &signature, FnKind::Lambda, &loc)
            });
            for (i, (name, _, param_loc)) in params.iter().enumerate() {
                self.declare_slot(SlotFact {
                    key: format!("P|{key}|{i}"),
                    name: name.clone(),
                    kind: SlotKindFact::Parameter,
                    loc: param_loc.clone(),
                    owner: Some(key.clone()),
                });
            }
        }
        for (i, (_, default, _)) in params.iter().enumerate() {
            if let Some(default) = default {
                let e = self.eval(*default);
                let slot = format!("P|{key}|{i}");
                self.flow(&slot, e.vals, &loc);
            }
        }
        self.frames.push(Frame::Lambda {
            key: key.clone(),
            params: params.into_iter().map(|(n, ..)| n).collect(),
        });
        self.owners.push(Owner {
            key: key.clone(),
            line: loc.line,
        });
        if let Some(body) = field(node, "body") {
            let e = self.eval(body);
            let result = format!("R|{key}");
            self.add_slot_tys(&result, e.tys);
            self.flow(&result, e.vals, &loc);
        }
        self.owners.pop();
        self.frames.pop();
        Eval {
            tys: Vec::new(),
            vals: vec![Val::Func(key)],
        }
    }

    /// A lambda handed to a library: its body runs as part of the current
    /// function.
    fn folded(&mut self, node: Node<'t>) -> Eval {
        let params = self.lambda_params(node);
        for (_, default, _) in &params {
            if let Some(default) = default {
                self.eval(*default);
            }
        }
        self.frames.push(Frame::Folded {
            params: params.into_iter().map(|(n, ..)| n).collect(),
        });
        let e = field(node, "body")
            .map(|b| self.eval(b))
            .unwrap_or_default();
        self.frames.pop();
        e
    }

    /// The attribute `name` of a value.
    fn attribute_of(&mut self, receiver: &Eval, name: &str, site: Option<Node<'t>>) -> Eval {
        let mut e = Eval::default();
        for ty in receiver.tys.clone() {
            e.add(self.member(&ty, name, site));
        }
        e
    }

    fn member(&mut self, ty: &Ty, name: &str, site: Option<Node<'t>>) -> Eval {
        let one = |ty: Ty| Eval {
            tys: vec![ty],
            vals: Vec::new(),
        };
        match ty {
            Ty::Module(m) => self.module_member(*m, name, 0),
            Ty::Package(p) => {
                let dotted = format!("{p}.{name}");
                match self.by_dotted.get(&dotted) {
                    Some(&m) => one(Ty::Module(m)),
                    None if self.packages.contains(&dotted) => one(Ty::Package(dotted)),
                    None => Eval::default(),
                }
            }
            &Ty::Class(c) | &Ty::Instance(c) => {
                let instance = matches!(ty, Ty::Instance(_));
                let Some(f) = self.find_method(c, name) else {
                    return match self.attr_owner(c, name) {
                        Some(owner) => {
                            let key = self.declare_field(owner, name);
                            self.slot_eval(&key)
                        }
                        None => Eval::default(),
                    };
                };
                let func = &self.funcs[f];
                let key = func.key.clone();
                if func.is_property {
                    // Reading a property calls it.
                    if let (true, Some(site)) = (instance, site) {
                        let loc = self.loc(site);
                        let callee = Callee::Direct {
                            key: key.clone(),
                            dynamic: true,
                        };
                        self.record_call(callee, Vec::new(), loc, String::new());
                    }
                    return if instance {
                        self.slot_eval(&format!("R|{key}"))
                    } else {
                        Eval::default()
                    };
                }
                let ty = if func.is_static {
                    Ty::Function(f)
                } else if func.is_classmethod {
                    Ty::Method(f, false)
                } else if instance {
                    Ty::Method(f, true)
                } else {
                    Ty::Unbound(f)
                };
                let mut vals = vec![Val::Func(key)];
                if instance {
                    // Overrides in subclasses of the object's class.
                    for &o in self.overriders.get(&f).into_iter().flatten() {
                        let class = self.funcs[o].class.unwrap_or(c);
                        if self.classes[class].mro.contains(&c) {
                            vals.push(Val::Func(self.funcs[o].key.clone()));
                        }
                    }
                }
                Eval {
                    tys: vec![ty],
                    vals,
                }
            }
            Ty::Super(c, instance) => {
                let mro = self.classes[*c].mro.clone();
                let Some(f) = mro[1..]
                    .iter()
                    .find_map(|&k| self.classes[k].methods.get(name).copied())
                else {
                    return Eval::default();
                };
                let func = &self.funcs[f];
                let ty = if func.is_static || !*instance && !func.is_classmethod {
                    Ty::Function(f)
                } else {
                    Ty::Method(f, false)
                };
                Eval {
                    tys: vec![ty],
                    vals: vec![Val::Func(func.key.clone())],
                }
            }
            Ty::Lib(library, path) => one(Ty::Lib(library.clone(), format!("{path}.{name}"))),
            Ty::LibValue(library, path) => {
                one(Ty::LibValue(library.clone(), format!("{path}.{name}")))
            }
            Ty::Function(_) | Ty::Unbound(_) | Ty::Method(..) | Ty::Builtin(_) | Ty::Callable => {
                Eval::default()
            }
        }
    }

    // ----- assignment -------------------------------------------------------------

    fn assign(&mut self, target: Node<'t>, e: &Eval) {
        let loc = self.loc(target);
        match target.kind() {
            "identifier" => {
                let name = self.text(self.file, target);
                if let Some(slot) = self.name_slot(name, &loc) {
                    self.add_slot_tys(&slot, e.tys.clone());
                    self.flow(&slot, e.vals.clone(), &loc);
                }
            }
            "attribute" => {
                let Some(object) = field(target, "object") else {
                    return;
                };
                let Some(attribute) = field(target, "attribute") else {
                    return;
                };
                let receiver = self.eval(object);
                let name = self.text(self.file, attribute);
                for slot in self.attribute_slots(&receiver, name, &loc) {
                    self.add_slot_tys(&slot, e.tys.clone());
                    self.flow(&slot, e.vals.clone(), &loc);
                }
            }
            "subscript" => {
                let container = match field(target, "value") {
                    Some(value) => self.eval(value),
                    None => Eval::default(),
                };
                for index in fields(target, "subscript") {
                    self.eval(index);
                }
                for slot in container.slots() {
                    self.mark_out_parameter(&slot);
                    self.flow(&slot, e.vals.clone(), &loc);
                }
            }
            "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "tuple"
            | "list"
            | "expression_list"
            | "parenthesized_expression" => {
                for child in named(target) {
                    self.assign(child, e);
                }
            }
            "list_splat_pattern" | "list_splat" | "as_pattern_target" => {
                for child in named(target) {
                    self.assign(child, e);
                }
            }
            _ => {
                self.eval(target);
            }
        }
    }

    /// The slots assigning `receiver.name` stores into.
    fn attribute_slots(&mut self, receiver: &Eval, name: &str, site: &Loc) -> Vec<String> {
        let mut out = Vec::new();
        for ty in &receiver.tys {
            match ty {
                Ty::Instance(c) | Ty::Class(c) => {
                    let owner = match self.attr_owner(*c, name) {
                        Some(owner) => owner,
                        None => {
                            self.extra_attrs.insert((*c, name.to_string()));
                            *c
                        }
                    };
                    out.push(self.declare_field(owner, name));
                }
                Ty::Module(m) => out.push(self.declare_global(*m, name, site)),
                _ => {}
            }
        }
        out.dedup();
        out
    }

    // ----- calls -------------------------------------------------------------------

    fn call(&mut self, node: Node<'t>) -> Eval {
        let Some(function) = field(node, "function") else {
            return Eval::default();
        };
        let arguments = field(node, "arguments");
        let site_node = match function.kind() {
            "attribute" => field(function, "attribute").unwrap_or(function),
            "identifier" => function,
            _ => arguments.unwrap_or(function),
        };
        let site = self.loc(site_node);
        let mut positional = Vec::new();
        let mut keywords = Vec::new();
        if let Some(arguments) = arguments {
            if arguments.kind() == "generator_expression" {
                positional.push(arguments);
            } else {
                for argument in named(arguments) {
                    match argument.kind() {
                        "keyword_argument" => {
                            if let (Some(name), Some(value)) =
                                (field(argument, "name"), field(argument, "value"))
                            {
                                keywords.push((self.text(self.file, name).to_string(), value));
                            }
                        }
                        "dictionary_splat" => keywords.push(("**".to_string(), argument)),
                        _ => positional.push(argument),
                    }
                }
            }
        }
        let args = Args {
            positional,
            keywords,
        };
        if function.kind() == "identifier" && self.text(self.file, function) == "super" {
            let builtin = self.lookup("super");
            if builtin.tys == [Ty::Builtin("super".to_string())] {
                return self.super_call(&args);
            }
        }
        if function.kind() == "attribute"
            && let (Some(object), Some(attribute)) =
                (field(function, "object"), field(function, "attribute"))
        {
            let receiver = self.eval(object);
            let name = self.text(self.file, attribute);
            if receiver.tys.is_empty() {
                return self.unknown_method_call(&receiver, name, &args, site);
            }
            let callee = self.attribute_of(&receiver, name, Some(attribute));
            return self.call_value(node, callee, Some(&receiver), &args, site);
        }
        let callee = self.eval(function);
        self.call_value(node, callee, None, &args, site)
    }

    /// `super()`: the bases of the class of the method around.
    fn super_call(&mut self, args: &Args<'t>) -> Eval {
        for &a in &args.positional {
            self.eval(a);
        }
        let mut owner = self.current_function();
        while let Some(f) = owner {
            if let Some(c) = self.funcs[f].class {
                let ty = Ty::Super(c, !self.funcs[f].is_classmethod);
                return Eval {
                    tys: vec![ty],
                    vals: Vec::new(),
                };
            }
            owner = self.funcs[f].enclosing;
        }
        Eval::default()
    }

    /// `x.name(…)` with nothing known about `x`.
    fn unknown_method_call(
        &mut self,
        receiver: &Eval,
        name: &str,
        args: &Args<'t>,
        site: Loc,
    ) -> Eval {
        let (positional, keywords) = self.eval_args(args);
        let mut result = Eval::default();
        let candidates: Vec<FnId> = match self.methods_by_name.get(name) {
            // A name many classes define (`get`, `close`) says nothing.
            Some(methods)
                if methods.len() <= 8 && !listed(VALUE_METHODS, name) && !is_dunder(name) =>
            {
                methods.clone()
            }
            _ => Vec::new(),
        };
        if !candidates.is_empty() {
            let keys: Vec<String> = candidates
                .iter()
                .map(|&f| self.funcs[f].key.clone())
                .collect();
            for key in &keys {
                result.add(self.slot_eval(&format!("R|{key}")));
            }
            let args = flat_args(&positional, &keywords);
            self.record_call(Callee::Candidates { keys }, args, site, String::new());
        } else if result.is_empty() {
            if listed(INSERTS, name) {
                // Most likely a container: what goes in comes out of it.
                let mut values = Vec::new();
                for e in positional.iter().chain(keywords.iter().map(|(_, e)| e)) {
                    values.extend(e.vals.clone());
                }
                for slot in receiver.slots() {
                    self.mark_out_parameter(&slot);
                    self.flow(&slot, values.clone(), &site);
                }
            } else if listed(GETTERS, name) {
                result.vals.extend(receiver.vals.clone());
            }
            if self.record && !listed(VALUE_METHODS, name) {
                self.facts.unresolved_calls += 1;
            }
        }
        result
    }

    fn eval_args(&mut self, args: &Args<'t>) -> (Vec<Eval>, Vec<(String, Eval)>) {
        let positional = args.positional.iter().map(|&a| self.eval(a)).collect();
        let keywords = args
            .keywords
            .iter()
            .map(|(name, a)| (name.clone(), self.eval(*a)))
            .collect();
        (positional, keywords)
    }

    fn call_value(
        &mut self,
        node: Node<'t>,
        callee: Eval,
        receiver: Option<&Eval>,
        args: &Args<'t>,
        site: Loc,
    ) -> Eval {
        let holder = callee.vals.iter().any(|v| matches!(v, Val::Slot(_)));
        let project = callee.tys.iter().any(|t| {
            matches!(
                t,
                Ty::Function(_) | Ty::Unbound(_) | Ty::Method(..) | Ty::Class(_) | Ty::Instance(_)
            )
        });
        let library: Vec<Ty> = callee
            .tys
            .iter()
            .filter(|t| matches!(t, Ty::Lib(..) | Ty::LibValue(..) | Ty::Builtin(_)))
            .cloned()
            .collect();
        if !library.is_empty() && !project && !holder {
            return self.library_call_value(&library, receiver, args, &site);
        }
        let (positional, keywords) = self.eval_args(args);
        let mut result = Eval::default();
        for ty in &library {
            let (library, function) = library_function(ty);
            self.library_call(&library, &function, &site);
        }
        if holder {
            result.add(self.indirect(node, callee.vals.clone(), &positional, &keywords, site));
            for ty in &callee.tys {
                match ty {
                    Ty::Class(c) => add_tys(&mut result.tys, vec![Ty::Instance(*c)]),
                    Ty::Function(f) | Ty::Method(f, _) | Ty::Unbound(f) => {
                        let tys = self.returns(*f);
                        add_tys(&mut result.tys, tys);
                    }
                    _ => {}
                }
            }
            return result;
        }
        if callee.tys.is_empty() {
            if self.record {
                self.facts.unresolved_calls += 1;
            }
            return result;
        }
        for ty in &callee.tys {
            match ty {
                Ty::Function(f) => {
                    result.add(self.direct(*f, false, &positional, &keywords, false, &site))
                }
                Ty::Unbound(f) => {
                    result.add(self.direct(*f, false, &positional, &keywords, true, &site))
                }
                Ty::Method(f, dynamic) => {
                    result.add(self.direct(*f, *dynamic, &positional, &keywords, false, &site))
                }
                Ty::Class(c) => result.add(self.construct(*c, &positional, &keywords, &site)),
                Ty::Instance(c) => {
                    if let Some(f) = self.find_method(*c, "__call__") {
                        result.add(self.direct(f, true, &positional, &keywords, false, &site));
                    }
                }
                _ => {}
            }
        }
        result
    }

    fn returns(&self, f: FnId) -> Vec<Ty> {
        self.slot_tys
            .get(&format!("R|{}", self.funcs[f].key))
            .cloned()
            .unwrap_or_default()
    }

    fn direct(
        &mut self,
        f: FnId,
        dynamic: bool,
        positional: &[Eval],
        keywords: &[(String, Eval)],
        drop_first: bool,
        site: &Loc,
    ) -> Eval {
        let args = self.map_args(f, positional, keywords, drop_first);
        let key = self.funcs[f].key.clone();
        self.record_call(
            Callee::Direct {
                key: key.clone(),
                dynamic,
            },
            args,
            site.clone(),
            String::new(),
        );
        self.slot_eval(&format!("R|{key}"))
    }

    fn construct(
        &mut self,
        c: ClassId,
        positional: &[Eval],
        keywords: &[(String, Eval)],
        site: &Loc,
    ) -> Eval {
        if let Some(init) = self.find_method(c, "__init__") {
            self.direct(init, false, positional, keywords, false, site);
        }
        Eval {
            tys: vec![Ty::Instance(c)],
            vals: self
                .find_method(c, "__call__")
                .map(|f| Val::Func(self.funcs[f].key.clone()))
                .into_iter()
                .collect(),
        }
    }

    /// Argument values per parameter of `f`.
    fn map_args(
        &self,
        f: FnId,
        positional: &[Eval],
        keywords: &[(String, Eval)],
        drop_first: bool,
    ) -> Vec<Vec<Val>> {
        let params = &self.funcs[f].params;
        let mut out = vec![Vec::new(); params.len()];
        let args = params.iter().position(|p| p.kind == ParamKind::Args);
        let kwargs = params.iter().position(|p| p.kind == ParamKind::Kwargs);
        for (i, e) in positional.iter().skip(usize::from(drop_first)).enumerate() {
            let index = match args {
                Some(a) if i >= a => a,
                _ => i,
            };
            if let Some(slot) = out.get_mut(index) {
                slot.extend(e.vals.iter().cloned());
            }
        }
        for (name, e) in keywords {
            let index = params
                .iter()
                .position(|p| p.kind == ParamKind::Plain && p.name == *name)
                .or(kwargs);
            if let Some(slot) = index.and_then(|i| out.get_mut(i)) {
                slot.extend(e.vals.iter().cloned());
            }
        }
        out
    }

    fn indirect(
        &mut self,
        node: Node<'t>,
        through: Vec<Val>,
        positional: &[Eval],
        keywords: &[(String, Eval)],
        site: Loc,
    ) -> Eval {
        let result = Eval {
            tys: Vec::new(),
            vals: vec![Val::Slot(format!("X|{}", site.key()))],
        };
        let text = elide(&collapse(self.text(self.file, node)), 80);
        self.record_call(
            Callee::Indirect {
                through,
                kind: IndirectKind::Callable,
            },
            flat_args(positional, keywords),
            site,
            text,
        );
        result
    }

    /// A call of library functions or built-ins.
    fn library_call_value(
        &mut self,
        callees: &[Ty],
        receiver: Option<&Eval>,
        args: &Args<'t>,
        site: &Loc,
    ) -> Eval {
        let (mut wrapper, mut calling, mut insert, mut getter) = (false, false, false, false);
        for ty in callees {
            let (library, function) = library_function(ty);
            self.library_call(&library, &function, site);
            let name = last_segment(&function);
            wrapper |= listed(WRAPPERS, name);
            match ty {
                Ty::Lib(..) => calling |= !listed(WRAPPERS, name),
                Ty::LibValue(..) => {
                    insert |= library == "std" && listed(INSERTS, name);
                    getter |= library == "std" && listed(GETTERS, name);
                    calling |= !(insert || getter || listed(WRAPPERS, name));
                }
                Ty::Builtin(builtin) => calling |= matches!(builtin.as_str(), "map" | "filter"),
                _ => {}
            }
        }
        let mut result = Eval::default();
        let mut handed = Vec::new();
        let arguments = args.positional.iter().map(|&a| (None, a));
        let keywords = args.keywords.iter().map(|(n, a)| (Some(n.as_str()), *a));
        for (keyword, argument) in arguments.chain(keywords).collect::<Vec<_>>() {
            let calls_it = keyword == Some("key") || (calling && !wrapper);
            if calls_it && argument.kind() == "lambda" {
                let e = self.folded(argument);
                result.vals.extend(e.vals);
                continue;
            }
            let e = self.eval(argument);
            if calls_it {
                self.handed_to_library(argument, &e);
            } else if wrapper {
                result.add(e);
            } else {
                handed.extend(e.vals.clone());
                if getter {
                    result.vals.extend(e.vals);
                }
            }
        }
        if let Some(receiver) = receiver {
            if insert {
                for slot in receiver.slots() {
                    self.mark_out_parameter(&slot);
                    self.flow(&slot, handed.clone(), site);
                }
            }
            if getter {
                result.vals.extend(receiver.vals.clone());
            }
        }
        for ty in callees {
            match ty {
                // Calling a library class makes an object of it.
                Ty::Lib(library, path) => {
                    let class = last_segment(path).starts_with(|c: char| c.is_ascii_uppercase());
                    let path = if class {
                        path.clone()
                    } else {
                        format!("{path}()")
                    };
                    add_tys(&mut result.tys, vec![Ty::LibValue(library.clone(), path)]);
                }
                Ty::LibValue(library, path) if !getter && !insert => {
                    let value = Ty::LibValue(library.clone(), format!("{path}()"));
                    add_tys(&mut result.tys, vec![value]);
                }
                _ => {}
            }
        }
        result
    }

    /// A value handed to a library that may call it: a project function is
    /// called on the current function's behalf; function values held in a
    /// variable make an indirect call.
    fn handed_to_library(&mut self, argument: Node<'t>, e: &Eval) {
        let site = self.loc(argument);
        if e.vals.iter().any(|v| matches!(v, Val::Slot(_))) {
            // Only what may be a function: a value passed along is mostly data.
            let callable = e.vals.iter().any(|v| matches!(v, Val::Func(_)))
                || e.tys.iter().any(|t| {
                    matches!(
                        t,
                        Ty::Function(_) | Ty::Unbound(_) | Ty::Method(..) | Ty::Callable
                    )
                });
            if callable {
                let text = elide(&collapse(self.text(self.file, argument)), 80);
                let kind = IndirectKind::Callable;
                let callee = Callee::Indirect {
                    through: e.vals.clone(),
                    kind,
                };
                self.record_call(callee, Vec::new(), site, text);
            }
            return;
        }
        let mut called: Vec<(String, bool)> = Vec::new();
        for ty in &e.tys {
            let (f, dynamic) = match ty {
                Ty::Function(f) | Ty::Unbound(f) => (*f, false),
                Ty::Method(f, dynamic) => (*f, *dynamic),
                Ty::Class(c) => match self.find_method(*c, "__init__") {
                    Some(f) => (f, false),
                    None => continue,
                },
                _ => continue,
            };
            called.push((self.funcs[f].key.clone(), dynamic));
        }
        for v in &e.vals {
            if let Val::Func(key) = v
                && key.contains("@λ")
            {
                called.push((key.clone(), false));
            }
        }
        for (key, dynamic) in called {
            let callee = Callee::Direct { key, dynamic };
            self.record_call(callee, Vec::new(), site.clone(), String::new());
        }
    }

    // ----- facts ---------------------------------------------------------------------

    fn record_call(&mut self, callee: Callee, args: Vec<Vec<Val>>, site: Loc, text: String) {
        if !self.record {
            return;
        }
        let caller = self.owner_key();
        self.note_owner(&caller);
        self.facts.calls.push(CallFact {
            caller,
            callee,
            site,
            args,
            text,
        });
    }

    fn library_call(&mut self, library: &str, function: &str, site: &Loc) {
        if !self.record {
            return;
        }
        let caller = self.owner_key();
        self.note_owner(&caller);
        self.facts.library_calls.push(LibraryCallFact {
            caller,
            library: library.to_string(),
            function: function.to_string(),
            site: site.clone(),
            scope: None,
            key: None,
        });
    }

    fn note_owner(&mut self, key: &str) {
        if key == self.files[self.file].init_key {
            self.used_inits.insert(self.file);
        }
    }

    fn flow(&mut self, dst: &str, values: Vec<Val>, site: &Loc) {
        if !self.record {
            return;
        }
        for src in values {
            if src != Val::Slot(dst.to_string()) {
                self.facts.flows.push(FlowFact {
                    dst: dst.to_string(),
                    src,
                    site: site.clone(),
                });
            }
        }
    }

    /// Storing into a parameter's contents (`handlers.append(f)`) reaches
    /// the caller's argument.
    fn mark_out_parameter(&mut self, slot: &str) {
        if !self.record || !slot.starts_with("P|") {
            return;
        }
        let own = self
            .owners
            .iter()
            .any(|o| slot.starts_with(&format!("P|{}|", o.key)))
            || self.frames.iter().any(|f| match f {
                Frame::Function(f) => slot.starts_with(&format!("P|{}|", self.funcs[*f].key)),
                _ => false,
            });
        if own && !self.facts.out_parameters.iter().any(|p| p == slot) {
            self.facts.out_parameters.push(slot.to_string());
        }
    }

    fn finish(mut self) -> TuFacts {
        let mut functions = Vec::new();
        for func in &self.funcs {
            functions.push(FnFact {
                is_definition: !func.is_abstract,
                in_interface: func.public,
                external_linkage: true,
                is_virtual: func.is_virtual,
                enclosing: func.enclosing.map(|e| self.funcs[e].key.clone()),
                ..fn_fact(
                    &func.key,
                    &func.name,
                    &func.qualified,
                    &func.signature,
                    func.kind,
                    &func.loc,
                )
            });
        }
        let lambdas_in: HashSet<String> = self
            .facts
            .functions
            .iter()
            .filter_map(|f| f.enclosing.clone())
            .collect();
        for (id, file) in self.files.iter().enumerate() {
            if !self.used_inits.contains(&id) && !lambdas_in.contains(&file.init_key) {
                continue;
            }
            let loc = Loc {
                file: file.relative.clone(),
                line: 1,
                column: 1,
            };
            functions.push(fn_fact(
                &file.init_key,
                "[module code]",
                &format!("[module code] {}", file.dotted),
                &format!("[module code] {}", file.relative),
                FnKind::StaticInit,
                &loc,
            ));
        }
        functions.append(&mut self.facts.functions);
        self.facts.functions = functions;
        self.facts.files = self.files.iter().map(|f| f.relative.clone()).collect();
        self.facts.module_of_file = self
            .files
            .iter()
            .map(|f| (f.relative.clone(), f.module.clone()))
            .collect();
        self.facts
    }
}

impl Func<'_> {
    /// The name the function is defined with.
    fn name_only(&self) -> String {
        last_segment(&self.qualified).to_string()
    }
}

struct Args<'t> {
    positional: Vec<Node<'t>>,
    keywords: Vec<(String, Node<'t>)>,
}

/// A function fact with the defaults of a Python definition.
fn fn_fact(
    key: &str,
    name: &str,
    qualified: &str,
    signature: &str,
    kind: FnKind,
    loc: &Loc,
) -> FnFact {
    FnFact {
        key: key.to_string(),
        name: name.to_string(),
        qualified: qualified.to_string(),
        signature: signature.to_string(),
        kind,
        loc: loc.clone(),
        is_definition: true,
        in_interface: false,
        external_linkage: false,
        access: Access::None,
        in_detail_namespace: false,
        is_virtual: false,
        enclosing: None,
        body: None,
        recovered: false,
    }
}

/// Argument values by position, keywords after.
fn flat_args(positional: &[Eval], keywords: &[(String, Eval)]) -> Vec<Vec<Val>> {
    positional
        .iter()
        .chain(keywords.iter().map(|(_, e)| e))
        .map(|e| e.vals.clone())
        .collect()
}

/// The library and library function a callee type names.
fn library_function(ty: &Ty) -> (String, String) {
    match ty {
        Ty::Lib(library, path) | Ty::LibValue(library, path) => (library.clone(), path.clone()),
        Ty::Builtin(name) => ("std".to_string(), name.clone()),
        _ => ("std".to_string(), String::new()),
    }
}

/// Objects of the classes in `tys`.
fn instances(tys: Vec<Ty>) -> Vec<Ty> {
    tys.into_iter()
        .filter_map(|t| match t {
            Ty::Class(c) => Some(Ty::Instance(c)),
            Ty::Lib(library, path) => Some(Ty::LibValue(library, path)),
            _ => None,
        })
        .collect()
}

/// `pantry.kitchen.Stove.heat` → `Stove.heat`.
fn short_name(qualified: &str) -> String {
    let parts: Vec<&str> = qualified.split('.').collect();
    match parts.as_slice() {
        [.., a, b] => format!("{a}.{b}"),
        _ => qualified.to_string(),
    }
}

/// The first syntax error in a tree, and whether it is a missing token.
fn first_error(root: Node) -> Option<(Node, bool)> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_missing() {
            return Some((node, true));
        }
        if node.is_error() {
            return Some((node, false));
        }
        if node.has_error() {
            let mut cursor = node.walk();
            let children: Vec<Node> = node.children(&mut cursor).collect();
            stack.extend(children.into_iter().rev());
        }
    }
    None
}
