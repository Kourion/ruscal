//! The analysis contract: everything the analyzer knows about a C++, Rust or
//! Python program, as plain data.
//!
//! The analysis produces a [`Program`]; the graph views consume it. Nothing
//! here has behaviour beyond small lookups. Entities refer to each other by
//! index (`FunctionId`, `ModuleId`, `SlotId`) into the vectors of `Program`.
//!
//! Vocabulary
//! - **Module**: a directory of the project that contains source files (C++),
//!   a Rust module, or a Python package (a directory with `__init__.py`).
//!   Functions belong to the module of the file that defines them.
//! - **Public interface**: functions declared in a header with external
//!   linkage (and public access, for methods); for Rust, visible outside their
//!   module; for Python, exported by their package. Everything else is
//!   internal.
//! - **Slot**: a place that can hold a function value: a variable, a
//!   parameter, a struct field, a function's return value, or an indirect
//!   call site. The analysis tracks which functions may reach each slot.
//! - **Flow**: a function value moving into a slot, either from a function
//!   whose address is taken or from another slot.

use std::path::PathBuf;
use std::sync::Arc;

pub type ModuleId = usize;
pub type FunctionId = usize;
pub type SlotId = usize;

/// A position in a project file. `file` is relative to the project root.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Location {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

impl Location {
    pub fn short(&self) -> String {
        format!("{}:{}", self.file, self.line)
    }
}

/// A language ruscal analyses. C++ and Rust can be analysed together; Python
/// is analysed on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Language {
    Cpp,
    Rust,
    Python,
}

impl Language {
    pub fn label(self) -> &'static str {
        match self {
            Language::Cpp => "C++",
            Language::Rust => "Rust",
            Language::Python => "Python",
        }
    }

    /// `cpp` (or `c++`, `cxx`), `rust` (or `rs`), `python` (or `py`).
    pub fn parse(text: &str) -> Option<Language> {
        match text.trim().to_ascii_lowercase().as_str() {
            "cpp" | "c++" | "cxx" => Some(Language::Cpp),
            "rust" | "rs" => Some(Language::Rust),
            "python" | "py" => Some(Language::Python),
            _ => None,
        }
    }

    /// `C++`, `C++ and Rust`.
    pub fn list(languages: &[Language]) -> String {
        let labels: Vec<&str> = languages.iter().map(|l| l.label()).collect();
        match labels.split_last() {
            None => String::new(),
            Some((last, [])) => last.to_string(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Program {
    /// Increases with every re-analysis.
    pub generation: u64,
    /// Absolute project root; `Location::file` is relative to it.
    pub root: PathBuf,
    /// The languages analysed, sorted.
    pub languages: Vec<Language>,
    pub modules: Vec<Module>,
    pub functions: Vec<Function>,
    pub calls: Vec<Call>,
    pub slots: Vec<Slot>,
    pub flows: Vec<Flow>,
    pub indirect_sites: Vec<IndirectSite>,
    /// Libraries the project links, declares, includes, imports or calls
    /// into, sorted by name (`std`, `libc`, a CMake package, a Rust crate, a
    /// Python distribution).
    pub libraries: Vec<Library>,
    pub library_calls: Vec<LibraryCall>,
    /// Where project files include a library's header (C++) or import one
    /// of its modules (Python): one per file and library.
    pub library_includes: Vec<LibraryInclude>,
    /// Where project files name other project files, other than by a
    /// call: one per file, file named and kind, at its first place.
    pub dependencies: Vec<Dependency>,
    pub diagnostics: Vec<Diagnostic>,
    pub stats: Stats,
}

/// How a project file names another one, other than by calling into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DependencyKind {
    /// `#include "other.hpp"`.
    Include,
    /// `class Other;`: a type named without including its header.
    ForwardDeclaration,
    /// A Python import at module level, run as the module loads.
    Import,
    /// A Python import inside a function, run when the function is called.
    DeferredImport,
    /// A Python import under `if TYPE_CHECKING:`, run by type checkers only.
    TypeCheckingImport,
}

impl DependencyKind {
    pub fn label(self) -> &'static str {
        match self {
            DependencyKind::Include => "include",
            DependencyKind::ForwardDeclaration => "forward declaration",
            DependencyKind::Import => "import",
            DependencyKind::DeferredImport => "import inside a function",
            DependencyKind::TypeCheckingImport => "TYPE_CHECKING import",
        }
    }
}

/// A project file (the file of `site`) names the project file `target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub kind: DependencyKind,
    pub site: Location,
    /// Relative to the root, like `Location::file`.
    pub target: String,
}

/// A library outside the project. Its own code is not analysed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub name: String,
    /// How the build files link it (`OpenSSL::SSL`, `OpenSSL::Crypto`), or
    /// how a Python project's dependency files declare it
    /// (`pyproject.toml: requests>=2.31`). Empty when they do not, as for
    /// `std` or a Rust crate.
    pub linked_as: Vec<String>,
}

impl Library {
    pub fn is_linked(&self) -> bool {
        !self.linked_as.is_empty()
    }
}

/// A project file includes a library's header, or imports a module of a
/// Python library.
#[derive(Debug, Clone)]
pub struct LibraryInclude {
    /// Index into [`Program::libraries`].
    pub library: usize,
    /// The module of the including file.
    pub module: ModuleId,
    /// The `#include` directive or `import` statement.
    pub site: Location,
    /// The header as written: `openssl/ssl.h`; for Python the module
    /// imported: `numpy.linalg`.
    pub header: String,
    /// Whether the compiler found the header. When it did not, calls into
    /// the library are unknown.
    pub found: bool,
}

/// A call from a project function into a library. The library's own
/// functions are not part of the program; only who calls what is kept.
#[derive(Debug, Clone)]
pub struct LibraryCall {
    pub caller: FunctionId,
    /// Index into [`Program::libraries`].
    pub library: usize,
    /// The library function, e.g. `vector::push_back` or `Vec::push`.
    pub function: String,
    pub site: Location,
}

#[derive(Debug, Clone)]
pub struct Module {
    /// Directory relative to the root, `/`-separated. Empty for the root.
    pub path: String,
    /// Files of this module, relative to the root.
    pub files: Vec<String>,
}

impl Module {
    pub fn display_name(&self) -> &str {
        if self.path.is_empty() {
            "(root)"
        } else {
            &self.path
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FunctionKind {
    Free,
    Method,
    StaticMethod,
    Constructor,
    Destructor,
    Lambda,
    /// Synthetic: initialisers of namespace-scope variables in one file.
    StaticInit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Visibility {
    Public,
    Internal,
}

#[derive(Debug, Clone)]
pub struct Function {
    /// Stable identity across re-analyses (the clang USR).
    pub key: String,
    /// Short name: `publish`, `Controller`, `λ`.
    pub name: String,
    /// Qualified name: `core::EventBus::publish`.
    pub qualified: String,
    /// Name with parameter types: `publish(const Event &)`.
    pub signature: String,
    pub kind: FunctionKind,
    pub module: ModuleId,
    /// Definition if the project defines it, otherwise first declaration.
    pub location: Location,
    pub visibility: Visibility,
    pub is_virtual: bool,
    pub has_body: bool,
    /// For lambdas: the function the lambda is written in.
    pub enclosing: Option<FunctionId>,
    /// For virtual methods: the methods that override it, transitively.
    pub overridden_by: Vec<FunctionId>,
}

/// How a call reaches its callee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CallKind {
    /// Statically bound call.
    Direct,
    /// Virtual dispatch: one edge per possible override.
    Virtual,
    /// Through a pointer or reference to function.
    FunctionPointer,
    /// Through a pointer to member function (`(obj.*pmf)()`).
    MemberPointer,
    /// Through a callable object: `std::function`, a template parameter,
    /// `std::invoke`.
    Callable,
    /// Template-dependent call resolved by name to an overload set, a Rust
    /// call through a generic parameter, or a Python method call on an object
    /// of unknown type: any implementation.
    Dependent,
    /// Found only by name in the source text: in code the compiler could not
    /// resolve (a header not found, an inactive `#if` block, a macro).
    ByName,
}

impl CallKind {
    pub fn label(self) -> &'static str {
        match self {
            CallKind::Direct => "direct",
            CallKind::Virtual => "virtual",
            CallKind::FunctionPointer => "function pointer",
            CallKind::MemberPointer => "member pointer",
            CallKind::Callable => "callable object",
            CallKind::Dependent => "generic",
            CallKind::ByName => "by name",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Call {
    pub caller: FunctionId,
    pub callee: FunctionId,
    pub kind: CallKind,
    pub site: Location,
    /// For indirect calls: the call-site slot the target was resolved through.
    pub via: Option<SlotId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlotKind {
    Global,
    Local,
    Parameter,
    Field,
    Return,
    /// The callee position of an indirect call.
    CallSite,
    /// The value produced by an indirect call.
    CallResult,
}

impl SlotKind {
    pub fn label(self) -> &'static str {
        match self {
            SlotKind::Global => "global",
            SlotKind::Local => "local",
            SlotKind::Parameter => "parameter",
            SlotKind::Field => "field",
            SlotKind::Return => "return value",
            SlotKind::CallSite => "indirect call",
            SlotKind::CallResult => "call result",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Slot {
    /// Stable identity across re-analyses.
    pub key: String,
    /// Human-readable: `Task::run`, `add_task(fn)`, `return of find_factory`.
    pub name: String,
    pub kind: SlotKind,
    pub location: Option<Location>,
    /// Function the slot belongs to (locals, parameters, returns, call sites).
    pub owner: Option<FunctionId>,
    /// Functions whose address may be held here.
    pub targets: Vec<FunctionId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlowSource {
    /// The function's address is taken (or a lambda is created) here.
    Function(FunctionId),
    /// Copied from another slot.
    Slot(SlotId),
}

#[derive(Debug, Clone)]
pub struct Flow {
    pub from: FlowSource,
    pub to: SlotId,
    /// Where the assignment happens, when known.
    pub site: Option<Location>,
}

/// One place where the program calls through a pointer or callable.
#[derive(Debug, Clone)]
pub struct IndirectSite {
    pub caller: FunctionId,
    /// The `SlotKind::CallSite` slot of this site.
    pub slot: SlotId,
    pub kind: CallKind,
    pub site: Location,
    /// Source text of the call, e.g. `task.run(task.context)`.
    pub text: String,
    pub targets: Vec<FunctionId>,
}

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub location: Option<Location>,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub translation_units: usize,
    pub files: usize,
    pub parse_seconds: f64,
    /// Calls the analysis could not resolve (e.g. dependent member calls).
    pub unresolved_calls: usize,
    /// Call edges found only by name in the source text.
    pub by_name_calls: usize,
}

impl Program {
    /// The module with this path, if any.
    pub fn module_by_path(&self, path: &str) -> Option<ModuleId> {
        self.modules.iter().position(|m| m.path == path)
    }

    pub fn function_by_key(&self, key: &str) -> Option<FunctionId> {
        self.functions.iter().position(|f| f.key == key)
    }

    pub fn slot_by_key(&self, key: &str) -> Option<SlotId> {
        self.slots.iter().position(|s| s.key == key)
    }
}

/// What the analysis loop reports to its consumers.
#[derive(Debug, Clone)]
pub enum AnalysisEvent {
    /// A (re-)analysis started; `reason` says why.
    Started {
        reason: String,
    },
    Finished(Arc<Program>),
    Failed(String),
}
