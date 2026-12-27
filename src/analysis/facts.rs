//! Raw facts about one translation unit (or one Rust workspace), keyed by
//! strings.
//!
//! This is the vocabulary inside the analysis group: `project` describes what
//! to parse ([`TuSpec`]), `extract` turns one C++ translation unit and `rust`
//! one Cargo workspace into [`TuFacts`], and `link` merges all facts into a
//! `model::Program`. Facts are deliberately dumb: no ids, no cross-references
//! beyond string keys, so each translation unit can be cached and replaced on
//! its own.
//!
//! Key conventions (all keys are strings):
//! - functions: the clang USR of the (template-normalised) declaration; for
//!   Rust `rs:` plus the item path; closures and lambdas
//!   `<enclosing key>@λ<line offset>:<column>`
//! - slots:
//!   - `V|<usr>`        variable or structured binding
//!   - `F|<usr>`        struct/class field (one slot per field, not per object)
//!   - `P|<fn>|<i>`     parameter `i` of function `<fn>`
//!   - `R|<fn>`         return value of function `<fn>`
//!   - `S|<site>`       callee position of an indirect call at `<site>`
//!   - `X|<site>`       result of the indirect call at `<site>`

use std::path::{Path, PathBuf};

/// File extensions of C++ headers, matched without regard to case.
pub const HEADER_EXTENSIONS: &[&str] =
    &["h", "hh", "hpp", "hxx", "h++", "ipp", "inl", "tpp", "tcc"];

/// Whether a file is a header (declarations there can form a public interface).
pub fn is_header(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| HEADER_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// A library the build files name: a package they find, or a library they
/// link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildLibrary {
    /// The name ruscal shows and names headers after: `spdlog`, `OpenSSL`,
    /// `dl`. A `find_package` name when one matches.
    pub name: String,
    /// What the build links under this name, as written there after
    /// expanding variables (`OpenSSL::SSL`, `OpenSSL::Crypto`). Empty for a
    /// package the build finds but never links.
    pub linked_as: Vec<String>,
}

/// One translation unit to parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuSpec {
    /// Absolute path of the source file.
    pub file: PathBuf,
    /// Compiler arguments for libclang (no compiler, no output, no file).
    pub args: Vec<String>,
}

/// A position; `file` is relative to the project root.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Loc {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

impl Loc {
    pub fn key(&self) -> String {
        format!("{}:{}:{}", self.file, self.line, self.column)
    }
}

#[derive(Debug, Clone, Default)]
pub struct TuFacts {
    pub main_file: PathBuf,
    /// Project files (relative) whose declarations this TU saw. A change in
    /// any of them requires re-extracting this TU.
    pub files: Vec<String>,
    /// Module path of a file where the language defines modules (Rust's
    /// module tree); other files belong to their directory.
    pub module_of_file: Vec<(String, String)>,
    pub functions: Vec<FnFact>,
    pub slots: Vec<SlotFact>,
    pub flows: Vec<FlowFact>,
    pub calls: Vec<CallFact>,
    /// (overrider, overridden) method pairs.
    pub overrides: Vec<(String, String)>,
    /// Calls from project functions into libraries (one per caller, library
    /// and library function).
    pub library_calls: Vec<LibraryCallFact>,
    /// `#include` directives in project files that name a library's header
    /// (one per file and library).
    pub library_includes: Vec<LibraryIncludeFact>,
    /// Where project files name other project files: `#include`s of project
    /// headers, forward declarations of project types, Python imports of
    /// project modules. Used to find circular dependencies.
    pub uses: Vec<UseFact>,
    /// Where project types (C++ classes, structs and unions) are defined:
    /// their USR and the definition's position. Forward declarations of
    /// them name their USR.
    pub type_definitions: Vec<(String, Loc)>,
    /// Project files this TU reached through `#include`, including those
    /// without declarations of their own. A change in any of them requires
    /// re-extracting this TU too.
    pub included_files: Vec<String>,
    /// Parameter slots (`P|fn|i`) the function puts values into, through a
    /// reference or a shared container (`v.push(f)`, `cell.set(f)`): what
    /// goes in flows back out to the callers' arguments.
    pub out_parameters: Vec<String>,
    pub diagnostics: Vec<(Option<Loc>, String)>,
    pub unresolved_calls: usize,
    pub parse_seconds: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FnKind {
    Free,
    Method,
    StaticMethod,
    Constructor,
    Destructor,
    Lambda,
    StaticInit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Access {
    None,
    Public,
    Protected,
    Private,
}

/// One declaration or definition of a function as seen in one TU.
#[derive(Debug, Clone)]
pub struct FnFact {
    pub key: String,
    pub name: String,
    pub qualified: String,
    pub signature: String,
    pub kind: FnKind,
    pub loc: Loc,
    pub is_definition: bool,
    /// Declared where other modules can see it: in a C++ header, or a Rust
    /// item visible outside its own module.
    pub in_interface: bool,
    pub external_linkage: bool,
    pub access: Access,
    /// Declared inside a `detail`/`internal`/`impl` namespace.
    pub in_detail_namespace: bool,
    pub is_virtual: bool,
    /// For lambdas and static initialisers: the enclosing function, if any.
    pub enclosing: Option<String>,
    /// For definitions: where the body starts and ends, for the search of
    /// calls by name.
    pub body: Option<Span>,
    /// Read from the source text because the compiler took the declaration
    /// for something else: `void f(lib::type<T> x) { … }` with `lib`
    /// unknown parses as a variable. Only calls found by name reach it.
    pub recovered: bool,
}

/// Where a piece of source starts and ends.
pub type Span = (Loc, Loc);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlotKindFact {
    Global,
    Local,
    Parameter,
    Field,
}

/// A named slot declared in the source (variables, parameters, fields).
#[derive(Debug, Clone)]
pub struct SlotFact {
    pub key: String,
    pub name: String,
    pub kind: SlotKindFact,
    pub loc: Loc,
    /// Function the slot is declared in (locals and parameters).
    pub owner: Option<String>,
}

/// A value: either a function constant or the contents of a slot.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Val {
    Func(String),
    Slot(String),
}

/// `dst` may receive `src` (assignment, initialisation, return, …).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FlowFact {
    pub dst: String,
    pub src: Val,
    pub site: Loc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndirectKind {
    FunctionPointer,
    MemberPointer,
    Callable,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Callee {
    /// A known function; `dynamic` marks virtual dispatch.
    Direct { key: String, dynamic: bool },
    /// Through the values in `through`.
    Indirect {
        through: Vec<Val>,
        kind: IndirectKind,
    },
    /// Template-dependent call: any of these overloads.
    Candidates { keys: Vec<String> },
}

/// A call into code outside the project. Nothing about the library's own
/// internals is kept: only who calls which library, and which function.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LibraryCallFact {
    pub caller: String,
    /// `std`, `libc`, a CMake package or include directory, a Rust crate.
    pub library: String,
    /// The library function, e.g. `vector::push_back`, `Vec::push`.
    pub function: String,
    pub site: Loc,
    /// The library function's outermost namespace or class (`cv`,
    /// `spdlog`, `std`), to tell the library of calls written with it where
    /// the compiler did not find the library's headers.
    pub scope: Option<String>,
    /// The callee's function key. A project header included as a system
    /// header (`-isystem`) makes a project function look like a library
    /// one; the link step turns such calls back into project calls.
    pub key: Option<String>,
}

/// A project file includes a library's header.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LibraryIncludeFact {
    /// Where the `#include` is.
    pub site: Loc,
    pub library: String,
    /// The header as written in the directive: `openssl/ssl.h`.
    pub header: String,
    /// Whether the compiler found the header. Calls into a library whose
    /// headers it did not find stay unknown.
    pub found: bool,
}

/// How a project file names another project file, other than by calling
/// into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UseKind {
    /// `#include "other.hpp"`.
    Include,
    /// `class Other;`: the type is named without including its header.
    ForwardDeclaration,
    /// A Python import at module level.
    Import,
    /// A Python import inside a function body: it runs when the function
    /// is called, after both modules have loaded.
    DeferredImport,
    /// A Python import under `if TYPE_CHECKING:`: only type checkers run
    /// it.
    TypeCheckingImport,
}

/// What a [`UseFact`] names.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UseTarget {
    /// A project file, relative to the root.
    File(String),
    /// A project type by its USR; the link step finds the file that
    /// defines it.
    Type(String),
}

/// A project file names another one at `site`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UseFact {
    pub site: Loc,
    pub target: UseTarget,
    pub kind: UseKind,
}

#[derive(Debug, Clone)]
pub struct CallFact {
    /// Key of the calling function.
    pub caller: String,
    pub callee: Callee,
    pub site: Loc,
    /// Values passed, per argument position.
    pub args: Vec<Vec<Val>>,
    /// Source text of the call (filled for indirect calls).
    pub text: String,
}
