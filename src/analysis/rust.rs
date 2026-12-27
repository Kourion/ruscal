//! Rust front end: loads a Cargo workspace with rust-analyzer and records the
//! same raw facts the C++ front end records for a translation unit.
//!
//! How Rust maps onto the facts:
//! - modules are Rust modules: every file brings its module path along
//!   (`graph/layout` for `src/graph/layout.rs`, the crate root is `""`);
//! - a function belongs to its module's interface when it is visible outside
//!   that module (`pub`, `pub(crate)`, `pub(super)`);
//! - methods declared in a trait are virtual, and a method in
//!   `impl Trait for T` overrides the trait's method of the same name;
//! - a method call on a `dyn Trait` receiver dispatches dynamically; a call
//!   through a generic `T: Trait` may reach any implementation (dependent);
//! - a closure whose value is stored, returned or handed to project code is
//!   a function of its own (λ); a closure handed straight to library code
//!   (iterator adapters, `thread::spawn`) stays part of its function and its
//!   calls count there. Its parameters receive what the receiver holds, so
//!   `tasks.iter().for_each(|t| (t.run)())` still finds the pointers;
//! - function values flow like in C++: through locals, parameters, fields
//!   (one slot per field), returns and collections (`push`, `insert`, …);
//!   wrappers such as `Box::new`, `Arc::new` and `Some` pass them through;
//! - a call into another crate is noted with the library it belongs to: the
//!   workspace's direct dependency it comes through (`egui` via `eframe`),
//!   `std` for the standard library; nothing inside the library is walked;
//! - macros are expanded, so the calls inside `info!(…)` count;
//! - `#[cfg(test)]` code is left out.
//!
//! The whole workspace is one unit. [`Workspace`] stays loaded between runs:
//! changed files are fed in and the workspace is walked again, while
//! rust-analyzer keeps every result the change does not touch.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use either::Either;
use ra_ap_hir::{
    AsAssocItem, AssocItem, AssocItemContainer, CallableKind, Crate, DefWithBody,
    ExpressionStoreOwner, Function, HasSource, HasVisibility, HirFileId, Local, Module, ModuleDef,
    PathResolution, Semantics, Visibility,
};
use ra_ap_ide_db::{ChangeWithProcMacros, RootDatabase};
use ra_ap_load_cargo::{LoadCargoConfig, ProcMacroServerChoice, load_workspace_at};
use ra_ap_paths::AbsPathBuf;
use ra_ap_project_model::{CargoConfig, RustLibSource};
use ra_ap_syntax::ast::{self, HasArgList, HasLoopBody, HasName};
use ra_ap_syntax::{AstNode, SyntaxNode, TextRange, TextSize};
use ra_ap_vfs::{FileId, Vfs, VfsPath};

use super::facts::{
    Access, CallFact, Callee, FlowFact, FnFact, FnKind, IndirectKind, LibraryCallFact, Loc,
    SlotFact, SlotKindFact, Span, TuFacts, Val,
};

/// Library methods that put their arguments into the receiver.
const INSERTS: &[&str] = &[
    "push",
    "push_back",
    "push_front",
    "insert",
    "extend",
    "append",
    "set",
    "replace",
    "or_insert",
    "get_or_insert",
    "send",
    "store",
];
/// Library functions that return what they are given (`Box::new`, …).
const WRAPPERS: &[&str] = &["new", "from", "pin", "into"];
/// Macro expansions nested deeper than this are not followed.
const MAX_MACRO_DEPTH: usize = 32;

/// A loaded Cargo workspace. It takes file changes and is walked again;
/// rust-analyzer keeps everything a change does not touch (name resolution
/// of the dependencies, type inference of unchanged functions).
pub struct Workspace {
    db: RootDatabase,
    vfs: Vfs,
    root: PathBuf,
    /// Whether the x86 intrinsics were left out ([`leave_out_intrinsics`]).
    intrinsics_left_out: bool,
}

impl Workspace {
    pub fn load(root: &Path, threads: usize) -> Result<Self, String> {
        let cargo = CargoConfig {
            sysroot: Some(RustLibSource::Discover),
            set_test: false,
            ..CargoConfig::default()
        };
        let load = LoadCargoConfig {
            load_out_dirs_from_check: false,
            with_proc_macro_server: ProcMacroServerChoice::None,
            prefill_caches: false,
            num_worker_threads: 1,
            proc_macro_processes: 1,
        };
        let (db, vfs, _) = load_workspace_at(root, &cargo, &load, &|_| {})
            .map_err(|e| format!("cannot load the Cargo workspace: {e:#}"))?;
        let mut db = db;
        let intrinsics_left_out = leave_out_intrinsics(&mut db, &vfs, root);
        prime(&db, &vfs, root, threads);
        Ok(Workspace {
            db,
            vfs,
            root: root.to_path_buf(),
            intrinsics_left_out,
        })
    }

    /// Feeds changed files in. `false` means the change needs a fresh load:
    /// a manifest changed, or a source file is new to the workspace.
    pub fn update(&mut self, changed: &[PathBuf]) -> bool {
        let mut change = ChangeWithProcMacros::default();
        for path in changed {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "Cargo.toml" || name == "Cargo.lock" {
                return false;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let absolute = path.canonicalize().unwrap_or_else(|_| path.clone());
            let vfs_path = VfsPath::from(AbsPathBuf::assert_utf8(absolute));
            let text = std::fs::read_to_string(path).ok();
            // A file that now names intrinsics needs them back.
            if self.intrinsics_left_out
                && text
                    .as_ref()
                    .is_some_and(|t| INTRINSIC_WORDS.iter().any(|w| t.contains(w)))
            {
                return false;
            }
            match self.vfs.file_id(&vfs_path) {
                Some((file_id, _)) => change.change_file(file_id, text),
                None if path.exists() => return false,
                None => {}
            }
        }
        self.db.apply_change(change);
        true
    }

    /// Walks the workspace and records its facts.
    pub fn facts(&self) -> TuFacts {
        let started = Instant::now();
        let mut facts = TuFacts {
            main_file: self.root.join("Cargo.toml"),
            ..TuFacts::default()
        };
        // Type queries need the database attached to this thread.
        ra_ap_hir::attach_db(&self.db, || {
            let mut walker = Walker::new(&self.db, &self.root, &mut facts);
            walker.run(&self.vfs);
        });
        facts.files.push("Cargo.toml".to_string());
        facts.parse_seconds = started.elapsed().as_secs_f64();
        facts
    }
}

/// Where `core` keeps the x86 SIMD intrinsics: 185,000 lines, more than
/// `core` itself, that rust-analyzer resolves before any crate that depends
/// on `core`.
const INTRINSICS: &str = "/stdarch/crates/core_arch/src/x86";

/// Words a file uses when it calls or names SIMD intrinsics.
const INTRINSIC_WORDS: &[&str] = &["arch::", "simd", "_mm", "__m"];

/// Empties the files of the x86 intrinsics when no workspace file names them.
/// Nothing else in the standard library uses them in a way the walk reads, so
/// the facts stay the same, and resolving `core` takes about half as long.
fn leave_out_intrinsics(db: &mut RootDatabase, vfs: &Vfs, root: &Path) -> bool {
    let mut intrinsics = Vec::new();
    for (file_id, path) in vfs.iter() {
        let Some(path) = path.as_path() else { continue };
        let path = path.as_str();
        if path.contains(INTRINSICS) {
            intrinsics.push(file_id);
        } else if Path::new(path).starts_with(root)
            && path.ends_with(".rs")
            && std::fs::read_to_string(path)
                .is_ok_and(|text| INTRINSIC_WORDS.iter().any(|w| text.contains(w)))
        {
            return false;
        }
    }
    let mut change = ChangeWithProcMacros::default();
    for file_id in intrinsics {
        change.change_file(file_id, Some(String::new()));
    }
    db.apply_change(change);
    true
}

/// Computes ahead, on every core, what the walk would otherwise compute on
/// one thread as it goes: the name resolution of the workspace's crates and
/// of everything they depend on, then the types in the workspace's function
/// bodies. rust-analyzer keeps the results, and they are the same whichever
/// thread computed them, so the walk only finds more of them ready.
fn prime(db: &RootDatabase, vfs: &Vfs, root: &Path, threads: usize) {
    if threads < 2 {
        return;
    }
    let started = Instant::now();
    let local: Vec<Crate> = Crate::all(db)
        .into_iter()
        .filter(|k| k.origin(db).is_local())
        .collect();
    // The workspace's crates and what they depend on, transitively: the
    // crates whose names the walk needs resolved.
    let mut scope = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = local.clone();
    while let Some(krate) = stack.pop() {
        if seen.insert(krate) {
            scope.push(krate);
            stack.extend(krate.dependencies(db).into_iter().map(|d| d.krate));
        }
    }
    let scope: Vec<_> = scope.iter().map(|&k| k.into()).collect();
    ra_ap_ide_db::prime_caches::parallel_prime_caches(db, &scope, threads, &|_| {});
    let resolved = started.elapsed().as_secs_f64();
    infer_bodies(db, vfs, root, &local, threads);
    crate::debug!(
        "Rust workspace primed on {threads} threads: names in {resolved:.2}s, types in {:.2}s",
        started.elapsed().as_secs_f64() - resolved
    );
}

/// Infers the types in every function body of the workspace's own files, on
/// `threads` threads.
fn infer_bodies(db: &RootDatabase, vfs: &Vfs, root: &Path, local: &[Crate], threads: usize) {
    let files: Vec<FileId> = vfs
        .iter()
        .filter(|(_, path)| {
            path.as_path().is_some_and(|path| {
                let path = Path::new(path.as_str());
                path.extension().is_some_and(|e| e == "rs")
                    && path
                        .strip_prefix(root)
                        .is_ok_and(|relative| !in_build_directory(root, relative))
            })
        })
        .map(|(file_id, _)| file_id)
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads.min(files.len()) {
            let db = db.clone();
            let (files, next) = (&files, &next);
            scope.spawn(move || {
                ra_ap_hir::attach_db(&db, || {
                    let sema = Semantics::new(&db);
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(&file_id) = files.get(i) else { break };
                        let Some(module) = sema.file_to_module_def(file_id) else {
                            continue;
                        };
                        if !local.contains(&module.krate(&db)) {
                            continue;
                        }
                        let source = sema.parse(sema.attach_first_edition(file_id));
                        for node in source.syntax().descendants() {
                            let Some(function) = ast::Fn::cast(node) else {
                                continue;
                            };
                            if let Some(def) = sema.to_fn_def(&function) {
                                // Asking for the first type infers the body.
                                let _ = DefWithBody::from(def).expression_types(&db).next();
                            }
                        }
                    }
                });
            });
        }
    });
}

struct FileInfo {
    relative: String,
    line_starts: Vec<u32>,
}

struct Owner {
    key: String,
    line: u32,
}

struct Walker<'a> {
    sema: Semantics<'a, RootDatabase>,
    db: &'a RootDatabase,
    root: &'a Path,
    facts: &'a mut TuFacts,
    files: HashMap<FileId, FileInfo>,
    local_crates: HashSet<Crate>,
    several_crates: bool,
    keys: HashMap<Function, String>,
    used_keys: HashSet<String>,
    /// Functions with a fact; calls to anything else are library calls.
    known: HashSet<Function>,
    /// Trait method → methods that implement it.
    implementations: HashMap<Function, Vec<Function>>,
    /// Closures that are functions of their own, by file and range.
    lambdas: HashMap<(HirFileId, TextRange), String>,
    slots: HashSet<String>,
    owners: Vec<Owner>,
    macro_depth: usize,
    /// Direct dependencies of the workspace's crates: crate, name, and every
    /// crate reachable through it.
    dependencies: Vec<(Crate, String, HashSet<Crate>)>,
    library_names: HashMap<Crate, String>,
    library_seen: HashSet<(String, String, String)>,
}

impl<'a> Walker<'a> {
    fn new(db: &'a RootDatabase, root: &'a Path, facts: &'a mut TuFacts) -> Self {
        let local_crates: HashSet<Crate> = Crate::all(db)
            .into_iter()
            .filter(|k| k.origin(db).is_local())
            .collect();
        let several_crates = local_crates.len() > 1;
        let mut dependencies: Vec<(Crate, String, HashSet<Crate>)> = Vec::new();
        for krate in &local_crates {
            for dependency in krate.dependencies(db) {
                let d = dependency.krate;
                if local_crates.contains(&d)
                    || d.is_builtin(db)
                    || dependencies.iter().any(|(c, _, _)| *c == d)
                {
                    continue;
                }
                let mut reachable = HashSet::new();
                let mut stack = vec![d];
                while let Some(c) = stack.pop() {
                    if reachable.insert(c) {
                        stack.extend(c.dependencies(db).into_iter().map(|x| x.krate));
                    }
                }
                dependencies.push((d, dependency.name.as_str().to_string(), reachable));
            }
        }
        Walker {
            sema: Semantics::new(db),
            db,
            root,
            facts,
            files: HashMap::new(),
            local_crates,
            several_crates,
            keys: HashMap::new(),
            used_keys: HashSet::new(),
            known: HashSet::new(),
            implementations: HashMap::new(),
            lambdas: HashMap::new(),
            slots: HashSet::new(),
            owners: Vec::new(),
            macro_depth: 0,
            dependencies,
            library_names: HashMap::new(),
            library_seen: HashSet::new(),
        }
    }

    /// The library a crate belongs to: `std` for the standard library, else
    /// the direct dependency it is (or comes through, the closest one).
    fn library_of(&mut self, krate: Crate) -> String {
        if let Some(name) = self.library_names.get(&krate) {
            return name.clone();
        }
        let db = self.db;
        let name = if krate.is_builtin(db) {
            "std".to_string()
        } else if let Some((_, name, _)) = self.dependencies.iter().find(|(c, _, _)| *c == krate) {
            name.clone()
        } else if let Some((_, name, _)) = self
            .dependencies
            .iter()
            .filter(|(_, _, all)| all.contains(&krate))
            .min_by_key(|(_, _, all)| all.len())
        {
            name.clone()
        } else {
            krate.display_name(db).map_or_else(
                || "?".to_string(),
                |n| n.canonical_name().as_str().to_string(),
            )
        };
        self.library_names.insert(krate, name.clone());
        name
    }

    /// Notes a call into another crate; the crate itself is not walked.
    fn note_library_call(&mut self, f: Function, site: &Loc) {
        let krate = f.module(self.db).krate(self.db);
        if self.local_crates.contains(&krate) {
            return; // generated by a derive: neither ours to show nor a library
        }
        let library = self.library_of(krate);
        let (_, function, _) = self.naming(f);
        let caller = self.owner().to_string();
        if self
            .library_seen
            .insert((caller.clone(), library.clone(), function.clone()))
        {
            self.facts.library_calls.push(LibraryCallFact {
                caller,
                library,
                function,
                site: site.clone(),
                scope: None,
                key: None,
            });
        }
    }

    fn run(&mut self, vfs: &Vfs) {
        let db = self.db;
        if !Crate::all(db).iter().any(|k| {
            k.display_name(db)
                .is_some_and(|n| n.canonical_name().as_str() == "core")
        }) {
            self.facts.diagnostics.push((
                None,
                "Rust standard library sources not found (`rustup component add rust-src`); \
                 calls through standard types resolve less often"
                    .to_string(),
            ));
        }

        // Files of the workspace's own crates, with their module paths.
        let mut sources = Vec::new();
        for (file_id, path) in vfs.iter() {
            let Some(path) = path.as_path() else { continue };
            let path = Path::new(path.as_str());
            let Ok(relative) = path.strip_prefix(self.root) else {
                continue;
            };
            if path.extension().is_none_or(|e| e != "rs") || in_build_directory(self.root, relative)
            {
                continue;
            }
            let Some(module) = self.sema.file_to_module_def(file_id) else {
                continue;
            };
            if !self.local_crates.contains(&module.krate(db)) {
                continue;
            }
            let relative = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let source = self.sema.parse(self.sema.attach_first_edition(file_id));
            let text = source.syntax().text().to_string();
            let mut line_starts = vec![0];
            line_starts.extend(
                text.bytes()
                    .enumerate()
                    .filter(|(_, b)| *b == b'\n')
                    .map(|(i, _)| i as u32 + 1),
            );
            self.facts.files.push(relative.clone());
            self.facts
                .module_of_file
                .push((relative.clone(), self.module_path(module)));
            self.files.insert(
                file_id,
                FileInfo {
                    relative,
                    line_starts,
                },
            );
            sources.push(source);
        }

        // Every function first, so calls know what is local and what a trait
        // method's implementations are.
        let mut bodies = Vec::new();
        for source in &sources {
            for node in source.syntax().descendants() {
                let Some(function) = ast::Fn::cast(node) else {
                    continue;
                };
                let Some(def) = self.sema.to_fn_def(&function) else {
                    continue;
                };
                if self.known.insert(def) {
                    self.function_fact(def, &function);
                    bodies.push((def, function));
                }
            }
        }
        for (def, _) in &bodies {
            self.record_override(*def);
        }
        for (def, function) in &bodies {
            self.walk_function(*def, function);
        }
        // Initialisers of statics and consts: tables of function pointers.
        for source in &sources {
            for node in source.syntax().descendants() {
                if let Some(item) = ast::Static::cast(node.clone()) {
                    if let (Some(name), Some(value)) = (item.name(), item.body()) {
                        self.initialiser(&name, &value);
                    }
                } else if let Some(item) = ast::Const::cast(node)
                    && let (Some(name), Some(value)) = (item.name(), item.body())
                {
                    self.initialiser(&name, &value);
                }
            }
        }
    }

    // ----- names -------------------------------------------------------------

    /// `graph/layout`; the crate root is `""` (with several crates the crate
    /// name comes first).
    fn module_path(&self, module: Module) -> String {
        let db = self.db;
        let mut parts: Vec<String> = module
            .path_to_root(db)
            .into_iter()
            .rev()
            .filter_map(|m| m.name(db).map(|n| n.as_str().to_string()))
            .collect();
        if self.several_crates
            && let Some(name) = module.krate(db).display_name(db)
        {
            parts.insert(0, name.canonical_name().as_str().to_string());
        }
        parts.join("/")
    }

    /// (key, short name, qualified name) of a function.
    fn naming(&self, f: Function) -> (String, String, String) {
        let db = self.db;
        let module = self.module_path(f.module(db)).replace('/', "::");
        let name = f.name(db).as_str().to_string();
        let prefix = if module.is_empty() {
            String::new()
        } else {
            format!("{module}::")
        };
        let (key_part, short) = match f.as_assoc_item(db).map(|a| a.container(db)) {
            Some(AssocItemContainer::Trait(t)) => {
                let t = t.name(db).as_str().to_string();
                (format!("{t}::{name}"), format!("{t}::{name}"))
            }
            Some(AssocItemContainer::Impl(i)) => {
                let ty = i
                    .self_ty(db)
                    .as_adt()
                    .map(|a| a.name(db).as_str().to_string())
                    .or_else(|| {
                        i.source(db)
                            .and_then(|s| s.value.self_ty())
                            .map(|t| strip_generics(&t.syntax().text().to_string()))
                    })
                    .unwrap_or_else(|| "?".to_string());
                match i.trait_(db) {
                    Some(t) => (
                        format!("<{ty} as {}>::{name}", t.name(db).as_str()),
                        format!("{ty}::{name}"),
                    ),
                    None => (format!("{ty}::{name}"), format!("{ty}::{name}")),
                }
            }
            None => {
                // A function inside another function's body.
                let outer = f.source(db).and_then(|s| {
                    s.value
                        .syntax()
                        .ancestors()
                        .skip(1)
                        .find_map(ast::Fn::cast)
                        .and_then(|o| o.name())
                        .map(|n| n.text().to_string())
                });
                let path = match outer {
                    Some(outer) => format!("{outer}::{name}"),
                    None => name.clone(),
                };
                let last = module.rsplit("::").next().unwrap_or("");
                let short = if last.is_empty() {
                    path.clone()
                } else {
                    format!("{last}::{path}")
                };
                (path, short)
            }
        };
        (
            format!("rs:{prefix}{key_part}"),
            short,
            format!("{prefix}{key_part}"),
        )
    }

    fn key_of(&mut self, f: Function) -> String {
        if let Some(key) = self.keys.get(&f) {
            return key.clone();
        }
        let (mut key, _, _) = self.naming(f);
        if !self.used_keys.insert(key.clone()) {
            let base = key.clone();
            let mut n = 2;
            while !self.used_keys.insert(format!("{base}#{n}")) {
                n += 1;
            }
            key = format!("{base}#{n}");
        }
        self.keys.insert(f, key.clone());
        key
    }

    // ----- locations ---------------------------------------------------------

    fn position(&self, file: FileId, offset: TextSize) -> Option<Loc> {
        let info = self.files.get(&file)?;
        let offset = u32::from(offset);
        let line = info.line_starts.partition_point(|&s| s <= offset).max(1);
        Some(Loc {
            file: info.relative.clone(),
            line: line as u32,
            column: offset - info.line_starts[line - 1] + 1,
        })
    }

    /// Where a node is in the source; inside a macro, where the macro is used.
    fn loc(&self, node: &SyntaxNode) -> Loc {
        self.sema
            .original_range_opt(node)
            .and_then(|r| self.position(r.file_id.file_id(self.db), r.range.start()))
            .unwrap_or_default()
    }

    /// Where a node starts and ends, unless it comes from a macro.
    fn span(&self, node: &SyntaxNode) -> Option<Span> {
        if self.sema.hir_file_for(node).is_macro() {
            return None;
        }
        let range = self.sema.original_range_opt(node)?;
        let file = range.file_id.file_id(self.db);
        Some((
            self.position(file, range.range.start())?,
            self.position(file, range.range.end())?,
        ))
    }

    /// Location of a node that rust-analyzer parsed outside these semantics.
    fn loc_in(&self, file: HirFileId, range: TextRange) -> Option<Loc> {
        let file = file.file_id()?.file_id(self.db);
        self.position(file, range.start())
    }

    // ----- functions ---------------------------------------------------------

    fn function_fact(&mut self, f: Function, function: &ast::Fn) {
        let db = self.db;
        let key = self.key_of(f);
        let (_, name, qualified) = self.naming(f);
        let container = f.as_assoc_item(db).map(|a| a.container(db));
        let kind = match (&container, f.self_param(db).is_some()) {
            (None, _) => FnKind::Free,
            (Some(_), true) => FnKind::Method,
            (Some(_), false) => FnKind::StaticMethod,
        };
        let module = f.module(db);
        // A method in `impl Trait for T` is as visible as the trait.
        let trait_ = f.as_assoc_item(db).and_then(|a| a.implemented_trait(db));
        let in_interface = match (module.parent(db), trait_) {
            (Some(parent), Some(t)) => t.is_visible_from(db, parent),
            (Some(parent), None) => f.is_visible_from(db, parent),
            (None, _) => f.visibility(db) == Visibility::Public,
        };
        let loc = self.loc(
            function
                .name()
                .as_ref()
                .map_or(function.syntax(), |n| n.syntax()),
        );
        let signature = header(function);
        for (index, param) in function
            .param_list()
            .into_iter()
            .flat_map(|l| l.params())
            .enumerate()
        {
            self.parameter_slots(&key, index, &param, &loc);
        }
        self.facts.functions.push(FnFact {
            key,
            name,
            qualified,
            signature,
            kind,
            loc,
            is_definition: function.body().is_some(),
            in_interface,
            external_linkage: true,
            access: Access::None,
            in_detail_namespace: false,
            is_virtual: matches!(container, Some(AssocItemContainer::Trait(_))),
            enclosing: None,
            body: function.body().and_then(|b| self.span(b.syntax())),
            recovered: false,
        });
    }

    fn parameter_slots(&mut self, owner: &str, index: usize, param: &ast::Param, at: &Loc) {
        for pat in param.syntax().descendants().filter_map(ast::IdentPat::cast) {
            let name = pat.name().map_or("_".to_string(), |n| n.text().to_string());
            let loc = self.sema_loc_or(pat.syntax(), at);
            self.slot_fact(SlotFact {
                key: format!("P|{owner}|{index}"),
                name,
                kind: SlotKindFact::Parameter,
                loc,
                owner: Some(owner.to_string()),
            });
        }
    }

    fn sema_loc_or(&self, node: &SyntaxNode, fallback: &Loc) -> Loc {
        let loc = self.loc(node);
        if loc.file.is_empty() {
            fallback.clone()
        } else {
            loc
        }
    }

    /// `impl Trait for T { fn m }` overrides `Trait::m` when the trait is ours.
    fn record_override(&mut self, f: Function) {
        let db = self.db;
        let Some(item) = f.as_assoc_item(db) else {
            return;
        };
        let Some(t) = item.implemented_trait(db) else {
            return;
        };
        let name = f.name(db);
        let base = t.items(db).into_iter().find_map(|i| match i {
            AssocItem::Function(g) if g.name(db) == name => Some(g),
            _ => None,
        });
        if let Some(base) = base.filter(|b| self.known.contains(b)) {
            let (fk, bk) = (self.key_of(f), self.key_of(base));
            self.facts.overrides.push((fk, bk));
            self.implementations.entry(base).or_default().push(f);
        }
    }

    fn walk_function(&mut self, f: Function, function: &ast::Fn) {
        let key = self.key_of(f);
        let line = self.loc(function.syntax()).line;
        let Some(body) = function.body() else { return };
        self.owners.push(Owner {
            key: key.clone(),
            line,
        });
        let values = self.eval(&ast::Expr::BlockExpr(body.clone()));
        let site = self.loc(body.syntax());
        self.flow(&format!("R|{key}"), values, &site);
        self.owners.pop();
    }

    /// `static NAME: … = value;`: the value flows into the item's slot.
    fn initialiser(&mut self, name: &ast::Name, value: &ast::Expr) {
        let Some(path) = name.syntax().parent().and_then(|item| {
            let module = self.sema.scope(&item)?.module();
            Some(self.module_path(module))
        }) else {
            return;
        };
        let key = format!("V|static:{path}::{}", name.text());
        let values = self.eval(value);
        if values.is_empty() {
            return;
        }
        let loc = self.loc(name.syntax());
        self.slot_fact(SlotFact {
            key: key.clone(),
            name: name.text().to_string(),
            kind: SlotKindFact::Global,
            loc: loc.clone(),
            owner: None,
        });
        self.flow(&key, values, &loc);
    }

    fn owner(&self) -> &str {
        self.owners.last().map_or("", |o| o.key.as_str())
    }

    // ----- values ------------------------------------------------------------

    /// Walks an expression, recording the calls and flows inside it, and
    /// returns the function values it may evaluate to.
    fn eval(&mut self, expr: &ast::Expr) -> Vec<Val> {
        match expr {
            ast::Expr::PathExpr(e) => e.path().map_or_else(Vec::new, |p| self.path_value(&p)),
            ast::Expr::CallExpr(e) => self.call(e),
            ast::Expr::MethodCallExpr(e) => self.method_call(e),
            ast::Expr::ClosureExpr(e) => self.lambda(e),
            ast::Expr::MacroExpr(e) => match e.macro_call() {
                Some(m) => self.expand(&m),
                None => Vec::new(),
            },
            ast::Expr::FieldExpr(e) => {
                if let Some(receiver) = e.expr() {
                    self.eval(&receiver);
                }
                self.field_slot(e).map(Val::Slot).into_iter().collect()
            }
            ast::Expr::RecordExpr(e) => {
                self.record_literal(e);
                Vec::new()
            }
            ast::Expr::BlockExpr(e) => self.block(e),
            ast::Expr::ReturnExpr(e) => {
                if let Some(value) = e.expr() {
                    let values = self.eval(&value);
                    let site = self.loc(e.syntax());
                    let key = format!("R|{}", self.owner());
                    self.flow(&key, values, &site);
                }
                Vec::new()
            }
            ast::Expr::IfExpr(e) => {
                if let Some(c) = e.condition() {
                    self.eval(&c);
                }
                let mut out = e.then_branch().map_or_else(Vec::new, |b| self.block(&b));
                if let Some(other) = e.else_branch() {
                    out.extend(match other {
                        ast::ElseBranch::Block(b) => self.block(&b),
                        ast::ElseBranch::IfExpr(i) => self.eval(&ast::Expr::IfExpr(i)),
                    });
                }
                out
            }
            ast::Expr::LetExpr(e) => {
                let values = e.expr().map_or_else(Vec::new, |x| self.eval(&x));
                if let Some(pat) = e.pat() {
                    self.bind(&pat, values, e.syntax());
                }
                Vec::new()
            }
            ast::Expr::MatchExpr(e) => {
                let values = e.expr().map_or_else(Vec::new, |x| self.eval(&x));
                let mut out = Vec::new();
                for arm in e.match_arm_list().into_iter().flat_map(|l| l.arms()) {
                    if let Some(pat) = arm.pat() {
                        self.bind(&pat, values.clone(), arm.syntax());
                    }
                    if let Some(guard) = arm.guard().and_then(|g| g.condition()) {
                        self.eval(&guard);
                    }
                    if let Some(x) = arm.expr() {
                        out.extend(self.eval(&x));
                    }
                }
                out
            }
            ast::Expr::ForExpr(e) => {
                let values = e.iterable().map_or_else(Vec::new, |x| self.eval(&x));
                if let Some(pat) = e.pat() {
                    self.bind(&pat, values, e.syntax());
                }
                if let Some(body) = e.loop_body() {
                    self.block(&body);
                }
                Vec::new()
            }
            ast::Expr::BinExpr(e) => {
                let assign = matches!(e.op_kind(), Some(ast::BinaryOp::Assignment { op: None }));
                let values = e.rhs().map_or_else(Vec::new, |x| self.eval(&x));
                if let Some(lhs) = e.lhs() {
                    self.eval(&lhs);
                    if assign {
                        let site = self.loc(e.syntax());
                        for slot in self.place(&lhs) {
                            self.mark_out_parameter(&slot);
                            self.flow(&slot, values.clone(), &site);
                        }
                    }
                }
                Vec::new()
            }
            ast::Expr::ParenExpr(e) => self.eval_opt(e.expr()),
            ast::Expr::RefExpr(e) => self.eval_opt(e.expr()),
            ast::Expr::PrefixExpr(e) => self.eval_opt(e.expr()),
            ast::Expr::TryExpr(e) => self.eval_opt(e.expr()),
            ast::Expr::AwaitExpr(e) => self.eval_opt(e.expr()),
            ast::Expr::CastExpr(e) => self.eval_opt(e.expr()),
            ast::Expr::IndexExpr(e) => {
                if let Some(index) = e.index() {
                    self.eval(&index);
                }
                self.eval_opt(e.base())
            }
            ast::Expr::ArrayExpr(_) | ast::Expr::TupleExpr(_) => {
                let mut out = Vec::new();
                for child in expr.syntax().children().filter_map(ast::Expr::cast) {
                    out.extend(self.eval(&child));
                }
                out
            }
            _ => {
                self.walk_children(expr.syntax());
                Vec::new()
            }
        }
    }

    fn eval_opt(&mut self, expr: Option<ast::Expr>) -> Vec<Val> {
        expr.map_or_else(Vec::new, |e| self.eval(&e))
    }

    /// Walks the statements of a block; its value is the tail expression's.
    fn block(&mut self, block: &ast::BlockExpr) -> Vec<Val> {
        let Some(list) = block.stmt_list() else {
            return Vec::new();
        };
        for statement in list.statements() {
            self.statement(&statement);
        }
        list.tail_expr().map_or_else(Vec::new, |t| self.eval(&t))
    }

    fn statement(&mut self, statement: &ast::Stmt) {
        match statement {
            ast::Stmt::LetStmt(s) => {
                let values = s.initializer().map_or_else(Vec::new, |x| self.eval(&x));
                if let Some(pat) = s.pat() {
                    self.bind(&pat, values, s.syntax());
                }
                if let Some(other) = s.let_else().and_then(|e| e.block_expr()) {
                    self.block(&other);
                }
            }
            ast::Stmt::ExprStmt(s) => {
                if let Some(e) = s.expr() {
                    self.eval(&e);
                }
            }
            ast::Stmt::Item(ast::Item::MacroCall(m)) => {
                self.expand(m);
            }
            // Nested functions are walked on their own.
            ast::Stmt::Item(_) => {}
        }
    }

    /// For syntax without a value of its own: walk what is inside.
    fn walk_children(&mut self, node: &SyntaxNode) {
        for child in node.children() {
            if let Some(e) = ast::Expr::cast(child.clone()) {
                self.eval(&e);
            } else if let Some(s) = ast::Stmt::cast(child.clone()) {
                self.statement(&s);
            } else if ast::Item::cast(child.clone()).is_none() {
                self.walk_children(&child);
            }
        }
    }

    fn expand(&mut self, call: &ast::MacroCall) -> Vec<Val> {
        if self.macro_depth >= MAX_MACRO_DEPTH {
            return Vec::new();
        }
        let Some(expansion) = self.sema.expand_macro_call(call) else {
            return Vec::new();
        };
        self.macro_depth += 1;
        let node = expansion.value;
        let out = match ast::Expr::cast(node.clone()) {
            Some(e) => self.eval(&e),
            None => {
                self.walk_children(&node);
                Vec::new()
            }
        };
        self.macro_depth -= 1;
        out
    }

    fn path_value(&mut self, path: &ast::Path) -> Vec<Val> {
        match self.sema.resolve_path(path) {
            Some(PathResolution::Local(local)) => {
                self.local_slot(local).map(Val::Slot).into_iter().collect()
            }
            Some(PathResolution::Def(ModuleDef::Function(f))) if self.known.contains(&f) => {
                vec![Val::Func(self.key_of(f))]
            }
            Some(PathResolution::Def(def @ (ModuleDef::Static(_) | ModuleDef::Const(_))))
                if def
                    .module(self.db)
                    .is_some_and(|m| self.local_crates.contains(&m.krate(self.db))) =>
            {
                let module = self.module_path(def.module(self.db).expect("checked"));
                let name = def
                    .name(self.db)
                    .map_or_else(String::new, |n| n.as_str().to_string());
                let key = format!("V|static:{module}::{name}");
                let loc = self.loc(path.syntax());
                self.slot_fact(SlotFact {
                    key: key.clone(),
                    name,
                    kind: SlotKindFact::Global,
                    loc,
                    owner: None,
                });
                vec![Val::Slot(key)]
            }
            _ => Vec::new(),
        }
    }

    /// The slot of a local variable or parameter; `None` for `self`.
    fn local_slot(&mut self, local: Local) -> Option<String> {
        let db = self.db;
        let source = local.primary_source(db);
        let pat = source.as_ident_pat()?.clone();
        let file = source.source.file_id;
        let name = local.name(db).as_str().to_string();
        let param = pat.syntax().ancestors().find_map(ast::Param::cast);
        if let Some(param) = param
            && let Some(list) = param.syntax().parent().and_then(ast::ParamList::cast)
        {
            let index = list.params().position(|p| p == param)?;
            let owner_node = list.syntax().parent()?;
            if let Some(function) = ast::Fn::cast(owner_node.clone()) {
                // The parameter of a function: its function is the local's parent.
                let _ = function;
                if let Some(f) = self.function_of(local) {
                    return Some(format!("P|{}|{index}", self.key_of(f)));
                }
            } else if let Some(closure) = ast::ClosureExpr::cast(owner_node)
                && let Some(lambda) = self.lambdas.get(&(file, closure.syntax().text_range()))
            {
                return Some(format!("P|{lambda}|{index}"));
            }
        }
        let range = pat.syntax().text_range();
        let loc = self.loc_in(file, range).unwrap_or_default();
        let key = format!("V|{}:{}|{name}", loc.file, u32::from(range.start()));
        let owner = self.owner().to_string();
        self.slot_fact(SlotFact {
            key: key.clone(),
            name,
            kind: SlotKindFact::Local,
            loc,
            owner: Some(owner),
        });
        Some(key)
    }

    fn function_of(&self, local: Local) -> Option<Function> {
        match local.parent(self.db) {
            ExpressionStoreOwner::Body(DefWithBody::Function(f)) if self.known.contains(&f) => {
                Some(f)
            }
            _ => None,
        }
    }

    fn field_slot(&mut self, field: &ast::FieldExpr) -> Option<String> {
        let resolved = self.sema.resolve_field(field)?;
        let db = self.db;
        let (owner, name, def) = match resolved {
            Either::Left(f) => {
                let parent = f.parent_def(db);
                (
                    parent.name(db).as_str().to_string(),
                    f.name(db).as_str().to_string(),
                    Some(f),
                )
            }
            Either::Right(t) => {
                let ty = t.ty(db);
                let owner = ty
                    .as_adt()
                    .map_or("tuple".to_string(), |a| a.name(db).as_str().to_string());
                (owner, t.index.to_string(), None)
            }
        };
        Some(self.field_key(&owner, &name, def, field.syntax()))
    }

    fn field_key(
        &mut self,
        owner: &str,
        name: &str,
        def: Option<ra_ap_hir::Field>,
        at: &SyntaxNode,
    ) -> String {
        let module = def
            .map(|f| self.module_path(f.parent_def(self.db).module(self.db)))
            .unwrap_or_default();
        let key = format!("F|{module}::{owner}::{name}");
        if !self.slots.contains(&key) {
            let loc = def
                .and_then(|f| self.sema.source(f))
                .map(|s| self.loc(s.value.syntax()))
                .filter(|l| !l.file.is_empty())
                .unwrap_or_else(|| self.loc(at));
            self.slot_fact(SlotFact {
                key: key.clone(),
                name: format!("{owner}::{name}"),
                kind: SlotKindFact::Field,
                loc,
                owner: None,
            });
        }
        key
    }

    /// `S { field: value }` puts the value into the field's slot.
    fn record_literal(&mut self, record: &ast::RecordExpr) {
        let Some(list) = record.record_expr_field_list() else {
            return;
        };
        for field in list.fields() {
            let values = match field.expr() {
                Some(e) => self.eval(&e),
                None => Vec::new(),
            };
            let Some((def, local, _)) = self.sema.resolve_record_field(&field) else {
                continue;
            };
            let mut values = values;
            if field.expr().is_none()
                && let Some(local) = local
            {
                values.extend(self.local_slot(local).map(Val::Slot));
            }
            let owner = def.parent_def(self.db).name(self.db).as_str().to_string();
            let name = def.name(self.db).as_str().to_string();
            let key = self.field_key(&owner, &name, Some(def), field.syntax());
            let site = self.loc(field.syntax());
            self.flow(&key, values, &site);
        }
        if let Some(spread) = list.spread() {
            self.eval(&spread);
        }
    }

    /// Slots an assignment target or a container receiver stands for.
    fn place(&mut self, expr: &ast::Expr) -> Vec<String> {
        match expr {
            ast::Expr::PathExpr(e) => e
                .path()
                .map(|p| self.path_value(&p))
                .unwrap_or_default()
                .into_iter()
                .filter_map(|v| match v {
                    Val::Slot(s) => Some(s),
                    Val::Func(_) => None,
                })
                .collect(),
            ast::Expr::FieldExpr(e) => self.field_slot(e).into_iter().collect(),
            ast::Expr::IndexExpr(e) => e.base().map(|b| self.place(&b)).unwrap_or_default(),
            ast::Expr::ParenExpr(e) => e.expr().map(|b| self.place(&b)).unwrap_or_default(),
            ast::Expr::PrefixExpr(e) => e.expr().map(|b| self.place(&b)).unwrap_or_default(),
            ast::Expr::RefExpr(e) => e.expr().map(|b| self.place(&b)).unwrap_or_default(),
            ast::Expr::MethodCallExpr(e) => {
                let library = self
                    .sema
                    .resolve_method_call(e)
                    .is_none_or(|f| !self.known.contains(&f));
                if library {
                    e.receiver().map(|r| self.place(&r)).unwrap_or_default()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// Values flow into every variable a pattern binds.
    fn bind(&mut self, pat: &ast::Pat, values: Vec<Val>, at: &SyntaxNode) {
        let site = self.loc(at);
        for ident in pat.syntax().descendants().filter_map(ast::IdentPat::cast) {
            let Some(local) = self.sema.to_def(&ident) else {
                continue;
            };
            if let Some(slot) = self.local_slot(local) {
                self.flow(&slot, values.clone(), &site);
            }
        }
    }

    // ----- closures ----------------------------------------------------------

    /// A closure that becomes a function of its own.
    fn lambda(&mut self, closure: &ast::ClosureExpr) -> Vec<Val> {
        let loc = self.loc(closure.syntax());
        let (owner, owner_line) = match self.owners.last() {
            Some(o) => (o.key.clone(), o.line),
            None => return Vec::new(),
        };
        let key = format!(
            "{owner}@λ{}:{}",
            loc.line.saturating_sub(owner_line),
            loc.column
        );
        let file = self.sema.hir_file_for(closure.syntax());
        self.lambdas
            .insert((file, closure.syntax().text_range()), key.clone());
        let file_name = loc.file.rsplit('/').next().unwrap_or(&loc.file).to_string();
        let signature = closure.param_list().map_or("||".to_string(), |p| {
            collapse(&p.syntax().text().to_string())
        });
        for (index, param) in closure
            .param_list()
            .into_iter()
            .flat_map(|l| l.params())
            .enumerate()
        {
            self.parameter_slots(&key, index, &param, &loc);
        }
        self.facts.functions.push(FnFact {
            key: key.clone(),
            name: "λ".to_string(),
            qualified: format!("λ@{file_name}:{}", loc.line),
            signature: format!("closure {signature}"),
            kind: FnKind::Lambda,
            loc: loc.clone(),
            is_definition: true,
            in_interface: false,
            external_linkage: false,
            access: Access::None,
            in_detail_namespace: false,
            is_virtual: false,
            enclosing: Some(owner),
            body: closure.body().and_then(|b| self.span(b.syntax())),
            recovered: false,
        });
        self.owners.push(Owner {
            key: key.clone(),
            line: loc.line,
        });
        let values = self.eval_opt(closure.body());
        self.flow(&format!("R|{key}"), values, &loc);
        self.owners.pop();
        vec![Val::Func(key)]
    }

    /// A closure handed straight to library code: its body stays part of the
    /// current function, and its parameters receive `inputs`.
    fn folded(&mut self, closure: &ast::ClosureExpr, inputs: &[Val]) -> Vec<Val> {
        if let Some(list) = closure.param_list() {
            for param in list.params() {
                if let Some(pat) = param.pat() {
                    self.bind(&pat, inputs.to_vec(), param.syntax());
                }
            }
        }
        self.eval_opt(closure.body())
    }

    // ----- calls -------------------------------------------------------------

    fn call(&mut self, call: &ast::CallExpr) -> Vec<Val> {
        let Some(callee) = call.expr() else {
            return Vec::new();
        };
        let args: Vec<ast::Expr> = call.arg_list().into_iter().flat_map(|l| l.args()).collect();
        let site = self.loc(callee.syntax());
        let target = match &callee {
            ast::Expr::PathExpr(p) => p.path().and_then(|p| self.sema.resolve_path(&p)),
            _ => None,
        };
        match target {
            Some(PathResolution::Def(ModuleDef::Function(f))) if self.known.contains(&f) => {
                let mut values: Vec<Vec<Val>> = args.iter().map(|a| self.eval(a)).collect();
                if f.self_param(self.db).is_some() && !values.is_empty() {
                    values.remove(0); // `Type::method(receiver, …)`
                }
                let callee = self.dispatch(f, None);
                self.result_of(&callee, values, site, call.syntax())
            }
            Some(PathResolution::Def(ModuleDef::Function(f))) => {
                self.note_library_call(f, &site);
                let wrapper = WRAPPERS.contains(&f.name(self.db).as_str());
                self.library_call(&args, &[], wrapper, call.syntax(), &site)
            }
            Some(PathResolution::Def(ModuleDef::Adt(_) | ModuleDef::EnumVariant(_))) => {
                // A tuple struct or variant: holds what it is given.
                self.library_call(&args, &[], true, call.syntax(), &site)
            }
            Some(PathResolution::Def(_)) => {
                self.library_call(&args, &[], true, call.syntax(), &site)
            }
            Some(PathResolution::Local(local)) if let Some(key) = self.static_target(local) => {
                // A closure (or function) in a local of its own type: the
                // target is known statically, as for a C++ lambda.
                let values: Vec<Vec<Val>> = args.iter().map(|a| self.eval(a)).collect();
                let callee = Callee::Direct {
                    key,
                    dynamic: false,
                };
                self.result_of(&callee, values, site, call.syntax())
            }
            None if matches!(callee, ast::Expr::PathExpr(_)) => {
                // Usually an item a derive macro would provide (`Args::parse`).
                self.facts.unresolved_calls += 1;
                for a in &args {
                    self.eval(a);
                }
                Vec::new()
            }
            _ => {
                // Through a value: a closure, function pointer or `dyn Fn`.
                let through = self.eval(&callee);
                let values: Vec<Vec<Val>> = args.iter().map(|a| self.eval(a)).collect();
                let kind = match self
                    .sema
                    .type_of_expr(&callee)
                    .and_then(|t| t.original.as_callable(self.db))
                    .map(|c| c.kind())
                {
                    Some(CallableKind::FnPtr) => IndirectKind::FunctionPointer,
                    _ => IndirectKind::Callable,
                };
                let callee = Callee::Indirect { through, kind };
                self.result_of(&callee, values, site, call.syntax())
            }
        }
    }

    fn method_call(&mut self, call: &ast::MethodCallExpr) -> Vec<Val> {
        let receiver = call.receiver();
        let args: Vec<ast::Expr> = call.arg_list().into_iter().flat_map(|l| l.args()).collect();
        let site = self.loc(
            call.name_ref()
                .as_ref()
                .map_or(call.syntax(), |n| n.syntax()),
        );
        let resolved = self.sema.resolve_method_call(call);
        match resolved {
            Some(f) if self.known.contains(&f) => {
                if let Some(r) = &receiver {
                    self.eval(r);
                }
                let values: Vec<Vec<Val>> = args.iter().map(|a| self.eval(a)).collect();
                let callee = self.dispatch(f, receiver.as_ref());
                self.result_of(&callee, values, site, call.syntax())
            }
            other => {
                match other {
                    Some(f) => self.note_library_call(f, &site),
                    None => self.facts.unresolved_calls += 1,
                }
                let name = call
                    .name_ref()
                    .map(|n| n.text().to_string())
                    .unwrap_or_default();
                let inputs = receiver.as_ref().map_or_else(Vec::new, |r| self.eval(r));
                if INSERTS.contains(&name.as_str()) {
                    let mut values = Vec::new();
                    for a in &args {
                        values.extend(self.eval(a));
                    }
                    let places = receiver.as_ref().map(|r| self.place(r)).unwrap_or_default();
                    for place in places {
                        self.mark_out_parameter(&place);
                        self.flow(&place, values.clone(), &site);
                    }
                    return Vec::new();
                }
                let mut out = inputs.clone();
                out.extend(self.library_call(&args, &inputs, false, call.syntax(), &site));
                out
            }
        }
    }

    /// Arguments handed to library code. Wrappers pass their arguments'
    /// values on; anything else may call them: closures written in place are
    /// folded into the current function, other function values become an
    /// indirect call made by the library on the current function's behalf.
    fn library_call(
        &mut self,
        args: &[ast::Expr],
        inputs: &[Val],
        wrapper: bool,
        call: &SyntaxNode,
        site: &Loc,
    ) -> Vec<Val> {
        let mut out = Vec::new();
        for arg in args {
            let inner = strip(arg);
            if !wrapper && let ast::Expr::ClosureExpr(closure) = &inner {
                out.extend(self.folded(closure, inputs));
                continue;
            }
            if !wrapper && let Some(key) = self.named_function(&inner) {
                // `opt.map(strip)`: the library calls a known function.
                let site = self.loc(arg.syntax());
                self.record(
                    Callee::Direct {
                        key,
                        dynamic: false,
                    },
                    Vec::new(),
                    site,
                    call,
                );
                continue;
            }
            let values = self.eval(arg);
            if wrapper {
                out.extend(values);
                continue;
            }
            let callable = self
                .sema
                .type_of_expr(arg)
                .is_some_and(|t| t.original.as_callable(self.db).is_some());
            if callable && !values.is_empty() {
                let callee = Callee::Indirect {
                    through: values,
                    kind: IndirectKind::Callable,
                };
                self.record(callee, Vec::new(), site.clone(), call);
            }
        }
        out
    }

    /// The project function or λ a path names, when that is known without
    /// tracking values: a function, or a local holding a closure or function.
    fn named_function(&mut self, expr: &ast::Expr) -> Option<String> {
        let ast::Expr::PathExpr(p) = expr else {
            return None;
        };
        match self.sema.resolve_path(&p.path()?)? {
            PathResolution::Def(ModuleDef::Function(f)) if self.known.contains(&f) => {
                Some(self.key_of(f))
            }
            PathResolution::Local(local) => self.static_target(local),
            _ => None,
        }
    }

    /// For `let name = |…| …;` (or `= some_function;`): what `name` holds.
    /// Every closure has a type of its own, so such a local can hold nothing
    /// else.
    fn static_target(&mut self, local: Local) -> Option<String> {
        let source = local.primary_source(self.db);
        let file = source.source.file_id;
        let pat = source.as_ident_pat()?.clone();
        let statement = pat.syntax().parent().and_then(ast::LetStmt::cast)?;
        match strip(&statement.initializer()?) {
            ast::Expr::ClosureExpr(c) => {
                self.lambdas.get(&(file, c.syntax().text_range())).cloned()
            }
            ast::Expr::PathExpr(p) => match self.sema.resolve_path(&p.path()?)? {
                PathResolution::Def(ModuleDef::Function(f)) if self.known.contains(&f) => {
                    Some(self.key_of(f))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The callee of a call to a project function `f`, given the receiver.
    fn dispatch(&mut self, f: Function, receiver: Option<&ast::Expr>) -> Callee {
        let db = self.db;
        let in_trait = matches!(
            f.as_assoc_item(db).map(|a| a.container(db)),
            Some(AssocItemContainer::Trait(_))
        );
        if !in_trait {
            return Callee::Direct {
                key: self.key_of(f),
                dynamic: false,
            };
        }
        let dynamic = receiver
            .and_then(|r| self.sema.type_of_expr(r))
            .is_some_and(|t| t.original.autoderef(db).any(|t| t.as_dyn_trait().is_some()));
        let implementations = self.implementations.get(&f).cloned().unwrap_or_default();
        if dynamic || implementations.is_empty() {
            return Callee::Direct {
                key: self.key_of(f),
                dynamic,
            };
        }
        let mut keys: Vec<String> = implementations
            .into_iter()
            .map(|g| self.key_of(g))
            .collect();
        if f.has_body(db) {
            keys.push(self.key_of(f));
        }
        Callee::Candidates { keys }
    }

    /// Records a call and returns the values its result may hold.
    fn result_of(
        &mut self,
        callee: &Callee,
        args: Vec<Vec<Val>>,
        site: Loc,
        call: &SyntaxNode,
    ) -> Vec<Val> {
        let result = match callee {
            Callee::Direct { key, .. } => vec![Val::Slot(format!("R|{key}"))],
            Callee::Candidates { keys } => {
                keys.iter().map(|k| Val::Slot(format!("R|{k}"))).collect()
            }
            Callee::Indirect { .. } => vec![Val::Slot(format!("X|{}", site.key()))],
        };
        self.record(callee.clone(), args, site, call);
        result
    }

    fn record(&mut self, callee: Callee, args: Vec<Vec<Val>>, site: Loc, call: &SyntaxNode) {
        let text = match callee {
            Callee::Indirect { .. } => elide(&collapse(&call.text().to_string()), 80),
            _ => String::new(),
        };
        self.facts.calls.push(CallFact {
            caller: self.owner().to_string(),
            callee,
            site,
            args,
            text,
        });
    }

    // ----- facts -------------------------------------------------------------

    fn flow(&mut self, dst: &str, values: Vec<Val>, site: &Loc) {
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

    /// Writing into a parameter (of this function, or captured by this
    /// closure from an enclosing one) reaches the caller's argument (`&mut`,
    /// shared containers).
    fn mark_out_parameter(&mut self, slot: &str) {
        let own = self
            .owners
            .iter()
            .any(|o| slot.starts_with(&format!("P|{}|", o.key)));
        if own && !self.facts.out_parameters.iter().any(|p| p == slot) {
            self.facts.out_parameters.push(slot.to_string());
        }
    }

    fn slot_fact(&mut self, fact: SlotFact) {
        if self.slots.insert(fact.key.clone()) {
            self.facts.slots.push(fact);
        }
    }
}

/// The expression without parentheses, `&`, `move` wrappers.
/// Whether `relative` lies in a Cargo build directory. A module may well be
/// called `target`; a build directory holds Cargo's own marker files.
fn in_build_directory(root: &Path, relative: &Path) -> bool {
    let mut dir = root.to_path_buf();
    let components: Vec<_> = relative.components().collect();
    for component in &components[..components.len().saturating_sub(1)] {
        dir.push(component);
        if component.as_os_str() == "target"
            && ["CACHEDIR.TAG", ".rustc_info.json", "debug", "release"]
                .iter()
                .any(|marker| dir.join(marker).exists())
        {
            return true;
        }
    }
    false
}

fn strip(expr: &ast::Expr) -> ast::Expr {
    match expr {
        ast::Expr::ParenExpr(e) => e.expr().map_or_else(|| expr.clone(), |e| strip(&e)),
        ast::Expr::RefExpr(e) => e.expr().map_or_else(|| expr.clone(), |e| strip(&e)),
        _ => expr.clone(),
    }
}

/// The function's text up to its body, on one line.
fn header(function: &ast::Fn) -> String {
    let text = function.syntax().text().to_string();
    let start = u32::from(function.syntax().text_range().start());
    let end = function
        .body()
        .map(|b| u32::from(b.syntax().text_range().start()) - start)
        .unwrap_or(text.len() as u32) as usize;
    // Skip attributes and doc comments in front of the signature.
    let begin = function
        .fn_token()
        .map(|t| {
            let mut b = u32::from(t.text_range().start()) - start;
            if let Some(v) = ast::HasVisibility::visibility(function) {
                b = b.min(u32::from(v.syntax().text_range().start()) - start);
            }
            b as usize
        })
        .unwrap_or(0);
    collapse(text.get(begin..end).unwrap_or(&text))
        .trim_end()
        .to_string()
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

fn strip_generics(text: &str) -> String {
    text.split('<').next().unwrap_or(text).trim().to_string()
}
