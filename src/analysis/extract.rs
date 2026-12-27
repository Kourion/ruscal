//! Extracts facts from one translation unit with libclang.
//!
//! This is the only module that talks to libclang. It parses a source file,
//! walks every declaration located in a project file (system headers are
//! skipped), and records, per translation unit:
//!
//! - functions (declarations and definitions, lambdas included),
//! - calls, classified as direct, virtual, indirect (through a pointer,
//!   member pointer or callable object) or template-dependent,
//! - flows of values into slots (variables, parameters, fields, return
//!   values), which later let the linker work out which functions an
//!   indirect call can reach.
//!
//! Values are tracked with a small expression evaluator ([`Walker::eval`]):
//! it turns an expression into the functions it denotes (`&f`, `f`, a
//! lambda) and the slots it reads (`x`, `obj.field`, `f()`'s return value).
//! Standard-library containers and wrappers are treated as transparent:
//! whatever is put into a `std::vector` or `std::function` is assumed to come
//! back out of it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use clang::diagnostic::Severity;
use clang::token::TokenKind;
use clang::{Accessibility, Clang, Entity, EntityKind as K, Index, Linkage, Type, TypeKind};

use super::by_name;
use super::facts::{
    Access, CallFact, Callee, FlowFact, FnFact, FnKind, IndirectKind, LibraryCallFact,
    LibraryIncludeFact, Loc, SlotFact, SlotKindFact, Span, TuFacts, TuSpec, UseFact, UseKind,
    UseTarget, Val, is_header,
};

/// Namespaces whose functions never count as a public interface.
const DETAIL_NAMESPACES: &[&str] = &["detail", "details", "internal", "impl", "priv"];
const MAX_DIAGNOSTICS_PER_TU: usize = 20;

pub struct Extractor<'c> {
    /// The loaded libclang, for parser threads.
    clang: Option<&'c Clang>,
    /// The libclang index, or why libclang could not be loaded.
    index: Result<Index<'c>, String>,
}

/// Loads libclang and runs `body` with an extractor. libclang can be loaded
/// only once per process at a time: other callers wait until `body` returns,
/// so `body` should run for as long as extraction is needed. Without libclang the extractor still exists (a
/// Rust-only project needs none) and [`Extractor::check`] says why not.
pub fn with_extractor<R>(body: impl FnOnce(&mut Extractor<'_>) -> R) -> R {
    // A second caller in the same process (tests run in parallel) waits for
    // the first instead of failing to load libclang.
    static LIBCLANG: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _only_one = LIBCLANG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match Clang::new() {
        Ok(clang) => {
            let index = Index::new(&clang, false, false);
            body(&mut Extractor {
                clang: Some(&clang),
                index: Ok(index),
            })
        }
        Err(e) => body(&mut Extractor {
            clang: None,
            index: Err(format!("cannot load libclang: {e}")),
        }),
    }
}

/// The loaded libclang, handed to parser threads.
struct SharedClang<'c>(&'c Clang);

// SAFETY: `Clang` is neither `Send` nor `Sync` because clang-sys keeps the
// loaded library in a thread-local. Every parser thread installs that same
// library with `clang_sys::set_library` before it calls libclang, and
// creates its own `Index`; libclang supports one index per thread. The
// threads end before `with_extractor` drops the `Clang`.
unsafe impl Send for SharedClang<'_> {}

impl<'c> SharedClang<'c> {
    fn get(&self) -> &'c Clang {
        self.0
    }
}

/// Stack size of a parser thread: the walk recurses into deep expressions.
const PARSER_STACK: usize = 8 << 20;

/// Extra arguments for every parse. Warnings are of no use here, and clang
/// would print one to stderr for every warning flag only GCC knows. A
/// header that is not found, or the 20th error, is fatal to clang: it then
/// stops instantiating templates, and every later call that needs one
/// (`start("x")` taking a `std::string`) goes unresolved. One missing
/// library header easily causes twenty errors, so keep going after fatal
/// errors and do not count errors at all. A shared header must be built
/// with the same arguments, or clang rejects it.
const PARSE_ARGS: &[&str] = &["-w", "-ferror-limit=0", "-Wno-fatal-errors"];

impl Extractor<'_> {
    /// Whether C++ can be parsed; the reason when not.
    pub fn check(&self) -> Result<(), String> {
        self.index.as_ref().map(|_| ()).map_err(Clone::clone)
    }

    /// Runs `job` on every item, on up to `jobs` threads with an extractor
    /// each, and returns the results in the order of `items`.
    pub fn run_parallel<T: Sync, R: Send>(
        &mut self,
        items: &[T],
        jobs: usize,
        job: impl Fn(&mut Extractor<'_>, &T) -> R + Sync,
    ) -> Vec<R> {
        let threads = jobs.min(items.len());
        let clang = match self.clang {
            Some(clang) if threads > 1 && self.index.is_ok() => clang,
            _ => return items.iter().map(|item| job(self, item)).collect(),
        };
        let library = clang_sys::get_library();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results: std::sync::Mutex<Vec<Option<R>>> =
            std::sync::Mutex::new(items.iter().map(|_| None).collect());
        std::thread::scope(|scope| {
            for n in 0..threads {
                let shared = SharedClang(clang);
                let library = library.clone();
                let (job, next, results) = (&job, &next, &results);
                std::thread::Builder::new()
                    .name(format!("parser {n}"))
                    .stack_size(PARSER_STACK)
                    .spawn_scoped(scope, move || {
                        clang_sys::set_library(library);
                        let clang = shared.get();
                        let mut worker = Extractor {
                            clang: Some(clang),
                            index: Ok(Index::new(clang, false, false)),
                        };
                        loop {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(item) = items.get(i) else {
                                break;
                            };
                            let result = job(&mut worker, item);
                            results.lock().unwrap_or_else(|p| p.into_inner())[i] = Some(result);
                        }
                        drop(worker);
                        clang_sys::set_library(None);
                    })
                    .expect("spawn a parser thread");
            }
        });
        results
            .into_inner()
            .unwrap_or_else(|p| p.into_inner())
            .into_iter()
            .map(|r| r.expect("every item was parsed"))
            .collect()
    }

    /// Precompiles `header` into `out` with `args`, skipping every function
    /// body clang can do without: the declarations stay, so calls into the
    /// header still resolve. Fails when the header has errors or reaches a
    /// file of the project below `root`, which would lose its bodies.
    pub fn precompile(
        &mut self,
        root: &Path,
        header: &Path,
        args: &[String],
        out: &Path,
    ) -> Result<(), String> {
        let index = self.index.as_ref().map_err(Clone::clone)?;
        let mut all = vec!["-x".to_string(), "c++-header".to_string()];
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if arg == "-x" {
                rest.next();
            } else if !arg.starts_with("-x") {
                all.push(arg.clone());
            }
        }
        all.extend(PARSE_ARGS.iter().map(|a| a.to_string()));
        let tu = index
            .parser(header)
            .arguments(&all)
            .incomplete(true)
            .skip_function_bodies(true)
            .keep_going(true)
            .detailed_preprocessing_record(true)
            .parse()
            .map_err(|err| format!("libclang could not parse ({err:?})"))?;
        if let Some(error) = tu
            .get_diagnostics()
            .into_iter()
            .find(|d| d.get_severity() >= Severity::Error)
        {
            return Err(error.get_text());
        }
        let mut project = HashMap::new();
        for child in tu.get_entity().get_children() {
            let file = if child.get_kind() == K::InclusionDirective {
                child.get_file()
            } else if child.is_in_system_header() {
                None
            } else {
                child
                    .get_location()
                    .and_then(|at| at.get_file_location().file)
            };
            let Some(path) = file.map(|f| f.get_path()) else {
                continue;
            };
            if *project
                .entry(path.clone())
                .or_insert_with(|| super::shared::in_project(root, &path))
            {
                return Err(format!("it reaches the project file {}", path.display()));
            }
        }
        tu.save(out)
            .map_err(|err| format!("could not save ({err:?})"))
    }

    /// Parses one translation unit and returns its facts. `root` must be the
    /// canonical project root; only declarations below it are recorded.
    /// `libraries` are the names of the libraries the build files name,
    /// linked ones first; headers are named after them where they match.
    /// `shared` is a header precompiled by [`Extractor::precompile`] with the
    /// unit's arguments; the unit is parsed without it if clang rejects it.
    pub fn extract(
        &mut self,
        root: &Path,
        spec: &TuSpec,
        libraries: &[String],
        shared: Option<&Path>,
    ) -> TuFacts {
        let started = Instant::now();
        let mut facts = TuFacts {
            main_file: spec.file.clone(),
            ..TuFacts::default()
        };
        let index = match &self.index {
            Ok(index) => index,
            Err(reason) => {
                facts.diagnostics.push((None, reason.clone()));
                return facts;
            }
        };
        let mut args = spec.args.clone();
        args.extend(PARSE_ARGS.iter().map(|a| a.to_string()));
        // The detailed record holds the `#include` directives that
        // `record_includes` reads.
        let parse = |args: &[String]| {
            index
                .parser(&spec.file)
                .arguments(args)
                .skip_function_bodies(false)
                .keep_going(true)
                .detailed_preprocessing_record(true)
                .parse()
        };
        let parsed = match shared {
            Some(pch) => {
                let mut with = args.clone();
                with.push("-include-pch".to_string());
                with.push(pch.display().to_string());
                let refusal = match parse(&with) {
                    Ok(tu) => match refusal_of_shared_header(&tu) {
                        None => Ok(tu),
                        Some(reason) => Err(reason),
                    },
                    Err(err) => Err(format!("{err:?}")),
                };
                refusal.or_else(|reason| {
                    crate::debug!(
                        "{}: clang refused the shared header ({reason}); parsing without it",
                        spec.file.display()
                    );
                    parse(&args)
                })
            }
            None => parse(&args),
        };
        match parsed {
            Err(err) => {
                facts.diagnostics.push((
                    None,
                    format!(
                        "{}: libclang could not parse ({err:?})",
                        spec.file.display()
                    ),
                ));
            }
            Ok(tu) => {
                let mut walker = Walker::new(root, &spec.args, libraries, &mut facts);
                for diagnostic in tu.get_diagnostics() {
                    if diagnostic.get_severity() >= Severity::Error {
                        let at = diagnostic.get_location().get_file_location();
                        let loc =
                            at.file
                                .and_then(|f| walker.relative(&f.get_path()))
                                .map(|file| Loc {
                                    file,
                                    line: at.line,
                                    column: at.column,
                                });
                        walker.diagnostic(loc, diagnostic.get_text());
                    }
                }
                walker.visit_translation_unit(tu.get_entity());
                if let Some(main) = tu.get_file(&spec.file) {
                    walker.record_includes(main);
                }
                walker.finish();
            }
        }
        facts.parse_seconds = started.elapsed().as_secs_f64();
        facts
    }
}

/// Why clang refused the precompiled header, if it did: it was built from
/// other arguments, or a header in it changed since.
fn refusal_of_shared_header(tu: &clang::TranslationUnit<'_>) -> Option<String> {
    tu.get_diagnostics().iter().find_map(|d| {
        let text = d.get_text();
        (d.get_severity() >= Severity::Error
            && [
                "precompiled header",
                "precompiled file",
                "PCH file",
                "AST file",
            ]
            .iter()
            .any(|phrase| text.contains(phrase)))
        .then_some(text)
    })
}

/// Where the code being walked runs.
#[derive(Clone, Default)]
struct Ctx {
    /// Key of the enclosing function.
    function: Option<String>,
    /// Outside any function: the namespace-scope initialiser being walked.
    /// Calls found here belong to a synthetic "static init" function.
    initialiser: Option<Loc>,
}

/// How a call expression reaches its target(s).
enum CallShape<'tu> {
    Direct {
        key: String,
        dynamic: bool,
        args: Vec<Entity<'tu>>,
    },
    /// `std::make_unique<T>(…)`: the constructors of `T` that fit.
    Constructors {
        keys: Vec<String>,
        args: Vec<Entity<'tu>>,
    },
    Indirect {
        through: Vec<Val>,
        kind: IndirectKind,
        args: Vec<Entity<'tu>>,
    },
    /// Template-dependent call to an overload set.
    Dependent {
        keys: Vec<String>,
        args: Vec<Entity<'tu>>,
    },
    /// A call into the standard library or another non-project function.
    Library {
        target: Entity<'tu>,
        is_constructor: bool,
        object: Option<Entity<'tu>>,
        args: Vec<Entity<'tu>>,
    },
    /// Conversion of a lambda to a function pointer (`+[]{}`).
    LambdaConversion {
        object: Option<Entity<'tu>>,
    },
    Unresolved,
    Ignored,
}

struct Walker<'f> {
    root: PathBuf,
    /// `-I`/`-isystem` directories, longest first, to name libraries by.
    include_dirs: Vec<PathBuf>,
    /// Libraries the build files name, linked ones first.
    known_libraries: Vec<String>,
    library_names: HashMap<PathBuf, String>,
    library_seen: HashSet<(String, String, String)>,
    /// Keys of the functions this unit declares in project files.
    declared: HashSet<String>,
    facts: &'f mut TuFacts,
    files: BTreeSet<String>,
    path_cache: HashMap<PathBuf, Option<String>>,
    slot_keys: HashSet<String>,
    flows: HashSet<FlowFact>,
    static_inits: HashSet<String>,
    /// Project files as code only (see `by_name::code_only`), for reading
    /// declarations the compiler misread.
    sources: HashMap<String, Option<Rc<SourceText>>>,
    /// Inside a template, where calls may depend on template parameters.
    /// Elsewhere a dependent call is clang's recovery from an error.
    in_template: bool,
}

/// A file's code without comments and literals, and where its lines start.
struct SourceText {
    code: Vec<u8>,
    line_starts: Vec<usize>,
}

impl SourceText {
    fn new(text: &str) -> Self {
        let code = by_name::code_only(text);
        let line_starts = std::iter::once(0)
            .chain(
                code.iter()
                    .enumerate()
                    .filter(|(_, b)| **b == b'\n')
                    .map(|(i, _)| i + 1),
            )
            .collect();
        SourceText { code, line_starts }
    }

    /// Byte offset of a 1-based line and byte column.
    fn offset(&self, line: u32, column: u32) -> Option<usize> {
        let start = *self.line_starts.get((line as usize).checked_sub(1)?)?;
        let offset = start + (column as usize).checked_sub(1)?;
        (offset <= self.code.len()).then_some(offset)
    }

    /// 1-based line and column of a byte offset.
    fn position(&self, offset: usize) -> (u32, u32) {
        let line = self.line_starts.partition_point(|&s| s <= offset);
        let column = offset - self.line_starts[line - 1] + 1;
        (line as u32, column as u32)
    }
}

/// The text after a declared name when it reads as a function declarator:
/// `name(parameters) qualifiers { body }`, or the same ending in `;`.
struct Declarator {
    /// Offsets of `(` and its `)`.
    parens: (usize, usize),
    /// Offsets of the body's `{` and its `}`.
    body: Option<(usize, usize)>,
    /// Every parameter declares a name, as in `T x` or `A&&... a`, which an
    /// expression in parentheses does not.
    named_parameters: bool,
    /// `void` stands right before the name.
    after_void: bool,
}

impl Declarator {
    fn read(source: &SourceText, at: &Loc, name: &str) -> Option<Declarator> {
        let code = &source.code;
        let start = source.offset(at.line, at.column)?;
        let end = start + name.len();
        if code.get(start..end)? != name.as_bytes() || code.get(end).is_some_and(|&b| is_word(b)) {
            return None; // a name made by a macro
        }
        let open = skip_space(code, end);
        if code.get(open) != Some(&b'(') {
            return None;
        }
        let close = matching(code, open)?;
        // Qualifiers, a trailing return type or a requires-clause lead to
        // the body or to the end of the declaration.
        let mut i = close + 1;
        let body = loop {
            i = skip_space(code, i);
            match *code.get(i)? {
                b'{' => break Some((i, matching(code, i)?)),
                b';' => break None,
                b'=' if code.get(i + 1) != Some(&b'=') => break None, // `= delete`
                b'(' | b'[' => i = matching(code, i)? + 1,
                b':' if code.get(i + 1) == Some(&b':') => i += 2,
                b':' | b',' | b')' | b']' | b'}' => return None,
                _ => i += 1,
            }
            if i > close + 400 {
                return None;
            }
        };
        let before = code[..start].trim_ascii_end();
        let after_void = before.ends_with(b"void")
            && !before[..before.len() - 4]
                .last()
                .is_some_and(|&b| is_word(b));
        Some(Declarator {
            parens: (open, close),
            body,
            named_parameters: named_parameters(&code[open + 1..close]),
            after_void,
        })
    }

    /// The parameters as written, on one line and shortened.
    fn parameters(&self, source: &SourceText) -> String {
        let (open, close) = self.parens;
        let text = String::from_utf8_lossy(&source.code[open + 1..close]);
        let mut out = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if out.chars().count() > 60 {
            out = out.chars().take(59).collect::<String>() + "…";
        }
        out
    }
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn skip_space(code: &[u8], mut i: usize) -> usize {
    while code.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
        i += 1;
    }
    i
}

/// The offset of the bracket that closes the one at `open`.
fn matching(code: &[u8], open: usize) -> Option<usize> {
    let close = match code.get(open)? {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        _ => return None,
    };
    let mut depth = 0usize;
    for (i, &b) in code.iter().enumerate().skip(open) {
        if b == code[open] {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// Whether a parenthesised list reads as parameter declarations that each
/// name their parameter: `fmt::format_string<A...> f, A&&... a`, `T* p = 0`.
/// Arguments of a variable's initialiser (`(a, b)`, `(&x)`) do not.
fn named_parameters(list: &[u8]) -> bool {
    const NOT_NAMES: &[&str] = &[
        "auto", "bool", "char", "char8_t", "char16_t", "char32_t", "const", "double", "float",
        "int", "long", "short", "signed", "unsigned", "void", "volatile", "wchar_t",
    ];
    const NOT_TYPES: &[&str] = &[
        "and", "co_await", "co_yield", "delete", "new", "not", "or", "return", "sizeof", "throw",
        "typeid",
    ];
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut depth = 0i32;
    let mut from = 0;
    for (i, &b) in list.iter().enumerate() {
        match b {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' | b'>' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(&list[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&list[from..]);
    parts.iter().all(|part| {
        // Without a default argument and array bounds.
        let mut depth = 0i32;
        let end = part
            .iter()
            .position(|&b| {
                match b {
                    b'(' | b'[' | b'{' | b'<' => depth += 1,
                    b')' | b']' | b'}' | b'>' => depth -= 1,
                    _ => {}
                }
                b == b'=' && depth == 0
            })
            .unwrap_or(part.len());
        let mut part = part[..end].trim_ascii();
        while part.ends_with(b"]") {
            match part.iter().rposition(|&b| b == b'[') {
                Some(i) => part = part[..i].trim_ascii_end(),
                None => return false,
            }
        }
        let name_start = part.iter().rposition(|&b| !is_word(b)).map_or(0, |i| i + 1);
        let name = String::from_utf8_lossy(&part[name_start..]);
        if name.is_empty()
            || name.as_bytes()[0].is_ascii_digit()
            || NOT_NAMES.contains(&name.as_ref())
        {
            return false;
        }
        let rest = part[..name_start].trim_ascii_end();
        // What declares the name: a type (`T x`, `ns::T<A> x`), a pointer or
        // reference to one (`T* x`, `T&& x`), or a pack (`A... x`).
        let type_end = rest
            .strip_suffix(b"...")
            .or_else(|| rest.strip_suffix(b"&&"))
            .or_else(|| rest.strip_suffix(b"&"))
            .or_else(|| rest.strip_suffix(b"*"))
            .map_or(rest, |r| r.trim_ascii_end());
        let type_end = type_end
            .strip_suffix(b"...")
            .or_else(|| type_end.strip_suffix(b"&&"))
            .or_else(|| type_end.strip_suffix(b"&"))
            .map_or(type_end, |r| r.trim_ascii_end());
        match type_end.last() {
            Some(b'>') => true,
            Some(&b) if is_word(b) => {
                let word_start = type_end
                    .iter()
                    .rposition(|&b| !is_word(b))
                    .map_or(0, |i| i + 1);
                let word = String::from_utf8_lossy(&type_end[word_start..]);
                !NOT_TYPES.contains(&word.as_ref())
            }
            _ => false,
        }
    })
}

impl<'f> Walker<'f> {
    fn new(root: &Path, args: &[String], libraries: &[String], facts: &'f mut TuFacts) -> Self {
        Walker {
            root: root.to_path_buf(),
            include_dirs: include_dirs(args),
            known_libraries: libraries.to_vec(),
            library_names: HashMap::new(),
            library_seen: HashSet::new(),
            declared: HashSet::new(),
            facts,
            files: BTreeSet::new(),
            path_cache: HashMap::new(),
            slot_keys: HashSet::new(),
            flows: HashSet::new(),
            static_inits: HashSet::new(),
            sources: HashMap::new(),
            in_template: false,
        }
    }

    fn finish(&mut self) {
        let main = self.relative(&self.facts.main_file.clone());
        if let Some(main) = main {
            self.files.insert(main);
        }
        self.facts.files = std::mem::take(&mut self.files).into_iter().collect();
        let mut flows: Vec<FlowFact> = self.flows.drain().collect();
        flows.sort_by(|a, b| (&a.dst, &a.src, &a.site).cmp(&(&b.dst, &b.src, &b.site)));
        self.facts.flows = flows;
    }

    fn diagnostic(&mut self, loc: Option<Loc>, message: String) {
        if self.facts.diagnostics.len() < MAX_DIAGNOSTICS_PER_TU {
            self.facts.diagnostics.push((loc, message));
        }
    }

    // ----- locations -------------------------------------------------------

    /// Path relative to the root, or `None` for files outside the project.
    /// What a package manager put inside the root (`vcpkg_installed/`) is
    /// outside it.
    fn relative(&mut self, path: &Path) -> Option<String> {
        if let Some(cached) = self.path_cache.get(path) {
            return cached.clone();
        }
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let relative = canonical
            .strip_prefix(&self.root)
            .ok()
            .map(|r| {
                r.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .filter(|r| !super::project::in_package_dir(r));
        self.path_cache.insert(path.to_path_buf(), relative.clone());
        relative
    }

    /// Location of an entity, if it lies in a project file.
    fn loc_of(&mut self, e: &Entity<'_>) -> Option<Loc> {
        let at = e.get_location()?.get_file_location();
        let file = self.relative(&at.file?.get_path())?;
        Some(Loc {
            file,
            line: at.line,
            column: at.column,
        })
    }

    fn in_project(&mut self, e: &Entity<'_>) -> bool {
        !e.is_in_system_header() && self.loc_of(e).is_some() && !is_builtin(*e)
    }

    // ----- traversal -------------------------------------------------------

    fn visit_translation_unit(&mut self, tu: Entity<'_>) {
        for child in tu.get_children() {
            // Macros and includes come from the preprocessing record; they
            // declare nothing.
            if child.is_in_system_header() || child.is_preprocessing() {
                continue;
            }
            let Some(loc) = self.loc_of(&child) else {
                continue;
            };
            self.files.insert(loc.file);
            self.walk(child, &Ctx::default());
        }
    }

    fn walk_children(&mut self, e: Entity<'_>, ctx: &Ctx) {
        for child in e.get_children() {
            self.walk(child, ctx);
        }
    }

    fn walk(&mut self, e: Entity<'_>, ctx: &Ctx) {
        match e.get_kind() {
            K::Namespace
            | K::LinkageSpec
            | K::ClassDecl
            | K::StructDecl
            | K::UnionDecl
            | K::ClassTemplate
            | K::ClassTemplatePartialSpecialization => {
                self.type_declaration(e, ctx);
                for child in e.get_children() {
                    if self.in_project(&child) {
                        self.walk(child, ctx);
                    }
                }
            }
            K::FunctionDecl
            | K::Method
            | K::Constructor
            | K::Destructor
            | K::ConversionFunction
            | K::FunctionTemplate => self.function(e, ctx),
            K::LambdaExpr => self.lambda(e, ctx),
            K::FieldDecl | K::VarDecl | K::UnexposedDecl
                if ctx.function.is_none() && self.misread_function(e) => {}
            K::FieldDecl => self.field(e, ctx),
            K::VarDecl => self.variable(e, ctx),
            K::UnexposedDecl => self.unexposed_declaration(e, ctx),
            K::CallExpr => {
                self.call(e, ctx);
                // The name of the function called is no reference to it;
                // the object of a method call is walked.
                let called = e.get_reference();
                for child in e.get_children() {
                    let callee = strip(child);
                    if called.is_some()
                        && matches!(callee.get_kind(), K::DeclRefExpr | K::MemberRefExpr)
                        && callee.get_reference() == called
                    {
                        self.walk_children(callee, ctx);
                    } else {
                        self.walk(child, ctx);
                    }
                }
            }
            K::DeclRefExpr | K::MemberRefExpr => {
                self.library_function_reference(e, ctx);
                self.walk_children(e, ctx);
            }
            K::UnexposedExpr => {
                self.recovered_call(e, ctx);
                self.walk_children(e, ctx);
            }
            K::BinaryOperator => {
                self.assignment(e);
                self.walk_children(e, ctx);
            }
            K::ReturnStmt => {
                self.return_statement(e, ctx);
                self.walk_children(e, ctx);
            }
            K::InitListExpr => {
                self.record_initialiser(e);
                self.walk_children(e, ctx);
            }
            K::ForRangeStmt => {
                self.range_for(e);
                self.walk_children(e, ctx);
            }
            K::TypeRef
            | K::TemplateRef
            | K::NamespaceRef
            | K::MemberRef
            | K::TypedefDecl
            | K::TypeAliasDecl
            | K::EnumDecl
            | K::UsingDeclaration
            | K::UsingDirective
            | K::NamespaceAlias
            | K::TemplateTypeParameter
            | K::NonTypeTemplateParameter
            | K::TemplateTemplateParameter
            | K::AccessSpecifier
            | K::ParmDecl => {}
            // Newer node kinds (concepts, requires-expressions, …) are only
            // worth descending into inside function bodies.
            K::NotImplemented if ctx.function.is_none() => {}
            _ => self.walk_children(e, ctx),
        }
    }

    // ----- declarations ----------------------------------------------------

    /// Records where a class, struct or union is defined, and where a file
    /// declares one without defining it (`class Bus;`), for the search of
    /// circular dependencies.
    fn type_declaration(&mut self, e: Entity<'_>, ctx: &Ctx) {
        if ctx.function.is_some() {
            return;
        }
        let (Some(usr), Some(loc)) = (e.get_usr(), self.loc_of(&e)) else {
            return;
        };
        if e.is_definition() {
            self.facts.type_definitions.push((usr.0, loc));
        } else if e.get_kind() != K::ClassTemplatePartialSpecialization {
            self.facts.uses.push(UseFact {
                site: loc,
                target: UseTarget::Type(usr.0),
                kind: UseKind::ForwardDeclaration,
            });
        }
    }

    fn function(&mut self, e: Entity<'_>, ctx: &Ctx) {
        let Some(key) = function_key(e) else { return };
        let Some(fact) = self.function_fact(e, &key, ctx.function.clone()) else {
            return;
        };
        self.declared.insert(key.clone());
        self.facts.functions.push(fact);
        if matches!(e.get_kind(), K::Method | K::Destructor) {
            for overridden in e.get_overridden_methods().unwrap_or_default() {
                if let Some(base) = function_key(overridden) {
                    self.facts.overrides.push((key.clone(), base));
                }
            }
        }
        if !e.is_definition() {
            return;
        }
        self.parameters(e, &key);
        if e.get_kind() == K::Constructor {
            self.member_initialisers(e);
        }
        let inner = Ctx {
            function: Some(key),
            initialiser: None,
        };
        let outer = std::mem::replace(&mut self.in_template, is_templated(e));
        for child in e.get_children() {
            self.walk(child, &inner);
        }
        self.in_template = outer;
    }

    fn lambda(&mut self, e: Entity<'_>, ctx: &Ctx) {
        let Some(operator) = lambda_operator(e) else {
            self.walk_children(e, ctx);
            return;
        };
        let Some(key) = function_key(operator) else {
            return;
        };
        let Some(loc) = self.loc_of(&e) else { return };
        let file_name = loc.file.rsplit('/').next().unwrap_or(&loc.file).to_string();
        let body = self.body_span(e);
        let signature =
            operator
                .get_display_name()
                .unwrap_or_default()
                .replacen("operator()", "λ", 1);
        self.facts.functions.push(FnFact {
            key: key.clone(),
            name: "λ".to_string(),
            qualified: format!("λ@{}:{}", file_name, loc.line),
            signature,
            kind: FnKind::Lambda,
            loc,
            is_definition: true,
            in_interface: false,
            external_linkage: false,
            access: Access::None,
            in_detail_namespace: false,
            is_virtual: false,
            enclosing: ctx.function.clone(),
            body,
            recovered: false,
        });
        self.parameters(operator, &key);
        let inner = Ctx {
            function: Some(key),
            initialiser: None,
        };
        // A generic lambda is a template of its own.
        let generic = self.in_template || operator.get_kind() == K::FunctionTemplate;
        let outer = std::mem::replace(&mut self.in_template, generic);
        for child in e.get_children() {
            self.walk(child, &inner);
        }
        self.in_template = outer;
    }

    fn function_fact(
        &mut self,
        e: Entity<'_>,
        key: &str,
        enclosing: Option<String>,
    ) -> Option<FnFact> {
        let loc = self.loc_of(&e)?;
        let name = e.get_name().unwrap_or_default();
        let parent_is_class = e
            .get_semantic_parent()
            .is_some_and(|p| is_class_kind(p.get_kind()));
        let kind = match e.get_kind() {
            K::Constructor => FnKind::Constructor,
            K::Destructor => FnKind::Destructor,
            K::Method | K::ConversionFunction if e.is_static_method() => FnKind::StaticMethod,
            K::Method | K::ConversionFunction => FnKind::Method,
            K::FunctionTemplate if parent_is_class && e.is_static_method() => FnKind::StaticMethod,
            K::FunctionTemplate if parent_is_class => FnKind::Method,
            _ => FnKind::Free,
        };
        let access = match e.get_accessibility() {
            Some(Accessibility::Public) => Access::Public,
            Some(Accessibility::Protected) => Access::Protected,
            Some(Accessibility::Private) => Access::Private,
            None => Access::None,
        };
        let scopes = scope_names(e);
        Some(FnFact {
            key: key.to_string(),
            qualified: qualified(&scopes, &name),
            signature: e.get_display_name().unwrap_or_else(|| name.clone()),
            name,
            kind,
            // `= default` defines a function, though clang writes out its
            // body only where the function is used.
            is_definition: e.is_definition() || e.is_defaulted(),
            in_interface: is_header(Path::new(&loc.file)),
            loc,
            external_linkage: matches!(e.get_linkage(), Some(Linkage::External)),
            access,
            in_detail_namespace: scopes
                .iter()
                .any(|s| DETAIL_NAMESPACES.contains(&s.as_str())),
            is_virtual: e.is_virtual_method(),
            enclosing,
            body: if e.is_definition() {
                self.body_span(e)
            } else {
                None
            },
            recovered: false,
        })
    }

    /// From the start of the body (or of a constructor's member
    /// initialisers) to the end of the definition.
    fn body_span(&mut self, e: Entity<'_>) -> Option<Span> {
        let children = e.get_children();
        let start = children
            .iter()
            .find(|c| matches!(c.get_kind(), K::MemberRef) && e.get_kind() == K::Constructor)
            .or_else(|| {
                children
                    .iter()
                    .rev()
                    .find(|c| matches!(c.get_kind(), K::CompoundStmt | K::TryStmt))
            })?;
        let begin = start.get_range()?.get_start().get_file_location();
        let end = e.get_range()?.get_end().get_file_location();
        let file = self.relative(&begin.file?.get_path())?;
        let end_file = self.relative(&end.file?.get_path())?;
        if file != end_file {
            return None; // a body put together by macros
        }
        let (mut line, mut column) = (begin.line, begin.column);
        if e.get_kind() == K::Constructor
            && start.get_kind() != K::MemberRef
            && let Some(at) = self.initialisers_start(e, &file, (line, column))
        {
            (line, column) = at;
        }
        Some((
            Loc {
                file: file.clone(),
                line,
                column,
            },
            Loc {
                file,
                line: end.line,
                column: end.column,
            },
        ))
    }

    /// Where a constructor's member initialisers start, read from the
    /// text when the compiler dropped them all: an initialiser whose type
    /// or argument comes from a header that was not found
    /// (`logger_(spdlog::stdout_color_mt("app"))`). `body` is where the
    /// body starts.
    fn initialisers_start(
        &mut self,
        ctor: Entity<'_>,
        file: &str,
        body: (u32, u32),
    ) -> Option<(u32, u32)> {
        let name = ctor.get_location()?.get_file_location();
        let source = self.source(file)?;
        let code = &source.code;
        let mut i = source.offset(name.line, name.column)?;
        while code.get(i).is_some_and(|&b| is_word(b)) {
            i += 1;
        }
        i = skip_space(code, i);
        let close = matching(code, i)?;
        let body = source.offset(body.0, body.1)?;
        let between = code.get(close + 1..body)?;
        let colon = (0..between.len()).find(|&k| {
            between[k] == b':'
                && between.get(k + 1) != Some(&b':')
                && (k == 0 || between[k - 1] != b':')
        })?;
        Some(source.position(close + 1 + colon))
    }

    fn parameters(&mut self, function: Entity<'_>, key: &str) {
        let short = function.get_name().unwrap_or_default();
        let short = if short == "operator()" {
            "λ".to_string()
        } else {
            short
        };
        let params: Vec<Entity<'_>> = function
            .get_children()
            .into_iter()
            .filter(|c| c.get_kind() == K::ParmDecl)
            .collect();
        for (index, param) in params.into_iter().enumerate() {
            let Some(loc) = self.loc_of(&param) else {
                continue;
            };
            let name = param.get_name().unwrap_or_else(|| format!("#{index}"));
            self.slot_fact(SlotFact {
                key: format!("P|{key}|{index}"),
                name: format!("{short}({name})"),
                kind: SlotKindFact::Parameter,
                loc,
                owner: Some(key.to_string()),
            });
        }
    }

    /// `Ctor(...) : field_(expr)` — each `field_` receives `expr`.
    fn member_initialisers(&mut self, ctor: Entity<'_>) {
        let children = ctor.get_children();
        for pair in children.windows(2) {
            if pair[0].get_kind() != K::MemberRef || !pair[1].is_expression() {
                continue;
            }
            let Some(field) = pair[0]
                .get_reference()
                .and_then(|f| self.slot_of_declaration(f))
            else {
                continue;
            };
            let Some(site) = self.loc_of(&pair[0]) else {
                continue;
            };
            let values = self.eval(pair[1]);
            self.flow_into(&[field], values, &site);
        }
    }

    fn field(&mut self, e: Entity<'_>, ctx: &Ctx) {
        let Some(key) = self.slot_of_declaration(e) else {
            return;
        };
        let Some(loc) = self.loc_of(&e) else { return };
        let class = e
            .get_semantic_parent()
            .and_then(|p| p.get_name())
            .unwrap_or_default();
        let name = e.get_name().unwrap_or_default();
        self.slot_fact(SlotFact {
            key: key.clone(),
            name: if class.is_empty() {
                name
            } else {
                format!("{class}::{name}")
            },
            kind: SlotKindFact::Field,
            loc: loc.clone(),
            owner: None,
        });
        // Default member initialiser.
        if let Some(init) = e
            .get_children()
            .into_iter()
            .rev()
            .find(|c| c.is_expression())
        {
            let values = self.eval(init);
            self.flow_into(&[key], values, &loc);
            let ctx = self.initialiser_context(ctx, &loc);
            self.walk(init, &ctx);
        }
    }

    fn variable(&mut self, e: Entity<'_>, ctx: &Ctx) {
        let Some(loc) = self.loc_of(&e) else { return };
        let init = e
            .get_children()
            .into_iter()
            .rev()
            .find(|c| c.is_expression());
        let Some(key) = self.slot_of_declaration(e) else {
            if let Some(init) = init {
                self.walk(init, ctx);
            }
            return;
        };
        let kind = if ctx.function.is_some() {
            SlotKindFact::Local
        } else {
            SlotKindFact::Global
        };
        let name = e.get_name().unwrap_or_default();
        let scopes = scope_names(e);
        let name = if kind == SlotKindFact::Global {
            qualified(&scopes, &name)
        } else {
            name
        };
        self.slot_fact(SlotFact {
            key: key.clone(),
            name,
            kind,
            loc: loc.clone(),
            owner: ctx.function.clone(),
        });
        if let Some(init) = init {
            let values = self.eval(init);
            self.flow_into(&[key], values, &loc);
            let ctx = self.initialiser_context(ctx, &loc);
            self.walk(init, &ctx);
        }
    }

    /// Structured bindings (`auto [a, b] = …`) show up as unexposed
    /// declarations whose children are the bindings.
    fn unexposed_declaration(&mut self, e: Entity<'_>, ctx: &Ctx) {
        let bindings = self.binding_slots(e, ctx);
        if bindings.is_empty() {
            if ctx.function.is_some() {
                self.walk_children(e, ctx);
            }
            return;
        }
        if let Some(init) = e
            .get_children()
            .into_iter()
            .rev()
            .find(|c| c.is_expression())
        {
            if let Some(site) = self.loc_of(&e) {
                let values = self.eval(init);
                self.flow_into(&bindings, values, &site);
            }
            self.walk(init, ctx);
        }
    }

    fn binding_slots(&mut self, decomposition: Entity<'_>, ctx: &Ctx) -> Vec<String> {
        let mut keys = Vec::new();
        for binding in decomposition.get_children() {
            if binding.get_kind() != K::UnexposedDecl {
                continue;
            }
            let (Some(usr), Some(loc)) = (binding.get_usr(), self.loc_of(&binding)) else {
                continue;
            };
            let key = format!("V|{}", usr.0);
            self.slot_fact(SlotFact {
                key: key.clone(),
                name: binding.get_name().unwrap_or_default(),
                kind: SlotKindFact::Local,
                loc,
                owner: ctx.function.clone(),
            });
            keys.push(key);
        }
        keys
    }

    /// Context for walking an initialiser: unchanged inside a function,
    /// otherwise remembers the initialiser's location.
    fn initialiser_context(&mut self, ctx: &Ctx, loc: &Loc) -> Ctx {
        if ctx.function.is_some() {
            return ctx.clone();
        }
        Ctx {
            function: None,
            initialiser: Some(loc.clone()),
        }
    }

    /// Calls in namespace-scope initialisers run before `main`; they are
    /// attributed to a synthetic per-file "static init" function, created
    /// when the first such call is found.
    fn static_init_function(&mut self, loc: &Loc) -> String {
        let key = format!("@init|{}", loc.file);
        if self.static_inits.insert(key.clone()) {
            let file_name = loc.file.rsplit('/').next().unwrap_or(&loc.file);
            self.facts.functions.push(FnFact {
                key: key.clone(),
                name: "[static init]".to_string(),
                qualified: format!("[static init] {file_name}"),
                signature: format!("[static init] {}", loc.file),
                kind: FnKind::StaticInit,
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
            });
        }
        key
    }

    /// A project file as code only, read once per translation unit.
    fn source(&mut self, file: &str) -> Option<Rc<SourceText>> {
        if let Some(cached) = self.sources.get(file) {
            return cached.clone();
        }
        let text = std::fs::read_to_string(self.root.join(file))
            .ok()
            .map(|t| Rc::new(SourceText::new(&t)));
        self.sources.insert(file.to_string(), text.clone());
        text
    }

    /// A function the compiler took for a variable. With `lib` unknown
    /// (its header not found), clang cannot tell that `lib::type` is a
    /// template, so `void f(lib::type<T> x) { … }` reads as a variable `f`
    /// initialised with `lib::type < T > x`. It drops the body, and every
    /// call to `f` with it. This reads the function back from the source
    /// text, so that the search by name finds the calls in its body and
    /// the calls to it. Returns whether `e` was such a function.
    fn misread_function(&mut self, e: Entity<'_>) -> bool {
        // Only declarations clang found fault with, `void` variables and
        // variable templates (which may parse without fault) can be one.
        let invalid = e.is_invalid_declaration();
        let void_type = e
            .get_type()
            .is_some_and(|t| t.get_canonical_type().get_kind() == TypeKind::Void);
        if !invalid && !void_type && e.get_kind() != K::UnexposedDecl {
            return false;
        }
        let Some(name) = e.get_name().filter(|n| !n.is_empty()) else {
            return false;
        };
        let Some(loc) = self.loc_of(&e) else {
            return false;
        };
        let Some(source) = self.source(&loc.file) else {
            return false;
        };
        let Some(declarator) = Declarator::read(&source, &loc, &name) else {
            return false;
        };
        // No variable has type `void`, and no body follows a variable.
        // Named parameters show a function only where clang found fault.
        let void = void_type || declarator.after_void;
        if declarator.body.is_none() && !void && !(invalid && declarator.named_parameters) {
            return false;
        }
        let scopes = scope_names(e);
        let qualified = qualified(&scopes, &name);
        let anonymous = scopes.iter().any(|s| s == "(anonymous)");
        let external = match e.get_linkage() {
            Some(linkage) => linkage == Linkage::External,
            None => !anonymous,
        };
        // Declaration and definition, in one file or in several, share the
        // key; so do overloads, which a search by name cannot tell apart.
        let key = if external {
            format!("~{qualified}")
        } else {
            format!("~{}|{qualified}", loc.file)
        };
        let in_class = e
            .get_semantic_parent()
            .is_some_and(|p| is_class_kind(p.get_kind()));
        let kind = match e.get_kind() {
            _ if !in_class => FnKind::Free,
            K::FieldDecl => FnKind::Method,
            // A variable in a class is a static member.
            _ => FnKind::StaticMethod,
        };
        let access = match e.get_accessibility() {
            Some(Accessibility::Public) => Access::Public,
            Some(Accessibility::Protected) => Access::Protected,
            Some(Accessibility::Private) => Access::Private,
            None => Access::None,
        };
        let parameters = declarator.parameters(&source);
        let body = declarator.body.map(|(open, close)| {
            let at = |offset: usize| {
                let (line, column) = source.position(offset);
                Loc {
                    file: loc.file.clone(),
                    line,
                    column,
                }
            };
            (at(open), at(close + 1))
        });
        crate::debug!(
            "{}: {qualified} was misread as a variable; read from the source",
            loc.key()
        );
        self.facts.functions.push(FnFact {
            key,
            signature: format!("{name}({parameters})"),
            name,
            qualified,
            kind,
            is_definition: body.is_some(),
            in_interface: is_header(Path::new(&loc.file)),
            loc,
            external_linkage: external,
            access,
            in_detail_namespace: scopes
                .iter()
                .any(|s| DETAIL_NAMESPACES.contains(&s.as_str())),
            is_virtual: false,
            enclosing: None,
            body,
            recovered: true,
        });
        true
    }

    fn slot_fact(&mut self, fact: SlotFact) {
        if self.slot_keys.insert(fact.key.clone()) {
            self.facts.slots.push(fact);
        }
    }

    // ----- statements that move values -------------------------------------

    fn assignment(&mut self, e: Entity<'_>) {
        // Arithmetic and comparisons cannot assign a function value.
        if e.get_type()
            .is_some_and(|t| is_arithmetic(t.get_canonical_type().get_kind()))
        {
            return;
        }
        let children = e.get_children();
        let [lhs, rhs] = children.as_slice() else {
            return;
        };
        if binary_operator(e, *lhs).as_deref() != Some("=") {
            return;
        }
        let Some(site) = self.loc_of(&e) else { return };
        let targets = slots_only(self.eval(*lhs));
        let values = self.eval(*rhs);
        self.flow_into(&targets, values, &site);
    }

    fn return_statement(&mut self, e: Entity<'_>, ctx: &Ctx) {
        let Some(function) = &ctx.function else {
            return;
        };
        let Some(value) = e.get_children().into_iter().find(|c| c.is_expression()) else {
            return;
        };
        let Some(site) = self.loc_of(&e) else { return };
        let values = self.eval(value);
        self.flow_into(&[format!("R|{function}")], values, &site);
    }

    /// Aggregate initialisation of a project struct: element `i` (or the
    /// designated field) receives its initialiser.
    fn record_initialiser(&mut self, e: Entity<'_>) {
        let Some(fields) = self.project_record_fields(e) else {
            return;
        };
        let Some(site) = self.loc_of(&e) else { return };
        for (index, child) in e.get_children().into_iter().enumerate() {
            let designated = child.get_kind() == K::UnexposedExpr
                && child
                    .get_children()
                    .first()
                    .is_some_and(|c| c.get_kind() == K::MemberRef);
            let (field, value) = if designated {
                let parts = child.get_children();
                (parts[0].get_reference(), parts.get(1).copied())
            } else {
                (fields.get(index).copied(), Some(child))
            };
            let (Some(field), Some(value)) = (field, value) else {
                continue;
            };
            let Some(slot) = self.slot_of_declaration(field) else {
                continue;
            };
            let values = self.eval(value);
            self.flow_into(&[slot], values, &site);
        }
    }

    /// `for (x : range)` — the loop variable receives the range's elements.
    fn range_for(&mut self, e: Entity<'_>) {
        let children = e.get_children();
        let Some(position) = children
            .iter()
            .position(|c| matches!(c.get_kind(), K::VarDecl | K::UnexposedDecl))
        else {
            return;
        };
        let (declaration, Some(range)) = (children[position], children.get(position + 1).copied())
        else {
            return;
        };
        let Some(site) = self.loc_of(&declaration) else {
            return;
        };
        let targets = if declaration.get_kind() == K::VarDecl {
            self.slot_of_declaration(declaration).into_iter().collect()
        } else {
            let ctx = Ctx::default();
            self.binding_slots(declaration, &ctx)
        };
        let values = self.eval(range);
        self.flow_into(&targets, values, &site);
    }

    fn flow_into(&mut self, targets: &[String], values: Vec<Val>, site: &Loc) {
        for dst in targets {
            for src in &values {
                if src != &Val::Slot(dst.clone()) {
                    self.flows.insert(FlowFact {
                        dst: dst.clone(),
                        src: src.clone(),
                        site: site.clone(),
                    });
                }
            }
        }
    }

    // ----- calls -----------------------------------------------------------

    /// The function a call at `site` belongs to: the enclosing one, or the
    /// file's static initialisation outside functions.
    fn caller(&mut self, ctx: &Ctx, site: &Loc) -> String {
        match (&ctx.function, &ctx.initialiser) {
            (Some(function), _) => function.clone(),
            (None, Some(initialiser)) => self.static_init_function(&initialiser.clone()),
            (None, None) => self.static_init_function(site),
        }
    }

    /// A call clang could not finish checking, such as one whose argument
    /// has a type from a header that was not found. clang keeps it as a
    /// `RecoveryExpr` naming the callee; when that is one project function,
    /// it is a direct call. Several overloads are left to the search by name.
    fn recovered_call(&mut self, e: Entity<'_>, ctx: &Ctx) {
        let Some((callee, args)) = recovery_parts(e) else {
            return;
        };
        let targets = named_functions(callee);
        let mut keys: Vec<String> = Vec::new();
        for target in &targets {
            if self.in_project(target)
                && !is_implicit(*target)
                && let Some(key) = function_key(*target)
                && !keys.contains(&key)
            {
                keys.push(key);
            }
        }
        let Some(site) = self.loc_of(&e) else { return };
        match (keys.as_slice(), targets.as_slice()) {
            ([key], _) => {
                let dynamic = callee.get_kind() == K::MemberRefExpr
                    && targets.iter().any(|t| t.is_virtual_method());
                let callee = Callee::Direct {
                    key: key.clone(),
                    dynamic,
                };
                let caller = self.caller(ctx, &site);
                let args = self.eval_all(&args);
                self.push_call(caller, callee, site, args, String::new());
            }
            ([], [target]) => {
                let caller = self.caller(ctx, &site);
                self.note_library_call(&caller, *target, &site);
            }
            _ => {}
        }
    }

    fn call(&mut self, e: Entity<'_>, ctx: &Ctx) {
        let Some(site) = self.loc_of(&e) else { return };
        let caller = self.caller(ctx, &site);
        match self.resolve_call(e) {
            CallShape::Direct { key, dynamic, args } => {
                let args = self.eval_all(&args);
                self.push_call(
                    caller,
                    Callee::Direct { key, dynamic },
                    site,
                    args,
                    String::new(),
                );
            }
            CallShape::Constructors { keys, args } => {
                let args = self.eval_all(&args);
                for key in keys {
                    self.push_call(
                        caller.clone(),
                        Callee::Direct {
                            key,
                            dynamic: false,
                        },
                        site.clone(),
                        args.clone(),
                        String::new(),
                    );
                }
            }
            CallShape::Indirect {
                through,
                kind,
                args,
            } => {
                let args = self.eval_all(&args);
                let text = source_text(e);
                self.push_call(caller, Callee::Indirect { through, kind }, site, args, text);
            }
            CallShape::Dependent { keys, args } => {
                let args = self.eval_all(&args);
                self.push_call(
                    caller,
                    Callee::Candidates { keys },
                    site,
                    args,
                    String::new(),
                );
            }
            CallShape::Library {
                target,
                is_constructor,
                object,
                args,
            } => {
                // A value converted to a library type on its way into a
                // parameter (a string literal into spdlog's format string)
                // is the compiler's call: the caller names no library.
                let conversion =
                    is_constructor && matches!(args.as_slice(), [arg] if same_extent(e, *arg));
                if !conversion {
                    self.note_library_call(&caller, target, &site);
                }
                if !is_constructor && let Some(object) = object {
                    // Whatever goes into a library object (container,
                    // std::function, …) can come back out of it.
                    let targets = slots_only(self.eval(object));
                    for arg in args {
                        let values = self.eval(arg);
                        self.flow_into(&targets, values, &site);
                    }
                }
            }
            CallShape::Unresolved => self.facts.unresolved_calls += 1,
            CallShape::LambdaConversion { .. } | CallShape::Ignored => {}
        }
    }

    /// A library function named as a value, not called: put into a table of
    /// function pointers, passed as a callback, stored in a
    /// `std::function`. Its library is used all the same.
    fn library_function_reference(&mut self, e: Entity<'_>, ctx: &Ctx) {
        let Some(target) = e.get_reference() else {
            return;
        };
        // A project function in a header included as a system header is no
        // library's.
        if !is_function_kind(target.get_kind()) || self.loc_of(&target).is_some() {
            return;
        }
        let Some(site) = self.loc_of(&e) else { return };
        let caller = self.caller(ctx, &site);
        self.note_library_call(&caller, target, &site);
    }

    /// The library a header outside the project belongs to.
    fn library_of(&mut self, header: PathBuf) -> String {
        if let Some(name) = self.library_names.get(&header) {
            return name.clone();
        }
        let name = library_name(&header, &self.include_dirs, &self.known_libraries);
        self.library_names.insert(header, name.clone());
        name
    }

    /// Records the `#include` directives of project files that name a
    /// library's header, following includes of project headers from `main`.
    /// A header the compiler did not find counts when its path names a
    /// library the build files name (`spdlog/spdlog.h` for `spdlog`), since
    /// a missing project header would be named like a library too.
    fn record_includes(&mut self, main: clang::source::File<'_>) {
        let mut stack = vec![main];
        let mut visited = HashSet::new();
        let mut recorded = HashSet::new();
        let main_file = self.relative(&main.get_path());
        while let Some(file) = stack.pop() {
            let path = file.get_path();
            if !visited.insert(path.clone()) {
                continue;
            }
            let Some(from) = self.relative(&path) else {
                continue;
            };
            if Some(&from) != main_file.as_ref() {
                self.facts.included_files.push(from.clone());
            }
            for directive in file.get_includes() {
                let Some(at) = directive.get_location() else {
                    continue;
                };
                let at = at.get_file_location();
                let header = directive.get_name().unwrap_or_default();
                let (library, found) = match directive.get_file() {
                    Some(included) => match self.relative(&included.get_path()) {
                        Some(target) => {
                            self.facts.uses.push(UseFact {
                                site: Loc {
                                    file: from.clone(),
                                    line: at.line,
                                    column: at.column,
                                },
                                target: UseTarget::File(target),
                                kind: UseKind::Include,
                            });
                            stack.push(included);
                            continue;
                        }
                        None => (self.library_of(included.get_path()), true),
                    },
                    None => match missing_library(&header, &self.known_libraries) {
                        Some(library) => (library, false),
                        None => continue,
                    },
                };
                if recorded.insert((from.clone(), library.clone())) {
                    self.facts.library_includes.push(LibraryIncludeFact {
                        site: Loc {
                            file: from.clone(),
                            line: at.line,
                            column: at.column,
                        },
                        library,
                        header,
                        found,
                    });
                }
            }
        }
        self.facts.included_files.sort();
        self.facts.included_files.dedup();
    }

    /// Notes which library a call goes to; the library itself is not walked.
    fn note_library_call(&mut self, caller: &str, target: Entity<'_>, site: &Loc) {
        let Some(header) = target
            .get_location()
            .and_then(|l| l.get_file_location().file)
            .map(|f| f.get_path())
        else {
            return;
        };
        let builtin = is_builtin(target);
        let library = if builtin && self.loc_of(&target).is_some() {
            // The compiler's own functions, such as `__builtin_va_start`
            // behind `va_start`, come with the standard library, wherever
            // they were first used.
            "std".to_string()
        } else {
            self.library_of(header)
        };
        let name = target.get_name().unwrap_or_default();
        let all_scopes = scope_names(target);
        let scope = all_scopes.first().cloned();
        let scopes: Vec<String> = all_scopes
            .into_iter()
            .filter(|s| !s.starts_with("__") && s != "std")
            .collect();
        let function = match scopes.last() {
            Some(scope) => format!("{scope}::{name}"),
            None => name,
        };
        // A project header included as a system header (`-isystem`) makes
        // its functions look like a library's; the link step turns calls to
        // them back into project calls, so each call counts, overloads too.
        // So does a library function the project declares again, as doctest
        // declares `std::operator<<`: which declaration clang hands over
        // depends on which came first.
        let every_site = !builtin
            && (self.loc_of(&target).is_some()
                || function_key(target).is_some_and(|key| self.declared.contains(&key)));
        let fact = LibraryCallFact {
            caller: caller.to_string(),
            library,
            function,
            site: site.clone(),
            scope,
            key: function_key(target),
        };
        if every_site
            || self.library_seen.insert((
                fact.caller.clone(),
                fact.library.clone(),
                fact.function.clone(),
            ))
        {
            self.facts.library_calls.push(fact);
        }
    }

    fn push_call(
        &mut self,
        caller: String,
        callee: Callee,
        site: Loc,
        args: Vec<Vec<Val>>,
        text: String,
    ) {
        self.facts.calls.push(CallFact {
            caller,
            callee,
            site,
            args,
            text,
        });
    }

    fn eval_all(&mut self, args: &[Entity<'_>]) -> Vec<Vec<Val>> {
        args.iter().map(|a| self.eval(*a)).collect()
    }

    fn resolve_call<'tu>(&mut self, call: Entity<'tu>) -> CallShape<'tu> {
        let children = call.get_children();
        let mut args = call.get_arguments().unwrap_or_default();
        let callee_expr = children.first().copied();
        match call.get_reference() {
            Some(target) if is_function_kind(target.get_kind()) => {
                let name = target.get_name().unwrap_or_default();
                // `obj.method(x)` names the method in its first child. Operator
                // syntax on an object (`a(x)`, `a[x]`, `a = x`) does not; there
                // the object is argument 0.
                let names_target = callee_expr.map(strip).is_some_and(|c| {
                    matches!(c.get_kind(), K::MemberRefExpr | K::DeclRefExpr)
                        && c.get_reference() == Some(target)
                });
                let operator_syntax = target.get_kind() == K::Method
                    && !target.is_static_method()
                    && name.starts_with("operator")
                    && !names_target
                    && !args.is_empty();
                let object = if operator_syntax {
                    Some(args.remove(0))
                } else {
                    callee_expr.and_then(member_object)
                };
                if target.get_kind() == K::ConversionFunction
                    && target.get_semantic_parent().is_some_and(is_lambda_class)
                {
                    return CallShape::LambdaConversion { object };
                }
                if !self.in_project(&target) {
                    return self.library_call(call, target, &name, object, args);
                }
                if is_implicit(target) {
                    return CallShape::Ignored;
                }
                match function_key(target) {
                    Some(key) => CallShape::Direct {
                        key,
                        dynamic: call.is_dynamic_call(),
                        args,
                    },
                    None => CallShape::Unresolved,
                }
            }
            Some(target) if is_slot_kind(target.get_kind()) => {
                // An object of a class with its own call operator, such as a
                // local `struct { … } parse;`, calls that operator.
                let operators: Vec<String> = target
                    .get_type()
                    .map(functor_operators)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|op| self.in_project(op))
                    .filter_map(function_key)
                    .collect();
                if operators.len() == 1 {
                    let key = operators.into_iter().next().unwrap_or_default();
                    return CallShape::Direct {
                        key,
                        dynamic: false,
                        args,
                    };
                } else if !operators.is_empty() {
                    return CallShape::Dependent {
                        keys: operators,
                        args,
                    };
                }
                let through = match self.slot_of_declaration(target) {
                    Some(slot) => vec![Val::Slot(slot)],
                    None => callee_expr.map(|c| self.eval(c)).unwrap_or_default(),
                };
                if through.is_empty() {
                    return CallShape::Unresolved;
                }
                let kind = target
                    .get_type()
                    .map_or(IndirectKind::Callable, indirect_kind);
                CallShape::Indirect {
                    through,
                    kind,
                    args,
                }
            }
            _ => self.unreferenced_call(call, callee_expr, args),
        }
    }

    /// Calls without a resolved callee declaration: member-pointer calls,
    /// template-dependent calls, calls of call results.
    fn unreferenced_call<'tu>(
        &mut self,
        call: Entity<'tu>,
        callee_expr: Option<Entity<'tu>>,
        mut args: Vec<Entity<'tu>>,
    ) -> CallShape<'tu> {
        let Some(written) = callee_expr else {
            return CallShape::Unresolved;
        };
        let callee = strip(written);
        let named = matches!(callee.get_kind(), K::DeclRefExpr | K::OverloadedDeclRef);
        // An operator or a cast on a template parameter (`*it++`, `a * b`,
        // `char(c)`) is no call through a value. An operator's first child
        // is its first operand; a call's first child is never an argument.
        let operator = args.first() == Some(&written);
        if operator || (!named && !has_call_syntax(call, written)) {
            return CallShape::Unresolved;
        }
        match callee.get_kind() {
            K::BinaryOperator => {
                // (obj.*pmf)(…) / (ptr->*pmf)(…)
                let through = callee
                    .get_children()
                    .get(1)
                    .map(|rhs| self.eval(*rhs))
                    .unwrap_or_default();
                if through.is_empty() {
                    CallShape::Unresolved
                } else {
                    CallShape::Indirect {
                        through,
                        kind: IndirectKind::MemberPointer,
                        args,
                    }
                }
            }
            // `f(x)`, and `obj.f(x)` or `this->f(x)` (a member reference
            // naming an overload set): a template argument in `x` leaves the
            // overload to the instantiation.
            K::DeclRefExpr | K::OverloadedDeclRef | K::MemberRefExpr => {
                let candidates = overload_set(callee);
                if candidates.is_empty() {
                    return CallShape::Unresolved;
                }
                let member = callee.get_kind() == K::MemberRefExpr;
                let all_library = candidates.iter().all(|c| !self.in_project(c));
                if all_library {
                    let name = candidates[0].get_name().unwrap_or_default();
                    if !member && matches!(name.as_str(), "invoke" | "invoke_r") && !args.is_empty()
                    {
                        let function = args.remove(0);
                        let through = self.eval(function);
                        return CallShape::Indirect {
                            through,
                            kind: IndirectKind::Callable,
                            args,
                        };
                    }
                    // Any overload names the library; what goes into a
                    // library object can come back out of it.
                    return CallShape::Library {
                        target: candidates[0],
                        is_constructor: false,
                        object: if member { member_object(callee) } else { None },
                        args,
                    };
                }
                let mut keys: Vec<String> = Vec::new();
                for candidate in candidates {
                    if self.in_project(&candidate)
                        && let Some(key) = function_key(candidate)
                        && !keys.contains(&key)
                    {
                        keys.push(key);
                    }
                }
                if self.in_template {
                    return CallShape::Dependent { keys, args };
                }
                // Outside a template, an argument of a type clang does not
                // know (its header not found) left the call unresolved. One
                // candidate is the callee; of several, the search by name
                // keeps those in the caller's scope.
                match <[String; 1]>::try_from(keys) {
                    Ok([key]) => CallShape::Direct {
                        key,
                        dynamic: false,
                        args,
                    },
                    Err(_) => CallShape::Unresolved,
                }
            }
            K::UnexposedExpr => CallShape::Unresolved,
            _ => {
                let through = self.eval(callee);
                if through.is_empty() {
                    CallShape::Unresolved
                } else {
                    CallShape::Indirect {
                        through,
                        kind: IndirectKind::FunctionPointer,
                        args,
                    }
                }
            }
        }
    }

    fn library_call<'tu>(
        &mut self,
        call: Entity<'tu>,
        target: Entity<'tu>,
        name: &str,
        object: Option<Entity<'tu>>,
        mut args: Vec<Entity<'tu>>,
    ) -> CallShape<'tu> {
        if name == "operator()"
            && let Some(object) = object
        {
            let through = self.eval(object);
            return CallShape::Indirect {
                through,
                kind: IndirectKind::Callable,
                args,
            };
        }
        if matches!(name, "invoke" | "invoke_r") && !args.is_empty() {
            let function = args.remove(0);
            let through = self.eval(function);
            return CallShape::Indirect {
                through,
                kind: IndirectKind::Callable,
                args,
            };
        }
        if matches!(
            name,
            "make_unique" | "make_shared" | "make_unique_for_overwrite"
        ) && let Some(keys) = self.constructors_of_result(call, args.len())
        {
            return CallShape::Constructors { keys, args };
        }
        CallShape::Library {
            target,
            is_constructor: target.get_kind() == K::Constructor,
            object,
            args,
        }
    }

    /// For `std::make_unique<T>(args…)`: the constructors of `T` taking that
    /// many arguments (all constructors if none match exactly).
    fn constructors_of_result(&mut self, call: Entity<'_>, arity: usize) -> Option<Vec<String>> {
        let result = call.get_type()?.get_canonical_type();
        let class = result
            .get_template_argument_types()?
            .into_iter()
            .next()??
            .get_declaration()?;
        if !self.in_project(&class) {
            return None;
        }
        let constructors: Vec<Entity<'_>> = class
            .get_children()
            .into_iter()
            .filter(|c| c.get_kind() == K::Constructor)
            .collect();
        let parameter_count = |c: &Entity<'_>| {
            c.get_children()
                .iter()
                .filter(|p| p.get_kind() == K::ParmDecl)
                .count()
        };
        let exact: Vec<Entity<'_>> = constructors
            .iter()
            .copied()
            .filter(|c| parameter_count(c) == arity)
            .collect();
        let chosen = if exact.is_empty() {
            constructors
        } else {
            exact
        };
        let keys: Vec<String> = chosen.into_iter().filter_map(function_key).collect();
        (!keys.is_empty()).then_some(keys)
    }

    // ----- values ----------------------------------------------------------

    /// The functions and slots an expression may evaluate to.
    fn eval(&mut self, e: Entity<'_>) -> Vec<Val> {
        let mut out = Vec::new();
        self.eval_into(e, &mut out, 0);
        out.sort();
        out.dedup();
        out
    }

    fn eval_into(&mut self, e: Entity<'_>, out: &mut Vec<Val>, depth: usize) {
        if depth > 48 {
            return;
        }
        // Numbers and booleans never hold a function (`v.size()`, `f(x) > 0`).
        if e.get_type()
            .is_some_and(|t| is_arithmetic(t.get_canonical_type().get_kind()))
        {
            return;
        }
        let depth = depth + 1;
        if let Some((callee, _)) = recovery_parts(e) {
            // A call clang could not check yields what its callee returns,
            // not the callee.
            let keys: BTreeSet<String> = named_functions(callee)
                .into_iter()
                .filter(|t| self.in_project(t))
                .filter_map(function_key)
                .collect();
            if keys.len() == 1 {
                out.extend(keys.into_iter().map(|k| Val::Slot(format!("R|{k}"))));
            }
            return;
        }
        match e.get_kind() {
            K::DeclRefExpr | K::MemberRefExpr => match e.get_reference() {
                Some(target) if is_function_kind(target.get_kind()) => {
                    if self.in_project(&target)
                        && !is_implicit(target)
                        && let Some(key) = function_key(target)
                    {
                        out.push(Val::Func(key));
                    }
                }
                Some(target) if is_slot_kind(target.get_kind()) => {
                    match self.slot_of_declaration(target) {
                        Some(slot) => out.push(Val::Slot(slot)),
                        // A field of a library type (`it->second`): look through it.
                        None => {
                            for child in e.get_children() {
                                self.eval_into(child, out, depth);
                            }
                        }
                    }
                }
                _ => {}
            },
            K::LambdaExpr => {
                if let Some(key) = lambda_operator(e).and_then(function_key) {
                    out.push(Val::Func(key));
                }
            }
            K::CallExpr => self.eval_call(e, out, depth),
            K::ConditionalOperator => {
                for branch in e.get_children().into_iter().skip(1) {
                    self.eval_into(branch, out, depth);
                }
            }
            K::BinaryOperator => {
                let children = e.get_children();
                if let [lhs, rhs] = children.as_slice() {
                    match binary_operator(e, *lhs).as_deref() {
                        Some("=") => self.eval_into(*lhs, out, depth),
                        Some(",") => self.eval_into(*rhs, out, depth),
                        _ => {}
                    }
                }
            }
            K::ArraySubscriptExpr => {
                if let Some(base) = e.get_children().first() {
                    self.eval_into(*base, out, depth);
                }
            }
            K::InitListExpr => {
                if self.project_record_fields(e).is_none() {
                    for child in e.get_children() {
                        self.eval_into(child, out, depth);
                    }
                }
            }
            K::UnaryOperator
            | K::ParenExpr
            | K::UnexposedExpr
            | K::CStyleCastExpr
            | K::StaticCastExpr
            | K::ReinterpretCastExpr
            | K::ConstCastExpr
            | K::FunctionalCastExpr => {
                for child in e.get_children() {
                    self.eval_into(child, out, depth);
                }
            }
            _ => {}
        }
    }

    fn eval_call(&mut self, e: Entity<'_>, out: &mut Vec<Val>, depth: usize) {
        match self.resolve_call(e) {
            CallShape::Direct { key, .. } => out.push(Val::Slot(format!("R|{key}"))),
            CallShape::Dependent { keys, .. } => {
                out.extend(keys.into_iter().map(|k| Val::Slot(format!("R|{k}"))))
            }
            CallShape::Indirect { .. } => {
                if let Some(site) = self.loc_of(&e) {
                    out.push(Val::Slot(format!("X|{}", site.key())));
                }
            }
            CallShape::Library {
                is_constructor: true,
                args,
                ..
            } => {
                for arg in args {
                    self.eval_into(arg, out, depth);
                }
            }
            CallShape::Library {
                object: Some(object),
                ..
            } => self.eval_into(object, out, depth),
            CallShape::Library {
                object: None, args, ..
            } => {
                for arg in args {
                    self.eval_into(arg, out, depth);
                }
            }
            CallShape::LambdaConversion {
                object: Some(object),
            } => self.eval_into(object, out, depth),
            CallShape::Constructors { .. }
            | CallShape::LambdaConversion { object: None }
            | CallShape::Unresolved
            | CallShape::Ignored => {}
        }
    }

    /// The slot key for a variable, parameter, field or structured binding,
    /// if it is declared in the project.
    fn slot_of_declaration(&mut self, d: Entity<'_>) -> Option<String> {
        if !self.in_project(&d) {
            return None;
        }
        match d.get_kind() {
            K::VarDecl | K::UnexposedDecl => d.get_usr().map(|u| format!("V|{}", u.0)),
            K::FieldDecl => d.get_usr().map(|u| format!("F|{}", u.0)),
            K::ParmDecl => {
                let function = d.get_semantic_parent()?;
                let key = function_key(function)?;
                let index = function
                    .get_children()
                    .into_iter()
                    .filter(|c| c.get_kind() == K::ParmDecl)
                    .position(|p| p == d)?;
                Some(format!("P|{key}|{index}"))
            }
            _ => None,
        }
    }

    /// The fields of the project struct an initialiser list builds, or
    /// `None` when it builds something else (array, library type, scalar).
    fn project_record_fields<'tu>(&mut self, e: Entity<'tu>) -> Option<Vec<Entity<'tu>>> {
        let record = e.get_type()?.get_canonical_type();
        if record.get_kind() != TypeKind::Record {
            return None;
        }
        let declaration = record.get_declaration()?;
        if !self.in_project(&declaration) {
            return None;
        }
        record.get_fields()
    }
}

// ----- helpers that need no walker state -----------------------------------

fn is_function_kind(kind: K) -> bool {
    matches!(
        kind,
        K::FunctionDecl
            | K::Method
            | K::Constructor
            | K::Destructor
            | K::ConversionFunction
            | K::FunctionTemplate
    )
}

fn is_slot_kind(kind: K) -> bool {
    matches!(
        kind,
        K::VarDecl | K::ParmDecl | K::FieldDecl | K::UnexposedDecl
    )
}

fn is_class_kind(kind: K) -> bool {
    matches!(
        kind,
        K::ClassDecl
            | K::StructDecl
            | K::UnionDecl
            | K::ClassTemplate
            | K::ClassTemplatePartialSpecialization
    )
}

/// Whether a function is a template or a member of one, at any depth.
fn is_templated(function: Entity<'_>) -> bool {
    let mut current = Some(function);
    while let Some(e) = current {
        match e.get_kind() {
            K::FunctionTemplate | K::ClassTemplate | K::ClassTemplatePartialSpecialization => {
                return true;
            }
            K::TranslationUnit => return false,
            _ => current = e.get_semantic_parent(),
        }
    }
    false
}

fn is_lambda_class(class: Entity<'_>) -> bool {
    class.get_kind() == K::ClassDecl
        && class
            .get_display_name()
            .is_some_and(|n| n.starts_with("(lambda"))
}

fn is_arithmetic(kind: TypeKind) -> bool {
    matches!(
        kind,
        TypeKind::Bool
            | TypeKind::CharS
            | TypeKind::CharU
            | TypeKind::SChar
            | TypeKind::UChar
            | TypeKind::Short
            | TypeKind::UShort
            | TypeKind::Int
            | TypeKind::UInt
            | TypeKind::Long
            | TypeKind::ULong
            | TypeKind::LongLong
            | TypeKind::ULongLong
            | TypeKind::Float
            | TypeKind::Double
            | TypeKind::LongDouble
            | TypeKind::Enum
    )
}

/// A function the compiler declares itself where it is first used, such as
/// `__builtin_va_start`. Where that use is depends on which bodies were
/// parsed, so the declaration may land in a project file. No source text
/// declares it: it has no parameters or return type of its own, and the
/// `extern "C"` block clang puts it in sits exactly where it does.
fn is_builtin(function: Entity<'_>) -> bool {
    if function.get_kind() != K::FunctionDecl {
        return false;
    }
    let Some(parent) = function.get_semantic_parent() else {
        return false;
    };
    if !matches!(parent.get_kind(), K::LinkageSpec | K::TranslationUnit)
        || !function.get_children().is_empty()
    {
        return false;
    }
    let range = function.get_range();
    match parent.get_kind() {
        K::LinkageSpec => {
            parent.get_location() == function.get_location() && parent.get_range() == range
        }
        K::TranslationUnit => range.is_some_and(|r| Some(r.get_start()) == function.get_location()),
        _ => false,
    }
}

/// Members the compiler declares implicitly (e.g. a default constructor)
/// share their class's location.
fn is_implicit(function: Entity<'_>) -> bool {
    let Some(class) = function.get_semantic_parent() else {
        return false;
    };
    is_class_kind(class.get_kind()) && function.get_location() == class.get_location()
}

/// Stable key of a function: the USR of the template it was instantiated
/// from, or of the function itself. Lambdas get keys of their own (see
/// [`lambda_key`]).
fn function_key(e: Entity<'_>) -> Option<String> {
    let mut e = e;
    for _ in 0..4 {
        match e.get_template() {
            Some(template) if template != e => e = template,
            _ => break,
        }
    }
    if let Some(closure) = e.get_semantic_parent().filter(|p| is_lambda_class(*p)) {
        return lambda_key(closure);
    }
    e.get_usr().map(|u| u.0).filter(|u| !u.is_empty())
}

/// clang's USR for a lambda contains its file offset, which changes with
/// every edit above it. Instead, key a lambda by its enclosing function and
/// its position relative to that function, so it keeps its identity (and the
/// UI its selection) while the file is edited elsewhere.
fn lambda_key(closure: Entity<'_>) -> Option<String> {
    let at = closure.get_location()?.get_file_location();
    let outer = closure.get_semantic_parent()?;
    if is_function_kind(outer.get_kind()) {
        let outer_key = function_key(outer)?;
        let outer_line = outer.get_location()?.get_file_location().line;
        return Some(format!(
            "{outer_key}@λ{}:{}",
            at.line.saturating_sub(outer_line),
            at.column
        ));
    }
    let file = at.file?.get_path();
    let name = file.file_name()?.to_string_lossy().to_string();
    Some(format!("λ@{name}:{}:{}", at.line, at.column))
}

/// The `operator()` declarations of a class type that is not a lambda's.
fn functor_operators(ty: Type<'_>) -> Vec<Entity<'_>> {
    let ty = ty.get_canonical_type();
    if ty.get_kind() != TypeKind::Record {
        return Vec::new();
    }
    let Some(class) = ty.get_declaration() else {
        return Vec::new();
    };
    if is_lambda_class(class) {
        return Vec::new();
    }
    class
        .get_children()
        .into_iter()
        .filter(|c| {
            matches!(c.get_kind(), K::Method | K::FunctionTemplate)
                && c.get_name().as_deref() == Some("operator()")
        })
        .collect()
}

/// Whether a call is written as `callee(arguments)`: the callee starts the
/// call and a parenthesis follows it. Inside a macro only the start is
/// compared, where the tokens were spelled.
fn has_call_syntax(call: Entity<'_>, callee: Entity<'_>) -> bool {
    let (Some(call_range), Some(callee_range)) = (call.get_range(), callee.get_range()) else {
        return true;
    };
    let call_start = call_range.get_start().get_spelling_location();
    let callee_start = callee_range.get_start().get_spelling_location();
    if call_start.file.map(|f| f.get_path()) != callee_start.file.map(|f| f.get_path()) {
        return true;
    }
    if call_start.offset != callee_start.offset {
        return false;
    }
    let in_macro = call_range.get_start().get_expansion_location().offset
        != call_range.get_start().get_file_location().offset;
    if in_macro {
        return true;
    }
    let callee_end = callee_range.get_end().get_file_location().offset;
    call_range
        .tokenize()
        .into_iter()
        .find(|t| t.get_range().get_start().get_file_location().offset >= callee_end)
        .is_none_or(|t| t.get_spelling() == "(")
}

/// The `operator()` of a lambda's closure type.
fn lambda_operator(lambda: Entity<'_>) -> Option<Entity<'_>> {
    let closure = lambda.get_type()?.get_declaration()?;
    closure.get_children().into_iter().find(|c| {
        matches!(c.get_kind(), K::Method | K::FunctionTemplate)
            && c.get_name().as_deref() == Some("operator()")
    })
}

/// Skips implicit wrappers and parentheses. An unexposed expression that
/// is wider than its first child, such as a call clang could not check, is
/// no wrapper.
fn strip(e: Entity<'_>) -> Entity<'_> {
    let mut e = e;
    while let Some(child) = e.get_children().first().copied() {
        match e.get_kind() {
            K::ParenExpr => e = child,
            K::UnexposedExpr if same_extent(e, child) => e = child,
            _ => break,
        }
    }
    e
}

fn same_extent(a: Entity<'_>, b: Entity<'_>) -> bool {
    let offsets = |e: Entity<'_>| {
        e.get_range().map(|r| {
            (
                r.get_start().get_file_location().offset,
                r.get_end().get_file_location().offset,
            )
        })
    };
    offsets(a) == offsets(b)
}

/// The callee and arguments of a call clang kept only as a `RecoveryExpr`:
/// an unexposed expression whose first child names a function, followed by
/// `(`. An implicit conversion of a function name spans just the name.
fn recovery_parts(e: Entity<'_>) -> Option<(Entity<'_>, Vec<Entity<'_>>)> {
    if e.get_kind() != K::UnexposedExpr {
        return None;
    }
    let children = e.get_children();
    let callee = *children.first()?;
    if !matches!(callee.get_kind(), K::MemberRefExpr | K::DeclRefExpr) {
        return None;
    }
    let outer = e.get_range()?;
    let callee_end = callee.get_range()?.get_end().get_file_location().offset;
    if outer.get_end().get_file_location().offset <= callee_end {
        return None;
    }
    let opens = outer
        .tokenize()
        .into_iter()
        .find(|t| t.get_range().get_start().get_file_location().offset >= callee_end)
        .is_some_and(|t| t.get_spelling() == "(");
    if !opens || named_functions(callee).is_empty() {
        return None;
    }
    Some((callee, children[1..].to_vec()))
}

/// The function a name refers to, or the overloads it may mean.
fn named_functions(callee: Entity<'_>) -> Vec<Entity<'_>> {
    match callee.get_reference() {
        Some(target) if is_function_kind(target.get_kind()) => vec![target],
        _ => overload_set(callee),
    }
}

/// The object of `object.method(...)`, if spelled out.
fn member_object(callee: Entity<'_>) -> Option<Entity<'_>> {
    let callee = strip(callee);
    if callee.get_kind() != K::MemberRefExpr {
        return None;
    }
    callee
        .get_children()
        .into_iter()
        .find(|c| c.is_expression())
}

fn overload_set(callee: Entity<'_>) -> Vec<Entity<'_>> {
    let reference = if callee.get_kind() == K::OverloadedDeclRef {
        Some(callee)
    } else {
        callee
            .get_reference()
            .filter(|r| r.get_kind() == K::OverloadedDeclRef)
            .or_else(|| {
                callee
                    .get_children()
                    .into_iter()
                    .find(|c| c.get_kind() == K::OverloadedDeclRef)
            })
    };
    reference
        .and_then(|r| r.get_overloaded_declarations())
        .unwrap_or_default()
}

fn indirect_kind(ty: Type<'_>) -> IndirectKind {
    let ty = ty.get_canonical_type();
    match ty.get_kind() {
        TypeKind::MemberPointer => IndirectKind::MemberPointer,
        TypeKind::FunctionPrototype | TypeKind::FunctionNoPrototype => {
            IndirectKind::FunctionPointer
        }
        TypeKind::Pointer | TypeKind::LValueReference | TypeKind::RValueReference => {
            let points_to_function = ty.get_pointee_type().is_some_and(|p| {
                matches!(
                    p.get_canonical_type().get_kind(),
                    TypeKind::FunctionPrototype | TypeKind::FunctionNoPrototype
                )
            });
            if points_to_function {
                IndirectKind::FunctionPointer
            } else {
                IndirectKind::Callable
            }
        }
        _ => IndirectKind::Callable,
    }
}

/// Spelling of a binary operator: the first punctuation token after the
/// left operand.
fn binary_operator(e: Entity<'_>, lhs: Entity<'_>) -> Option<String> {
    let lhs_end = lhs.get_range()?.get_end().get_file_location().offset;
    e.get_range()?
        .tokenize()
        .into_iter()
        .find(|t| {
            t.get_kind() == TokenKind::Punctuation
                && t.get_range().get_start().get_file_location().offset >= lhs_end
        })
        .map(|t| t.get_spelling())
}

fn slots_only(values: Vec<Val>) -> Vec<String> {
    values
        .into_iter()
        .filter_map(|v| match v {
            Val::Slot(s) => Some(s),
            Val::Func(_) => None,
        })
        .collect()
}

/// Names of the enclosing namespaces and classes, outermost first.
fn scope_names(e: Entity<'_>) -> Vec<String> {
    let mut names = Vec::new();
    let mut current = e.get_semantic_parent();
    while let Some(parent) = current {
        match parent.get_kind() {
            K::Namespace => names.push(
                parent
                    .get_name()
                    .unwrap_or_else(|| "(anonymous)".to_string()),
            ),
            kind if is_class_kind(kind) => {
                if is_lambda_class(parent) {
                    names.push("λ".to_string());
                } else {
                    names.push(class_name(parent));
                }
            }
            K::FunctionDecl | K::Method | K::FunctionTemplate => {
                names.push(parent.get_name().unwrap_or_default())
            }
            K::TranslationUnit => break,
            _ => {}
        }
        current = parent.get_semantic_parent();
    }
    names.reverse();
    names
}

/// A class's name. clang names an unnamed class after its location, with
/// the full path; `struct { … } parse;` is named after its variable instead.
fn class_name(class: Entity<'_>) -> String {
    match class.get_name() {
        Some(name) if !name.starts_with('(') => name,
        _ => declared_variable(class).unwrap_or_else(|| "(anonymous)".to_string()),
    }
}

/// The variable a class definition declares: the identifier after its `}`.
fn declared_variable(class: Entity<'_>) -> Option<String> {
    let end = class.get_range()?.get_end();
    let at = end.get_file_location();
    let file = at.file?;
    let length = file.get_contents().map_or(0, |c| c.len() as u32);
    let stop = (at.offset + 200).min(length);
    if stop <= at.offset {
        return None;
    }
    let range = clang::source::SourceRange::new(end, file.get_offset_location(stop));
    range
        .tokenize()
        .into_iter()
        .find(|t| t.get_spelling() != "}")
        .filter(|t| t.get_kind() == TokenKind::Identifier)
        .map(|t| t.get_spelling())
}

fn qualified(scopes: &[String], name: &str) -> String {
    let mut parts: Vec<&str> = scopes
        .iter()
        .map(String::as_str)
        .filter(|s| *s != "(anonymous)")
        .collect();
    parts.push(name);
    parts.join("::")
}

/// The call's source text, shortened.
fn source_text(e: Entity<'_>) -> String {
    let Some(range) = e.get_range() else {
        return String::new();
    };
    let mut text = String::new();
    let mut previous_was_word = false;
    for token in range.tokenize() {
        let spelling = token.get_spelling();
        let is_word = spelling
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if is_word && previous_was_word {
            text.push(' ');
        }
        text.push_str(&spelling);
        previous_was_word = is_word;
        if text.chars().count() > 72 {
            text.push('…');
            break;
        }
    }
    text
}

// ----- libraries -------------------------------------------------------------

/// Header names (without extension) of the C library and POSIX.
const LIBC_HEADERS: &[&str] = &[
    "assert",
    "complex",
    "ctype",
    "errno",
    "fenv",
    "float",
    "inttypes",
    "iso646",
    "limits",
    "locale",
    "math",
    "setjmp",
    "signal",
    "stdalign",
    "stdarg",
    "stdatomic",
    "stdbool",
    "stddef",
    "stdint",
    "stdio",
    "stdlib",
    "stdnoreturn",
    "string",
    "strings",
    "tgmath",
    "threads",
    "time",
    "uchar",
    "wchar",
    "wctype",
    "unistd",
    "fcntl",
    "dirent",
    "dlfcn",
    "poll",
    "sched",
    "semaphore",
    "termios",
    "netdb",
    "pwd",
    "grp",
    "glob",
    "fnmatch",
    "libgen",
    "syslog",
    "utime",
    "alloca",
    "features",
    "endian",
    "byteswap",
    "malloc",
    "memory",
    "search",
    "spawn",
    "regex",
    "iconv",
    "resolv",
    "ifaddrs",
    "getopt",
    "langinfo",
    "err",
    "error",
    "ftw",
    "wordexp",
];
/// Directories below the system include root that belong to the C library.
const LIBC_DIRS: &[&str] = &[
    "bits",
    "sys",
    "asm",
    "asm-generic",
    "linux",
    "gnu",
    "netinet",
    "arpa",
    "net",
];
/// What a library's headers are called when they differ from the name the
/// build files give it.
const HEADER_ALIASES: &[(&str, &str)] = &[
    ("Threads", "pthread"),
    ("OpenGL", "GL"),
    ("CURL", "curl"),
    ("BZip2", "bzlib"),
    ("JPEG", "jpeglib"),
    ("GTest", "gmock"),
    ("z", "zlib"),
    ("ssl", "openssl"),
    ("dl", "dlfcn"),
    ("m", "math"),
];
/// Directories in a header's path that say nothing about its library.
const GENERIC_DIRS: &[&str] = &[
    "", "/", "usr", "local", "opt", "include", "inc", "lib", "lib64", "share", "src", "home",
];

/// The include directories in compiler arguments, longest first, then the
/// system include roots.
fn include_dirs(args: &[String]) -> Vec<PathBuf> {
    const FLAGS: &[&str] = &["-isystem", "-iquote", "-idirafter", "-I"];
    let mut dirs = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if FLAGS.contains(&arg.as_str()) {
            if let Some(dir) = args.get(i + 1) {
                dirs.push(PathBuf::from(dir));
            }
            i += 2;
            continue;
        }
        if let Some(dir) = FLAGS
            .iter()
            .find_map(|f| arg.strip_prefix(f))
            .filter(|d| !d.is_empty())
        {
            dirs.push(PathBuf::from(dir));
        }
        i += 1;
    }
    dirs.push(PathBuf::from("/usr/local/include"));
    dirs.push(PathBuf::from("/usr/include"));
    dirs.sort_by_key(|d| std::cmp::Reverse(d.as_os_str().len()));
    dirs.dedup();
    dirs
}

/// Names the library a header belongs to: `std` for the C++ standard
/// library, `libc` for the C library and POSIX, otherwise the directory below
/// the include root (`SDL2/SDL.h` is `SDL2`) or the header's name. Where that
/// name matches a library the build files name (`known`), it takes that
/// library's spelling: `pthread.h` is `Threads`, `openssl/ssl.h` is
/// `OpenSSL`, `sqlite3.h` is `SQLite3`. Failing that, a directory further up
/// may name a known library: `qt6/QtCore/qstring.h` is `Qt6`.
pub fn library_name(header: &Path, include_dirs: &[PathBuf], known: &[String]) -> String {
    let parts: Vec<String> = header
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    if parts.iter().any(|p| p == "c++") {
        return "std".to_string();
    }
    // Compiler headers (stddef.h, emmintrin.h, …) in GCC's or Clang's
    // resource directory: `…/lib/gcc/<target>/<version>/include`,
    // `…/lib/clang/<version>/include`, or Ubuntu's
    // `/usr/include/clang/<version>/include`.
    let resource = parts
        .iter()
        .position(|p| p == "clang" || p == "gcc")
        .is_some_and(|i| {
            i > 0
                && matches!(parts[i - 1].as_str(), "lib" | "lib64" | "include")
                && parts[i + 1..].iter().any(|p| p == "include")
        });
    if resource {
        return "libc".to_string();
    }
    let below = include_dirs
        .iter()
        .find_map(|dir| header.strip_prefix(dir).ok())
        .map(|r| {
            r.components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| {
            // Not below a known include directory: below the last `include`
            // in its path, else the file alone.
            let from = parts
                .iter()
                .rposition(|p| p == "include")
                .filter(|&i| i + 1 < parts.len())
                .map_or(parts.len().saturating_sub(1), |i| i + 1);
            parts[from..].to_vec()
        });
    // The multiarch directory (`x86_64-linux-gnu/…`) holds C library parts.
    let below: Vec<String> = match below.first() {
        Some(first) if first.contains("-linux-") && below.len() > 1 => below[1..].to_vec(),
        _ => below,
    };
    let name = match below.as_slice() {
        [file] => stem(file),
        [dir, ..] => dir.clone(),
        [] => stem(parts.last().map_or("", String::as_str)),
    };
    if let Some(library) = known_library(&name, known) {
        return library;
    }
    if (below.len() == 1 && LIBC_HEADERS.contains(&name.as_str()))
        || (below.len() > 1 && LIBC_DIRS.contains(&name.as_str()))
    {
        return "libc".to_string();
    }
    parts[..parts.len().saturating_sub(1)]
        .iter()
        .rev()
        .filter(|dir| !GENERIC_DIRS.contains(&dir.as_str()) && !dir.contains("-linux-"))
        .find_map(|dir| known_library(dir, known))
        .unwrap_or(name)
}

/// The library a header the compiler did not find belongs to, from its path
/// as written in the `#include`: only a library the build files name.
pub fn missing_library(written: &str, known: &[String]) -> Option<String> {
    let parts: Vec<&str> = written
        .split(['/', '\\'])
        .filter(|p| !p.is_empty())
        .collect();
    let name = match parts.as_slice() {
        [file] => stem(file),
        [dir, ..] => dir.to_string(),
        [] => return None,
    };
    known_library(&name, known).or_else(|| {
        parts[..parts.len() - 1]
            .iter()
            .rev()
            .find_map(|dir| known_library(dir, known))
    })
}

/// Namespaces that differ from the name of their library.
const NAMESPACE_ALIASES: &[(&str, &str)] = &[
    ("OpenCV", "cv"),
    ("GTest", "testing"),
    ("pugixml", "pugi"),
    ("jsoncpp", "Json"),
    ("cppzmq", "zmq"),
    ("ZeroMQ", "zmq"),
    ("SFML", "sf"),
    ("Microsoft.GSL", "gsl"),
    ("range-v3", "ranges"),
];

/// Of `libraries`, the one a namespace (or a class in no namespace) is
/// named after: the same name as its library (`spdlog`, `fmt`), one
/// differing by a version or suffix (`Eigen` is `Eigen3`, `nlohmann` is
/// `nlohmann_json`), or a known alias (`cv` is `OpenCV`).
pub fn namespace_library(namespace: &str, libraries: &[String]) -> Option<String> {
    let plain_namespace = plain(namespace);
    NAMESPACE_ALIASES
        .iter()
        .filter(|(_, alias)| plain(alias) == plain_namespace)
        .find_map(|(library, _)| libraries.iter().find(|l| l.as_str() == *library))
        .cloned()
        .or_else(|| known_library(namespace, libraries))
}

/// A file name without its extensions.
fn stem(file: &str) -> String {
    file.split('.').next().unwrap_or(file).to_string()
}

/// The known library a header name or directory stands for: one spelled the
/// same (ignoring case and a `lib` prefix) or through [`HEADER_ALIASES`];
/// failing that, one that differs by a version or a suffix (`libssh2_sftp`
/// is `Libssh2`, `sqlite3` is `SQLite`, `gtk` is `GTK3`, `nlohmann` is
/// `nlohmann_json`).
fn known_library(name: &str, known: &[String]) -> Option<String> {
    let name = plain(name);
    known
        .iter()
        .find(|library| spellings(library).contains(&name))
        .or_else(|| {
            known.iter().find(|library| {
                spellings(library).iter().any(|s| {
                    s.len() > 1 && name.len() > 1 && (extends(&name, s) || extends(s, &name))
                })
            })
        })
        .cloned()
}

/// A library's name and the [`HEADER_ALIASES`] of its headers, plain.
fn spellings(library: &str) -> Vec<String> {
    std::iter::once(plain(library))
        .chain(
            HEADER_ALIASES
                .iter()
                .filter(|(l, _)| *l == library)
                .map(|(_, alias)| plain(alias)),
        )
        .collect()
}

/// Lowercase, without a `lib` prefix: `LibLZMA` and `lzma` are the same.
fn plain(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    match lower.strip_prefix("lib") {
        Some(rest) if rest.len() > 1 => rest.to_string(),
        _ => lower,
    }
}

/// `name` is `base` followed by a version and/or a `_` or `-` suffix:
/// `sqlite3` and `libssh2_sftp`, not `zlibrary`.
fn extends(name: &str, base: &str) -> bool {
    name.strip_prefix(base).is_some_and(|rest| {
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        rest.is_empty() || rest.starts_with(['_', '-'])
    }) && name != base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_lists_differ_from_initialisers() {
        let named = |list: &str| named_parameters(list.as_bytes());
        assert!(named(
            "spdlog::format_string_t<Args...> fmt, Args&&... args"
        ));
        assert!(named("ns::tmpl<int, ns::U> x"));
        assert!(named("const ns::T& x, int n = 3, char* names[]"));
        assert!(named("ns::T* p"));
        assert!(!named(""));
        assert!(!named("void"));
        assert!(!named("&target"));
        assert!(!named("a, b"));
        assert!(!named("make<1>(x)"));
        assert!(!named("unsigned int"));
        assert!(!named("return x"));
    }

    #[test]
    fn declarators_end_in_a_body_or_a_semicolon() {
        let text = "namespace n {\nvoid f(lib::t<A...> a) const noexcept { g(); }\nint v(&x);\ntemplate <class T> void h(lib::t<T> x) -> void requires (sizeof(T) > 1);\n}\n";
        let source = SourceText::new(text);
        let at = |line: u32, column: u32| Loc {
            file: "x.hpp".to_string(),
            line,
            column,
        };
        let f = Declarator::read(&source, &at(2, 6), "f").expect("a declarator");
        let (open, close) = f.body.expect("a body");
        assert_eq!(&text[open..=close], "{ g(); }");
        assert!(f.after_void && f.named_parameters);
        assert_eq!(f.parameters(&source), "lib::t<A...> a");
        let v = Declarator::read(&source, &at(3, 5), "v").expect("a declarator");
        assert!(v.body.is_none() && !v.after_void && !v.named_parameters);
        let h = Declarator::read(&source, &at(4, 25), "h").expect("a declarator");
        assert!(h.body.is_none() && h.after_void && h.named_parameters);
        assert!(Declarator::read(&source, &at(2, 6), "g").is_none());
    }

    #[test]
    fn libraries_are_named_after_their_headers() {
        let dirs = include_dirs(&["-I/opt/sdl/include".to_string()]);
        let packages = vec![
            "Threads".to_string(),
            "ZLIB".to_string(),
            "SDL2".to_string(),
        ];
        let name = |h: &str| library_name(Path::new(h), &dirs, &packages);
        assert_eq!(name("/usr/include/c++/13/bits/stl_vector.h"), "std");
        assert_eq!(
            name("/usr/include/clang/18.1.3/include/emmintrin.h"),
            "libc"
        );
        assert_eq!(name("/usr/include/resolv.h"), "libc");
        assert_eq!(name("/usr/include/zlib_extra.h"), "ZLIB");
        assert_eq!(name("/usr/include/zlibrary.h"), "zlibrary");
        assert_eq!(
            name("/usr/lib/llvm-18/lib/clang/18/include/stddef.h"),
            "libc"
        );
        assert_eq!(
            name("/usr/include/x86_64-linux-gnu/c++/13/bits/c++config.h"),
            "std"
        );
        assert_eq!(name("/usr/include/stdio.h"), "libc");
        assert_eq!(name("/usr/include/x86_64-linux-gnu/bits/stdio2.h"), "libc");
        assert_eq!(name("/usr/include/pthread.h"), "Threads");
        assert_eq!(name("/usr/include/zlib.h"), "ZLIB");
        assert_eq!(name("/opt/sdl/include/SDL2/SDL_video.h"), "SDL2");
        assert_eq!(name("/usr/include/boost/asio/io_context.hpp"), "boost");
        assert_eq!(
            name("/usr/lib/llvm-18/lib/clang/18/include/stddef.h"),
            "libc"
        );
    }

    #[test]
    fn headers_take_the_names_the_build_links_them_by() {
        let dirs = include_dirs(&[
            "-isystem".to_string(),
            "/usr/include/x86_64-linux-gnu/qt6/QtCore".to_string(),
            "-I/usr/include/eigen3".to_string(),
            "-I/usr/include/gtk-3.0".to_string(),
        ]);
        let known: Vec<String> = [
            "SQLite3",
            "LibLZMA",
            "BZip2",
            "OpenSSL",
            "Qt6",
            "Eigen3",
            "GTK3",
            "nlohmann_json",
            "Protobuf",
            "OpenGL",
            "dl",
            "uuid",
        ]
        .map(String::from)
        .to_vec();
        let name = |h: &str| library_name(Path::new(h), &dirs, &known);
        assert_eq!(name("/usr/include/sqlite3.h"), "SQLite3");
        assert_eq!(name("/usr/include/lzma.h"), "LibLZMA");
        assert_eq!(name("/usr/include/bzlib.h"), "BZip2");
        assert_eq!(name("/usr/include/openssl/ssl.h"), "OpenSSL");
        assert_eq!(
            name("/usr/include/x86_64-linux-gnu/qt6/QtCore/qstring.h"),
            "Qt6"
        );
        assert_eq!(name("/usr/include/eigen3/Eigen/Core"), "Eigen3");
        assert_eq!(name("/usr/include/gtk-3.0/gtk/gtk.h"), "GTK3");
        assert_eq!(name("/usr/include/nlohmann/json.hpp"), "nlohmann_json");
        assert_eq!(name("/usr/include/google/protobuf/message.h"), "Protobuf");
        assert_eq!(name("/usr/include/GL/gl.h"), "OpenGL");
        assert_eq!(name("/usr/include/dlfcn.h"), "dl");
        assert_eq!(name("/usr/include/uuid/uuid.h"), "uuid");
        // Only what extends a name by a version or a suffix matches.
        assert_eq!(name("/usr/include/glib-2.0/glib.h"), "glib-2.0");
        assert_eq!(name("/usr/include/stdio.h"), "libc");
        assert_eq!(name("/usr/include/c++/13/vector"), "std");

        // A header the compiler did not find names a known library only.
        let missing = |h: &str| missing_library(h, &known);
        assert_eq!(missing("openssl/ssl.h"), Some("OpenSSL".to_string()));
        assert_eq!(missing("sqlite3.h"), Some("SQLite3".to_string()));
        assert_eq!(
            missing("nlohmann/json.hpp"),
            Some("nlohmann_json".to_string())
        );
        assert_eq!(
            missing("google/protobuf/message.h"),
            Some("Protobuf".to_string())
        );
        assert_eq!(missing("generated/version.h"), None);
        assert_eq!(missing("ui_mainwindow.h"), None);
    }
}
