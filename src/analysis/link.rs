//! Merges the facts of all translation units into one `model::Program`.
//!
//! Linking runs in two halves around the points-to solver:
//!
//! 1. [`prepare`] merges declarations of the same function, assigns every
//!    function to a module (its directory) and a visibility, and translates
//!    value flows and indirect calls into a [`points_to::Problem`].
//! 2. [`assemble`] reads the solver's answer and produces the program: call
//!    edges (including one edge per possible target of every indirect call),
//!    slots with the functions they may hold, and the flows between them.
//!
//! Module rule: a C++ function belongs to the directory of the file that
//! defines it. If the project keeps headers and sources in parallel
//! `include/` and `src/` trees, that first directory level is dropped so
//! `include/net` and `src/net` form one module, and a module's private
//! `include/` directory (`src/net/include`) belongs to the module itself.
//! Rust files bring their module path along (`graph/layout` for
//! `src/graph/layout.rs`).
//!
//! Visibility rule: a function is part of its module's public interface when
//! it is declared in its interface (a C++ header, which in a split layout
//! must be under the top `include/` tree; for Rust, visible outside its
//! module), has external linkage, is not in a `detail`-style namespace and,
//! for members, is public.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use super::by_name;
use super::extract;
use super::facts::{
    Access, BuildLibrary, CallFact, Callee, FnFact, FnKind, IndirectKind, LibraryIncludeFact, Loc,
    SlotKindFact, Span, TuFacts, UseKind, UseTarget, Val,
};
use super::points_to::{Dispatch, Node, Operand, Problem, Solution, Value};
use crate::model::{
    Call, CallKind, Dependency, DependencyKind, Diagnostic, Flow, FlowSource, Function, FunctionId,
    FunctionKind, IndirectSite, Library, LibraryCall, LibraryInclude, Location, Module, ModuleId,
    Program, Slot, SlotKind, Stats, Visibility,
};

/// Everything known after merging, plus the points-to problem to solve.
pub struct Linked {
    pub problem: Problem,
    libraries: Vec<Library>,
    library_calls: Vec<LibraryCall>,
    library_includes: Vec<LibraryInclude>,
    dependencies: Vec<Dependency>,
    modules: Vec<Module>,
    functions: Vec<Function>,
    calls: Vec<Call>,
    nodes: Vec<String>,
    node_names: HashMap<String, (String, SlotKind, Option<Location>, Option<FunctionId>)>,
    flow_sites: HashMap<(Node, Node), Location>,
    seed_sites: HashMap<(Node, Value), Location>,
    sites: Vec<PendingSite>,
    /// Calls found by name, kept where no other call joins the same pair.
    by_name: Vec<Call>,
    diagnostics: Vec<Diagnostic>,
    stats: Stats,
}

struct PendingSite {
    caller: FunctionId,
    node: Node,
    dispatch: usize,
    kind: CallKind,
    site: Location,
    text: String,
}

/// `build` are the libraries the build files name: the linked ones are
/// listed even when nothing calls or includes them.
pub fn prepare(root: &Path, units: &[&TuFacts], build: &[BuildLibrary]) -> Linked {
    let mut builder = Builder::default();
    builder.module_map = ModuleMap::new(
        units.iter().flat_map(|u| u.files.iter()),
        units.iter().flat_map(|u| u.module_of_file.iter().cloned()),
    );
    builder.modules = builder
        .module_map
        .modules(units.iter().flat_map(|u| u.files.iter()));
    builder.merge_functions(units);
    builder.collect_slot_names(units);
    builder.overrides = overriders(units, &builder.function_ids);
    for (&base, overriders) in &builder.overrides {
        builder.functions[base].overridden_by = overriders.clone();
    }
    builder.site_keys = site_keys(units);
    builder.out_parameters = units
        .iter()
        .flat_map(|u| u.out_parameters.iter().cloned())
        .collect();
    for unit in units {
        builder.flows(unit);
    }
    let mut seen_calls = HashSet::new();
    for unit in units {
        for call in &unit.calls {
            if seen_calls.insert((
                call.caller.clone(),
                format!("{:?}", call.callee),
                call.site.clone(),
            )) {
                builder.call(call);
            }
        }
    }
    builder.finish_problem();
    let (mut library_calls, promoted) = library_calls(units, &builder.function_ids);
    builder.calls.extend(promoted);
    let (by_name, library_calls_by_name) = builder.calls_by_name(root, units, build);
    let seen: HashSet<(FunctionId, String, String)> = library_calls
        .iter()
        .map(|(caller, library, function, _)| (*caller, library.clone(), function.clone()))
        .collect();
    library_calls.extend(library_calls_by_name.into_iter().filter(
        |(caller, library, function, _)| {
            !seen.contains(&(*caller, library.clone(), function.clone()))
        },
    ));
    let library_includes = library_includes(units, &builder.module_map, &builder.modules);
    let (libraries, library_calls, library_includes) =
        libraries(build, library_calls, library_includes, &builder.modules);
    let dependencies = dependencies(units);
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut seen = HashSet::new();
    for unit in units {
        for (loc, message) in &unit.diagnostics {
            if seen.insert((loc.clone(), message.clone())) {
                diagnostics.push(Diagnostic {
                    location: loc.as_ref().map(location),
                    message: message.clone(),
                });
            }
        }
    }
    let stats = Stats {
        translation_units: units.len(),
        files: builder.modules.iter().map(|m| m.files.len()).sum(),
        parse_seconds: units.iter().map(|u| u.parse_seconds).sum(),
        unresolved_calls: units.iter().map(|u| u.unresolved_calls).sum(),
        by_name_calls: 0,
    };
    Linked {
        problem: builder.problem,
        libraries,
        library_calls,
        library_includes,
        dependencies,
        modules: builder.modules,
        functions: builder.functions,
        calls: builder.calls,
        nodes: builder.nodes,
        node_names: builder.node_names,
        flow_sites: builder.flow_sites,
        seed_sites: builder.seed_sites,
        sites: builder.sites,
        by_name,
        diagnostics,
        stats,
    }
}

pub fn assemble(linked: Linked, solution: &Solution, root: &Path, generation: u64) -> Program {
    let overridden: HashSet<FunctionId> = linked.problem.expansions.keys().copied().collect();
    let Linked {
        problem: _,
        libraries,
        library_calls,
        library_includes,
        dependencies,
        modules,
        functions,
        mut calls,
        nodes,
        node_names,
        flow_sites,
        seed_sites,
        sites,
        by_name,
        diagnostics,
        mut stats,
    } = linked;

    let slots: Vec<Slot> = nodes
        .iter()
        .enumerate()
        .map(|(node, key)| {
            let (name, kind, location, owner) = node_names
                .get(key)
                .cloned()
                .unwrap_or_else(|| (key.clone(), SlotKind::Local, None, None));
            Slot {
                key: key.clone(),
                name,
                kind,
                location,
                owner,
                targets: solution.values[node].iter().copied().collect(),
            }
        })
        .collect();

    let mut flows: Vec<Flow> = Vec::new();
    for &(from, to) in &solution.edges {
        if !solution.values[from].is_empty() {
            flows.push(Flow {
                from: FlowSource::Slot(from),
                to,
                site: flow_sites.get(&(from, to)).cloned(),
            });
        }
    }
    let mut seeded = HashSet::new();
    for (node, value) in seed_sites
        .keys()
        .copied()
        .chain(solution.dispatch_seeds.iter().copied())
    {
        if seeded.insert((node, value)) {
            flows.push(Flow {
                from: FlowSource::Function(value),
                to: node,
                site: seed_sites.get(&(node, value)).cloned(),
            });
        }
    }
    // The seeds come from a hash map; a fixed order keeps views and exports
    // the same from run to run.
    flows.sort_by_key(|flow| {
        let from = match flow.from {
            FlowSource::Function(f) => (0, f),
            FlowSource::Slot(s) => (1, s),
        };
        (flow.to, from)
    });

    let mut indirect_sites = Vec::new();
    for site in sites {
        // A pointer to a pure virtual method dispatches to its overrides only.
        let targets: Vec<FunctionId> = solution.targets[site.dispatch]
            .iter()
            .copied()
            .filter(|&t| functions[t].has_body || !overridden.contains(&t))
            .collect();
        for &target in &targets {
            calls.push(Call {
                caller: site.caller,
                callee: target,
                kind: site.kind,
                site: site.site.clone(),
                via: Some(site.node),
            });
        }
        indirect_sites.push(IndirectSite {
            caller: site.caller,
            slot: site.node,
            kind: site.kind,
            site: site.site,
            text: site.text,
            targets,
        });
    }
    let joined: HashSet<(FunctionId, FunctionId)> =
        calls.iter().map(|c| (c.caller, c.callee)).collect();
    let before = calls.len();
    calls.extend(
        by_name
            .into_iter()
            .filter(|c| c.caller != c.callee && !joined.contains(&(c.caller, c.callee))),
    );
    let mut seen = HashSet::new();
    calls.retain(|c| seen.insert((c.caller, c.callee, c.kind, c.site.clone())));
    stats.by_name_calls = calls.len().saturating_sub(before);
    calls.sort_by(|a, b| (a.caller, a.callee, &a.site).cmp(&(b.caller, b.callee, &b.site)));
    indirect_sites.sort_by(|a, b| a.site.cmp(&b.site));

    Program {
        generation,
        root: root.to_path_buf(),
        languages: Vec::new(),
        modules,
        functions,
        calls,
        slots,
        flows,
        indirect_sites,
        libraries,
        library_calls,
        library_includes,
        dependencies,
        diagnostics,
        stats,
    }
}

/// A library call before the libraries are numbered: caller, library,
/// library function, site.
type NamedCall = (FunctionId, String, String, Location);

/// One call per (caller, library, function). Also the calls to project
/// functions that a system header made look like library calls, as direct
/// calls.
fn library_calls(
    units: &[&TuFacts],
    ids: &HashMap<String, FunctionId>,
) -> (Vec<NamedCall>, Vec<Call>) {
    let mut seen = HashSet::new();
    let mut found: Vec<NamedCall> = Vec::new();
    let mut promoted = Vec::new();
    for unit in units {
        for call in &unit.library_calls {
            let Some(&caller) = ids.get(&call.caller) else {
                continue;
            };
            if let Some(&callee) = call.key.as_ref().and_then(|k| ids.get(k)) {
                promoted.push(Call {
                    caller,
                    callee,
                    kind: CallKind::Direct,
                    site: location(&call.site),
                    via: None,
                });
                continue;
            }
            if seen.insert((caller, call.library.as_str(), call.function.as_str())) {
                found.push((
                    caller,
                    call.library.clone(),
                    call.function.clone(),
                    location(&call.site),
                ));
            }
        }
    }
    (found, promoted)
}

/// Where project files name other project files: one per file, file named
/// and kind, at the first place. A forward declaration names the file that
/// defines its type; one of a type the project does not define is left out.
fn dependencies(units: &[&TuFacts]) -> Vec<Dependency> {
    let mut defined: BTreeMap<&str, &Loc> = BTreeMap::new();
    for unit in units {
        for (usr, loc) in &unit.type_definitions {
            defined
                .entry(usr.as_str())
                .and_modify(|kept| *kept = (*kept).min(loc))
                .or_insert(loc);
        }
    }
    let mut first: BTreeMap<(&str, &str, DependencyKind), &Loc> = BTreeMap::new();
    for unit in units {
        for used in &unit.uses {
            let target = match &used.target {
                UseTarget::File(file) => file.as_str(),
                UseTarget::Type(usr) => match defined.get(usr.as_str()) {
                    Some(loc) => loc.file.as_str(),
                    None => continue,
                },
            };
            if target == used.site.file {
                continue;
            }
            let kind = match used.kind {
                UseKind::Include => DependencyKind::Include,
                UseKind::ForwardDeclaration => DependencyKind::ForwardDeclaration,
                UseKind::Import => DependencyKind::Import,
                UseKind::DeferredImport => DependencyKind::DeferredImport,
                UseKind::TypeCheckingImport => DependencyKind::TypeCheckingImport,
            };
            first
                .entry((used.site.file.as_str(), target, kind))
                .and_modify(|kept| *kept = (*kept).min(&used.site))
                .or_insert(&used.site);
        }
    }
    first
        .into_iter()
        .map(|((_, target, kind), site)| Dependency {
            kind,
            site: location(site),
            target: target.to_string(),
        })
        .collect()
}

/// One include per (file, library), with the module of the file. A header
/// found by any unit counts as found.
fn library_includes<'u>(
    units: &[&'u TuFacts],
    module_map: &ModuleMap,
    modules: &[Module],
) -> Vec<(ModuleId, &'u LibraryIncludeFact)> {
    let mut by_file: BTreeMap<(&str, &str), &LibraryIncludeFact> = BTreeMap::new();
    for unit in units {
        for include in &unit.library_includes {
            let key = (include.site.file.as_str(), include.library.as_str());
            match by_file.get(&key) {
                Some(kept) if kept.found || !include.found => {}
                _ => {
                    by_file.insert(key, include);
                }
            }
        }
    }
    by_file
        .into_values()
        .filter_map(|include| {
            let path = module_map.module_of(&include.site.file);
            let module = modules.iter().position(|m| m.path == path)?;
            Some((module, include))
        })
        .collect()
}

/// Every library the project links, includes or calls, sorted by name, and
/// the calls and includes numbered after them.
///
/// A linked name that nothing calls or includes and that names one of the
/// project's own modules is taken for a project target the build files
/// define in a way not read here (a function of their own, a loop), and
/// left out.
fn libraries(
    build: &[BuildLibrary],
    calls: Vec<NamedCall>,
    includes: Vec<(ModuleId, &LibraryIncludeFact)>,
    modules: &[Module],
) -> (Vec<Library>, Vec<LibraryCall>, Vec<LibraryInclude>) {
    let mut names: BTreeSet<&str> = calls
        .iter()
        .map(|(_, library, _, _)| library.as_str())
        .collect();
    names.extend(includes.iter().map(|(_, include)| include.library.as_str()));
    let module_names: HashSet<String> = modules
        .iter()
        .filter_map(|m| m.path.rsplit('/').next())
        .filter(|name| !name.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    for library in build.iter().filter(|l| !l.linked_as.is_empty()) {
        if names.contains(library.name.as_str())
            || !module_names.contains(&library.name.to_ascii_lowercase())
        {
            names.insert(&library.name);
        }
    }
    let libraries: Vec<Library> = names
        .iter()
        .map(|name| Library {
            name: name.to_string(),
            linked_as: build
                .iter()
                .find(|l| l.name == *name)
                .map(|l| l.linked_as.clone())
                .unwrap_or_default(),
        })
        .collect();
    let index = |name: &str| {
        libraries
            .binary_search_by(|l| l.name.as_str().cmp(name))
            .unwrap_or(0)
    };
    let mut library_calls: Vec<LibraryCall> = calls
        .iter()
        .map(|(caller, library, function, site)| LibraryCall {
            caller: *caller,
            library: index(library),
            function: function.clone(),
            site: site.clone(),
        })
        .collect();
    library_calls.sort_by(|a, b| {
        (a.caller, a.library, &a.function).cmp(&(b.caller, b.library, &b.function))
    });
    let library_includes = includes
        .into_iter()
        .map(|(module, include)| LibraryInclude {
            library: index(&include.library),
            module,
            site: location(&include.site),
            header: include.header.clone(),
            found: include.found,
        })
        .collect();
    (libraries, library_calls, library_includes)
}

/// What tells which library a call belongs to that the compiler did not
/// resolve because it did not find the library's headers: the namespace it
/// is written with (`spdlog::info(…)`), or the namespace a `using
/// namespace` brings in.
struct LibraryNames {
    /// Outermost namespace or class of the library functions the compiler
    /// resolved, and their library: `cv` is `OpenCV`.
    learned: HashMap<String, String>,
    /// Every library linked, included or called.
    all: Vec<String>,
    /// Per project file: the libraries whose headers a translation unit
    /// reaching it did not find.
    missing: HashMap<String, Vec<String>>,
    /// Per project file: the libraries whose headers the file itself
    /// includes, not found.
    missing_here: HashMap<String, Vec<String>>,
    /// Per project file: the libraries a translation unit reaching it
    /// found headers of, or resolved calls into. Their calls are the
    /// compiler's to find.
    found: HashMap<String, Vec<String>>,
    /// Namespaces and classes of project functions: never a library's.
    project_scopes: HashSet<String>,
    /// Names of the project's variables, parameters and fields: what is
    /// called by one of them is a function value, not a library function.
    slot_names: HashSet<String>,
}

impl LibraryNames {
    fn new(
        units: &[&TuFacts],
        build: &[BuildLibrary],
        functions: &[Function],
        slot_names: HashSet<String>,
    ) -> Self {
        let mut learned: HashMap<String, String> = HashMap::new();
        let mut all: BTreeSet<String> = build.iter().map(|l| l.name.clone()).collect();
        let mut missing: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut missing_here: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut found: HashMap<String, BTreeSet<String>> = HashMap::new();
        for unit in units {
            let mut seen = BTreeSet::new();
            for call in &unit.library_calls {
                all.insert(call.library.clone());
                seen.insert(call.library.clone());
                if let Some(scope) = &call.scope {
                    learned
                        .entry(scope.clone())
                        .or_insert_with(|| call.library.clone());
                }
            }
            let mut not_found = BTreeSet::new();
            for include in &unit.library_includes {
                all.insert(include.library.clone());
                if include.found {
                    seen.insert(include.library.clone());
                } else {
                    not_found.insert(include.library.clone());
                    missing_here
                        .entry(include.site.file.clone())
                        .or_default()
                        .insert(include.library.clone());
                }
            }
            for file in unit.files.iter().chain(&unit.included_files) {
                if !not_found.is_empty() {
                    missing
                        .entry(file.clone())
                        .or_default()
                        .extend(not_found.iter().cloned());
                }
                found
                    .entry(file.clone())
                    .or_default()
                    .extend(seen.iter().cloned());
            }
        }
        let listed = |map: HashMap<String, BTreeSet<String>>| -> HashMap<String, Vec<String>> {
            map.into_iter()
                .map(|(file, libraries)| (file, libraries.into_iter().collect()))
                .collect()
        };
        let mut project_scopes = HashSet::new();
        for function in functions {
            let mut segments = by_name::segments(&function.qualified);
            segments.pop();
            project_scopes.extend(segments);
        }
        LibraryNames {
            learned,
            all: all.into_iter().collect(),
            missing: listed(missing),
            missing_here: listed(missing_here),
            found: listed(found),
            project_scopes,
            slot_names,
        }
    }

    /// The library a namespace (or a class in no namespace) used in `file`
    /// belongs to: the one whose calls the compiler resolved under that
    /// name; else one named like it, of those whose headers were not found
    /// first; else the only library whose headers `file` includes and the
    /// compiler did not find.
    fn namespace(&self, namespace: &str, file: &str) -> Option<String> {
        if self.project_scopes.contains(namespace) {
            return None;
        }
        if namespace == "std" {
            return Some("std".to_string());
        }
        if let Some(library) = self.learned.get(namespace) {
            return Some(library.clone());
        }
        let missing = self.missing.get(file).map_or(&[][..], Vec::as_slice);
        extract::namespace_library(namespace, missing)
            .or_else(|| extract::namespace_library(namespace, &self.all))
            .or_else(|| match self.missing_here.get(file).map(Vec::as_slice) {
                Some([only]) => Some(only.clone()),
                _ => None,
            })
    }

    /// The library and library function of a call found by name that no
    /// project function matches, if it is written with a library's
    /// namespace, or is a plain name after a `using namespace` of exactly
    /// one library whose headers were not found. Where the compiler found
    /// the library, the calls it did not resolve are no calls of it
    /// (`cv::Size(…)` is the constructor of `cv::Size_`).
    fn call(
        &self,
        written: &by_name::Written,
        file: &str,
        scopes: &by_name::FileScopes,
        index: &by_name::Index,
    ) -> Option<(String, String)> {
        if written.member {
            return None;
        }
        let expand = |path: &[String]| -> Vec<String> {
            match scopes.aliases.iter().find(|(alias, _)| *alias == path[0]) {
                Some((_, target)) => target.iter().chain(&path[1..]).cloned().collect(),
                None => path.to_vec(),
            }
        };
        let (name, namespaces) = written.path.split_last()?;
        let (library, namespaces) = if namespaces.is_empty() {
            // Not a macro, a type, a project function or a function value.
            let plain = name.starts_with(|c: char| c.is_ascii_lowercase());
            if !plain || index.knows(name) || self.slot_names.contains(name) {
                return None;
            }
            let missing = self.missing.get(file)?;
            let mut candidates: Vec<(String, Vec<String>)> = Vec::new();
            for used in &scopes.used {
                let used = expand(used);
                if let Some(library) = self.namespace(&used[0], file)
                    && missing.contains(&library)
                    && !candidates.iter().any(|(l, _)| *l == library)
                {
                    candidates.push((library, used));
                }
            }
            let [(library, used)] = <[_; 1]>::try_from(candidates).ok()?;
            (library, used)
        } else {
            let namespaces = expand(namespaces);
            (self.namespace(&namespaces[0], file)?, namespaces)
        };
        let has = |map: &HashMap<String, Vec<String>>| {
            map.get(file)
                .is_some_and(|libraries| libraries.contains(&library))
        };
        if has(&self.found) && !has(&self.missing) {
            return None;
        }
        let function = match namespaces
            .iter()
            .rev()
            .find(|s| *s != "std" && !s.starts_with("__"))
        {
            Some(scope) => format!("{scope}::{name}"),
            None => name.clone(),
        };
        Some((library, function))
    }
}

// ----- modules ---------------------------------------------------------------

/// Maps files to module paths.
#[derive(Default)]
struct ModuleMap {
    /// Directories whose headers and sources live in parallel `include/`
    /// and `src/` trees, outermost first.
    splits: Vec<Split>,
    /// Files whose module the language decides (Rust).
    explicit: HashMap<String, String>,
}

/// A directory with parallel `include/` and `src/` trees: the root, or a
/// component such as `googletest/`.
struct Split {
    /// The directory, empty for the root.
    dir: String,
    /// The one folder all public headers sit in (`include/fmt/`) when the
    /// sources have no folder of that name: the sources belong to it too.
    namespace: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Tree {
    Include,
    Source,
}

const INCLUDE_DIRS: &[&str] = &["include", "inc"];
const SOURCE_DIRS: &[&str] = &["src", "source", "sources", "lib"];

impl ModuleMap {
    fn new<'a>(
        files: impl Iterator<Item = &'a String>,
        explicit: impl Iterator<Item = (String, String)>,
    ) -> Self {
        let explicit: HashMap<String, String> = explicit.collect();
        let files: Vec<&String> = files.filter(|f| !explicit.contains_key(*f)).collect();
        // Directories with an include-like and a source-like child.
        let mut with_include: BTreeSet<String> = BTreeSet::new();
        let mut with_source: BTreeSet<String> = BTreeSet::new();
        for file in &files {
            let parts: Vec<&str> = file.split('/').collect();
            for i in 0..parts.len().saturating_sub(1) {
                let dir = parts[..i].join("/");
                if INCLUDE_DIRS.contains(&parts[i]) {
                    with_include.insert(dir);
                } else if SOURCE_DIRS.contains(&parts[i]) {
                    with_source.insert(dir);
                }
            }
        }
        let mut dirs: Vec<String> = with_include.intersection(&with_source).cloned().collect();
        dirs.sort_by_key(|d| (depth(d), d.clone()));
        let mut map = ModuleMap {
            splits: dirs
                .into_iter()
                .map(|dir| Split {
                    dir,
                    namespace: None,
                })
                .collect(),
            explicit,
        };
        for i in 0..map.splits.len() {
            let namespace = map.namespace_of(i, &files);
            map.splits[i].namespace = namespace;
        }
        map
    }

    /// The folder every public header of a split sits in, if the split's
    /// sources do not have it.
    fn namespace_of(&self, split: usize, files: &[&String]) -> Option<String> {
        let mut folders: BTreeSet<&str> = BTreeSet::new();
        let mut sources: Vec<&str> = Vec::new();
        for file in files {
            match self.locate(file) {
                Some((s, Tree::Include, rest)) if s == split => {
                    folders.insert(rest.split_once('/').map_or("", |(top, _)| top));
                }
                Some((s, Tree::Source, rest)) if s == split => sources.push(rest),
                _ => {}
            }
        }
        let [folder] = folders.into_iter().collect::<Vec<_>>()[..] else {
            return None;
        };
        let in_sources = sources
            .iter()
            .any(|rest| rest.split_once('/').is_some_and(|(top, _)| top == folder));
        (!folder.is_empty() && !in_sources).then(|| folder.to_string())
    }

    /// The split a file is in, which of its trees, and the path inside it.
    fn locate<'f>(&self, file: &'f str) -> Option<(usize, Tree, &'f str)> {
        for (i, split) in self.splits.iter().enumerate() {
            let inner = if split.dir.is_empty() {
                file
            } else {
                match file
                    .strip_prefix(split.dir.as_str())
                    .and_then(|r| r.strip_prefix('/'))
                {
                    Some(inner) => inner,
                    None => continue,
                }
            };
            let Some((top, rest)) = inner.split_once('/') else {
                continue;
            };
            if INCLUDE_DIRS.contains(&top) {
                return Some((i, Tree::Include, rest));
            } else if SOURCE_DIRS.contains(&top) {
                return Some((i, Tree::Source, rest));
            }
        }
        None
    }

    /// Whether a declaration here can make a function public: in a split
    /// only headers under its `include/` tree can.
    fn is_public_location(&self, file: &str) -> bool {
        if self.explicit.contains_key(file) {
            return true;
        }
        !matches!(self.locate(file), Some((_, Tree::Source, _)))
    }

    fn module_of(&self, file: &str) -> String {
        if let Some(module) = self.explicit.get(file) {
            return module.clone();
        }
        let Some((split, tree, rest)) = self.locate(file) else {
            return directory(file).to_string();
        };
        let split = &self.splits[split];
        // A private `include/` folder inside a module belongs to the module.
        let mut parts: Vec<&str> = directory(rest)
            .split('/')
            .filter(|p| !p.is_empty() && !INCLUDE_DIRS.contains(p))
            .collect();
        if tree == Tree::Source
            && let Some(namespace) = &split.namespace
        {
            parts.insert(0, namespace);
        }
        if !split.dir.is_empty() {
            parts.insert(0, &split.dir);
        }
        parts.join("/")
    }

    fn modules<'a>(&self, files: impl Iterator<Item = &'a String>) -> Vec<Module> {
        let mut by_path: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for file in files {
            by_path
                .entry(self.module_of(file))
                .or_default()
                .insert(file.clone());
        }
        by_path
            .into_iter()
            .map(|(path, files)| Module {
                path,
                files: files.into_iter().collect(),
            })
            .collect()
    }
}

// ----- building --------------------------------------------------------------

#[derive(Default)]
struct Builder {
    module_map: ModuleMap,
    modules: Vec<Module>,
    functions: Vec<Function>,
    function_ids: HashMap<String, FunctionId>,
    /// Transitive overriders per virtual method.
    overrides: HashMap<FunctionId, Vec<FunctionId>>,
    calls: Vec<Call>,
    problem: Problem,
    nodes: Vec<String>,
    node_ids: HashMap<String, Node>,
    node_names: HashMap<String, (String, SlotKind, Option<Location>, Option<FunctionId>)>,
    declared_slots: HashSet<String>,
    flow_sites: HashMap<(Node, Node), Location>,
    seed_sites: HashMap<(Node, Value), Location>,
    sites: Vec<PendingSite>,
    /// Stable call-site slot key per (caller, site).
    site_keys: HashMap<(String, Loc), String>,
    /// Parameters whose contents flow back to the arguments.
    out_parameters: HashSet<String>,
    /// Per function: where its body starts and ends.
    bodies: Vec<Option<Span>>,
}

impl Builder {
    fn merge_functions(&mut self, units: &[&TuFacts]) {
        // A declaration read from the text where one translation unit
        // misread it may parse in another, with its headers found: the
        // parsed one stands.
        let parsed: HashSet<(&str, &str, u32)> = units
            .iter()
            .flat_map(|u| &u.functions)
            .filter(|f| !f.recovered)
            .map(|f| (f.qualified.as_str(), f.loc.file.as_str(), f.loc.line))
            .collect();
        let mut merged: BTreeMap<&str, Vec<&FnFact>> = BTreeMap::new();
        for unit in units {
            for fact in &unit.functions {
                if fact.recovered
                    && parsed.contains(&(
                        fact.qualified.as_str(),
                        fact.loc.file.as_str(),
                        fact.loc.line,
                    ))
                {
                    continue;
                }
                merged.entry(fact.key.as_str()).or_default().push(fact);
            }
        }
        let mut drafts: Vec<(String, Function, Option<String>, Option<Span>)> = Vec::new();
        for (key, facts) in &merged {
            let best = facts
                .iter()
                .copied()
                .max_by_key(|f| {
                    (
                        f.is_definition,
                        !f.in_interface,
                        std::cmp::Reverse(f.loc.clone()),
                    )
                })
                .expect("non-empty");
            let in_interface = facts
                .iter()
                .any(|f| f.in_interface && self.module_map.is_public_location(&f.loc.file));
            let external = facts.iter().any(|f| f.external_linkage);
            let detail = facts.iter().any(|f| f.in_detail_namespace);
            let access = facts
                .iter()
                .map(|f| f.access)
                .find(|a| *a != Access::None)
                .unwrap_or(Access::None);
            let public = in_interface
                && external
                && !detail
                && matches!(access, Access::Public | Access::None)
                && !matches!(best.kind, FnKind::Lambda | FnKind::StaticInit);
            let module_path = self.module_map.module_of(&best.loc.file);
            let module = self
                .modules
                .iter()
                .position(|m| m.path == module_path)
                .unwrap_or(0);
            let function = Function {
                key: key.to_string(),
                name: best.name.clone(),
                qualified: best.qualified.clone(),
                signature: best.signature.clone(),
                kind: function_kind(best.kind),
                module,
                location: location(&best.loc),
                visibility: if public {
                    Visibility::Public
                } else {
                    Visibility::Internal
                },
                is_virtual: facts.iter().any(|f| f.is_virtual),
                has_body: facts.iter().any(|f| f.is_definition),
                enclosing: None,
                overridden_by: Vec::new(),
            };
            let enclosing = facts.iter().find_map(|f| f.enclosing.clone());
            let body = best
                .body
                .clone()
                .or_else(|| facts.iter().find_map(|f| f.body.clone()));
            drafts.push((module_path, function, enclosing, body));
        }
        drafts.sort_by(|a, b| {
            (
                &a.0,
                &a.1.location.file,
                a.1.location.line,
                a.1.location.column,
                &a.1.key,
            )
                .cmp(&(
                    &b.0,
                    &b.1.location.file,
                    b.1.location.line,
                    b.1.location.column,
                    &b.1.key,
                ))
        });
        self.function_ids = drafts
            .iter()
            .enumerate()
            .map(|(i, d)| (d.1.key.clone(), i))
            .collect();
        let enclosing: Vec<Option<String>> = drafts.iter().map(|d| d.2.clone()).collect();
        self.bodies = drafts.iter().map(|d| d.3.clone()).collect();
        self.functions = drafts.into_iter().map(|d| d.1).collect();
        for (function, enclosing) in self.functions.iter_mut().zip(enclosing) {
            function.enclosing = enclosing.and_then(|k| self.function_ids.get(&k).copied());
        }
    }

    /// Calls written in function bodies that name a project function, for
    /// code the compilers did not resolve; see [`by_name`].
    /// Calls the compiler did not resolve, found in the source text: those
    /// to project functions, and those written with a library's namespace
    /// (`spdlog::info(…)`, or `imshow(…)` after `using namespace cv;`)
    /// where the compiler did not find the library's headers.
    fn calls_by_name(
        &self,
        root: &Path,
        units: &[&TuFacts],
        build: &[BuildLibrary],
    ) -> (Vec<Call>, Vec<NamedCall>) {
        let last = |qualified: &str| by_name::segments(qualified).pop().unwrap_or_default();
        // Names already called at a line (calls may start a few lines
        // before their name, as in `object\n.method()`).
        let mut covered: HashSet<(&str, u32, String)> = HashSet::new();
        for call in &self.calls {
            let name = last(&self.functions[call.callee].qualified);
            covered.insert((call.site.file.as_str(), call.site.line, name));
        }
        for site in &self.sites {
            let callee = site.text.split('(').next().unwrap_or_default();
            let name = callee
                .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next()
                .unwrap_or_default();
            covered.insert((site.site.file.as_str(), site.site.line, name.to_string()));
        }
        let mut library_names = HashSet::new();
        for unit in units {
            for call in &unit.library_calls {
                let name = last(&call.function);
                covered.insert((call.site.file.as_str(), call.site.line, name.clone()));
                library_names.insert(name);
            }
        }

        let callable: Vec<FunctionId> = (0..self.functions.len())
            .filter(|&id| {
                !matches!(
                    self.functions[id].kind,
                    FunctionKind::Lambda | FunctionKind::StaticInit | FunctionKind::Destructor
                )
            })
            .collect();
        let index = by_name::Index::new(
            callable
                .iter()
                .map(|&id| by_name::Candidate {
                    segments: by_name::segments(&self.functions[id].qualified),
                    method: self.functions[id].kind != FunctionKind::Free,
                })
                .collect(),
            library_names,
        );

        let mut by_file: BTreeMap<&str, Vec<(FunctionId, &Loc, &Loc)>> = BTreeMap::new();
        for (id, body) in self.bodies.iter().enumerate() {
            if let Some((start, end)) = body {
                by_file
                    .entry(start.file.as_str())
                    .or_default()
                    .push((id, start, end));
            }
        }
        let slot_names = self.node_names.values().map(|(name, ..)| name.clone());
        let library_names = LibraryNames::new(units, build, &self.functions, slot_names.collect());
        let mut found = Vec::new();
        let mut found_in_libraries = Vec::new();
        for (file, bodies) in by_file {
            let Ok(text) = std::fs::read_to_string(root.join(file)) else {
                continue;
            };
            let cpp = !file.ends_with(".rs");
            let code = by_name::code_only(&text);
            let file_scopes = by_name::file_scopes(&code);
            let line_starts: Vec<usize> = std::iter::once(0)
                .chain(
                    code.iter()
                        .enumerate()
                        .filter(|(_, b)| **b == b'\n')
                        .map(|(i, _)| i + 1),
                )
                .collect();
            let offset = |loc: &Loc| {
                let line = (loc.line as usize).clamp(1, line_starts.len());
                (line_starts[line - 1] + (loc.column as usize).saturating_sub(1)).min(code.len())
            };
            let spans: Vec<(FunctionId, usize, usize)> = bodies
                .iter()
                .map(|&(id, start, end)| (id, offset(start), offset(end)))
                .filter(|(_, a, b)| a < b)
                .collect();
            for &(caller, from, to) in &spans {
                let holes: Vec<(usize, usize)> = spans
                    .iter()
                    .filter(|&&(other, a, b)| other != caller && from <= a && b <= to)
                    .map(|&(_, a, b)| (a, b))
                    .collect();
                let mut scope_owner = caller;
                while self.functions[scope_owner].kind == FunctionKind::Lambda
                    && let Some(outer) = self.functions[scope_owner].enclosing
                {
                    scope_owner = outer;
                }
                let scope = by_name::segments(&self.functions[scope_owner].qualified);
                for written in by_name::calls_in(&code, from, to, &holes) {
                    let name = written.path.last().cloned().unwrap_or_default();
                    let lines = written.line.saturating_sub(3)..=written.line;
                    if lines
                        .clone()
                        .any(|line| covered.contains(&(file, line, name.clone())))
                    {
                        continue;
                    }
                    // Of equal matches, the ones nearest in the directory
                    // tree: two programs in one repository may share names.
                    let matches = index.resolve(&written, &scope, &file_scopes);
                    if matches.is_empty() && cpp {
                        if let Some((library, function)) =
                            library_names.call(&written, file, &file_scopes, &index)
                        {
                            found_in_libraries.push((
                                caller,
                                library,
                                function,
                                Location {
                                    file: file.to_string(),
                                    line: written.line,
                                    column: written.column,
                                },
                            ));
                        }
                        continue;
                    }
                    let nearness = |i: usize| {
                        let theirs = &self.functions[callable[i]].location.file;
                        file.split('/')
                            .zip(theirs.split('/'))
                            .take_while(|(a, b)| a == b)
                            .count()
                    };
                    let nearest = matches.iter().map(|&i| nearness(i)).max().unwrap_or(0);
                    for i in matches.into_iter().filter(|&i| nearness(i) == nearest) {
                        found.push(Call {
                            caller,
                            callee: callable[i],
                            kind: CallKind::ByName,
                            site: Location {
                                file: file.to_string(),
                                line: written.line,
                                column: written.column,
                            },
                            via: None,
                        });
                    }
                }
            }
        }
        (found, found_in_libraries)
    }

    fn collect_slot_names(&mut self, units: &[&TuFacts]) {
        for unit in units {
            for slot in &unit.slots {
                if self.node_names.contains_key(&slot.key) {
                    continue;
                }
                let kind = match slot.kind {
                    SlotKindFact::Global => SlotKind::Global,
                    SlotKindFact::Local => SlotKind::Local,
                    SlotKindFact::Parameter => SlotKind::Parameter,
                    SlotKindFact::Field => SlotKind::Field,
                };
                let owner = slot
                    .owner
                    .as_ref()
                    .and_then(|o| self.function_ids.get(o).copied());
                self.declared_slots.insert(slot.key.clone());
                self.node_names.insert(
                    slot.key.clone(),
                    (slot.name.clone(), kind, Some(location(&slot.loc)), owner),
                );
            }
        }
    }

    fn node(&mut self, key: &str) -> Node {
        if let Some(&id) = self.node_ids.get(key) {
            return id;
        }
        let id = self.nodes.len();
        self.nodes.push(key.to_string());
        self.node_ids.insert(key.to_string(), id);
        if !self.node_names.contains_key(key) {
            let named = self.synthetic_name(key);
            self.node_names.insert(key.to_string(), named);
        }
        id
    }

    /// Names for slots that have no declaration of their own.
    fn synthetic_name(
        &self,
        key: &str,
    ) -> (String, SlotKind, Option<Location>, Option<FunctionId>) {
        let function = |k: &str| self.function_ids.get(k).copied();
        if let Some(rest) = key.strip_prefix("R|") {
            let owner = function(rest);
            let name = owner.map_or_else(
                || rest.to_string(),
                |f| format!("return of {}", self.functions[f].qualified),
            );
            return (
                name,
                SlotKind::Return,
                owner.map(|f| self.functions[f].location.clone()),
                owner,
            );
        }
        if let Some(rest) = key.strip_prefix("P|")
            && let Some((function_key, index)) = rest.rsplit_once('|')
        {
            let owner = function(function_key);
            let name = owner.map_or_else(
                || format!("parameter {index}"),
                |f| format!("{}(#{index})", self.functions[f].name),
            );
            return (
                name,
                SlotKind::Parameter,
                owner.map(|f| self.functions[f].location.clone()),
                owner,
            );
        }
        (key.to_string(), SlotKind::Local, None, None)
    }

    fn function_value(&self, key: &str) -> Option<Value> {
        self.function_ids.get(key).copied()
    }

    fn flows(&mut self, unit: &TuFacts) {
        for flow in &unit.flows {
            match &flow.src {
                Val::Func(key) => {
                    let Some(value) = self.function_value(key) else {
                        continue;
                    };
                    let node = self.node(&flow.dst);
                    self.problem.seeds.push((node, value));
                    self.seed_sites
                        .entry((node, value))
                        .or_insert_with(|| location(&flow.site));
                }
                Val::Slot(key) => {
                    let from = self.node(key);
                    let to = self.node(&flow.dst);
                    self.problem.edges.push((from, to));
                    self.flow_sites
                        .entry((from, to))
                        .or_insert_with(|| location(&flow.site));
                }
            }
        }
    }

    /// Static flows from call arguments into a known callee's parameters.
    fn arguments_into(&mut self, callee: FunctionId, args: &[Vec<Val>], site: &Loc) {
        let callee_key = self.functions[callee].key.clone();
        for (index, values) in args.iter().enumerate() {
            let parameter_key = format!("P|{callee_key}|{index}");
            if values.is_empty() || !self.declared_slots.contains(&parameter_key) {
                continue;
            }
            let parameter = self.node(&parameter_key);
            for value in values {
                match value {
                    Val::Func(key) => {
                        if let Some(v) = self.function_value(key) {
                            self.problem.seeds.push((parameter, v));
                            self.seed_sites
                                .entry((parameter, v))
                                .or_insert_with(|| location(site));
                        }
                    }
                    Val::Slot(key) => {
                        let from = self.node(key);
                        self.problem.edges.push((from, parameter));
                        self.flow_sites
                            .entry((from, parameter))
                            .or_insert_with(|| location(site));
                        if self.out_parameters.contains(&parameter_key) {
                            self.problem.edges.push((parameter, from));
                            self.flow_sites
                                .entry((parameter, from))
                                .or_insert_with(|| location(site));
                        }
                    }
                }
            }
        }
    }

    fn call(&mut self, call: &CallFact) {
        let Some(caller) = self.function_ids.get(&call.caller).copied() else {
            return;
        };
        let site = location(&call.site);
        match &call.callee {
            Callee::Direct { key, dynamic } => {
                let Some(callee) = self.function_ids.get(key).copied() else {
                    return;
                };
                let overriders = if *dynamic {
                    self.overrides.get(&callee).cloned().unwrap_or_default()
                } else {
                    vec![]
                };
                let virtual_call = *dynamic && self.functions[callee].is_virtual;
                let kind = if virtual_call {
                    CallKind::Virtual
                } else {
                    CallKind::Direct
                };
                if !virtual_call || self.functions[callee].has_body || overriders.is_empty() {
                    self.calls.push(Call {
                        caller,
                        callee,
                        kind,
                        site: site.clone(),
                        via: None,
                    });
                }
                self.arguments_into(callee, &call.args, &call.site);
                for overrider in overriders.into_iter().filter(|_| virtual_call) {
                    self.calls.push(Call {
                        caller,
                        callee: overrider,
                        kind,
                        site: site.clone(),
                        via: None,
                    });
                    self.arguments_into(overrider, &call.args, &call.site);
                    let from = self.node(&format!("R|{}", self.functions[overrider].key));
                    let to = self.node(&format!("R|{key}"));
                    self.problem.edges.push((from, to));
                }
            }
            Callee::Candidates { keys } => {
                for key in keys {
                    let Some(callee) = self.function_ids.get(key).copied() else {
                        continue;
                    };
                    self.calls.push(Call {
                        caller,
                        callee,
                        kind: CallKind::Dependent,
                        site: site.clone(),
                        via: None,
                    });
                    self.arguments_into(callee, &call.args, &call.site);
                }
            }
            Callee::Indirect { through, kind } => {
                let site_key = self
                    .site_keys
                    .get(&(call.caller.clone(), call.site.clone()))
                    .cloned()
                    .unwrap_or_else(|| format!("S|{}", call.site.key()));
                let node = self.node(&site_key);
                let text = if call.text.is_empty() {
                    "indirect call".to_string()
                } else {
                    call.text.clone()
                };
                self.node_names.insert(
                    site_key,
                    (
                        text.clone(),
                        SlotKind::CallSite,
                        Some(site.clone()),
                        Some(caller),
                    ),
                );
                // Must match the key `extract` gives the call's result.
                let result_key = format!("X|{}", call.site.key());
                let result = self.node(&result_key);
                self.node_names.insert(
                    result_key,
                    (
                        format!("result of {text}"),
                        SlotKind::CallResult,
                        Some(site.clone()),
                        Some(caller),
                    ),
                );
                for value in through {
                    match value {
                        Val::Func(key) => {
                            if let Some(v) = self.function_value(key) {
                                self.problem.seeds.push((node, v));
                                self.seed_sites
                                    .entry((node, v))
                                    .or_insert_with(|| site.clone());
                            }
                        }
                        Val::Slot(key) => {
                            let from = self.node(key);
                            self.problem.edges.push((from, node));
                            self.flow_sites
                                .entry((from, node))
                                .or_insert_with(|| site.clone());
                        }
                    }
                }
                let arguments = call
                    .args
                    .iter()
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(|v| match v {
                                Val::Func(key) => self.function_value(key).map(Operand::Value),
                                Val::Slot(key) => Some(Operand::Node(self.node(key))),
                            })
                            .collect()
                    })
                    .collect();
                let dispatch = self.problem.dispatches.len();
                self.problem.dispatches.push(Dispatch {
                    trigger: node,
                    arguments,
                    result: Some(result),
                    expand: *kind == IndirectKind::MemberPointer,
                });
                self.sites.push(PendingSite {
                    caller,
                    node,
                    dispatch,
                    kind: call_kind(*kind),
                    site,
                    text,
                });
            }
        }
    }

    fn finish_problem(&mut self) {
        // Parameter and return nodes, so dispatches can reach any target.
        let keys: Vec<(FunctionId, String)> = self
            .functions
            .iter()
            .enumerate()
            .map(|(i, f)| (i, f.key.clone()))
            .collect();
        for (function, key) in keys {
            for index in 0..32 {
                let parameter_key = format!("P|{key}|{index}");
                if !self.declared_slots.contains(&parameter_key) {
                    break;
                }
                let node = self.node(&parameter_key);
                self.problem.parameters.insert((function, index), node);
            }
            if let Some(&node) = self.node_ids.get(&format!("R|{key}")) {
                self.problem.returns.insert(function, node);
            }
        }
        for (base, overriders) in &self.overrides {
            self.problem.expansions.insert(*base, overriders.clone());
        }
        self.problem.node_count = self.nodes.len();
    }
}

/// Keys for indirect call sites that survive edits elsewhere in the file:
/// caller, call text, and the ordinal among identical calls in that caller.
fn site_keys(units: &[&TuFacts]) -> HashMap<(String, Loc), String> {
    let mut groups: BTreeMap<(&str, &str), BTreeSet<&Loc>> = BTreeMap::new();
    for unit in units {
        for call in &unit.calls {
            if matches!(call.callee, Callee::Indirect { .. }) {
                groups
                    .entry((call.caller.as_str(), call.text.as_str()))
                    .or_default()
                    .insert(&call.site);
            }
        }
    }
    let mut keys = HashMap::new();
    for ((caller, text), sites) in groups {
        for (ordinal, site) in sites.into_iter().enumerate() {
            keys.insert(
                (caller.to_string(), site.clone()),
                format!("S|{caller}|{text}|{ordinal}"),
            );
        }
    }
    keys
}

/// Transitive overriders of each virtual method, by function id.
fn overriders(
    units: &[&TuFacts],
    ids: &HashMap<String, FunctionId>,
) -> HashMap<FunctionId, Vec<FunctionId>> {
    let mut direct: HashMap<FunctionId, BTreeSet<FunctionId>> = HashMap::new();
    for unit in units {
        for (overrider, base) in &unit.overrides {
            if let (Some(&o), Some(&b)) = (ids.get(overrider), ids.get(base)) {
                direct.entry(b).or_default().insert(o);
            }
        }
    }
    let mut result = HashMap::new();
    for &base in direct.keys() {
        let mut all = BTreeSet::new();
        let mut stack: Vec<FunctionId> = direct[&base].iter().copied().collect();
        while let Some(next) = stack.pop() {
            if all.insert(next) {
                stack.extend(direct.get(&next).into_iter().flatten().copied());
            }
        }
        result.insert(base, all.into_iter().collect());
    }
    result
}

fn location(loc: &Loc) -> Location {
    Location {
        file: loc.file.clone(),
        line: loc.line,
        column: loc.column,
    }
}

fn function_kind(kind: FnKind) -> FunctionKind {
    match kind {
        FnKind::Free => FunctionKind::Free,
        FnKind::Method => FunctionKind::Method,
        FnKind::StaticMethod => FunctionKind::StaticMethod,
        FnKind::Constructor => FunctionKind::Constructor,
        FnKind::Destructor => FunctionKind::Destructor,
        FnKind::Lambda => FunctionKind::Lambda,
        FnKind::StaticInit => FunctionKind::StaticInit,
    }
}

fn call_kind(kind: IndirectKind) -> CallKind {
    match kind {
        IndirectKind::FunctionPointer => CallKind::FunctionPointer,
        IndirectKind::MemberPointer => CallKind::MemberPointer,
        IndirectKind::Callable => CallKind::Callable,
    }
}

fn depth(dir: &str) -> usize {
    if dir.is_empty() {
        0
    } else {
        dir.matches('/').count() + 1
    }
}

fn directory(file: &str) -> &str {
    file.rsplit_once('/').map_or("", |(dir, _)| dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_paths_follow_directories() {
        let files = [
            "core/a.cpp".to_string(),
            "util/math/b.hpp".to_string(),
            "main.cpp".to_string(),
        ];
        let map = ModuleMap::new(files.iter(), std::iter::empty());
        assert_eq!(map.module_of("core/a.cpp"), "core");
        assert_eq!(map.module_of("util/math/b.hpp"), "util/math");
        assert_eq!(map.module_of("main.cpp"), "");
    }

    #[test]
    fn include_and_src_trees_merge() {
        let files = ["include/net/a.hpp".to_string(), "src/net/a.cpp".to_string()];
        let map = ModuleMap::new(files.iter(), std::iter::empty());
        assert_eq!(map.module_of("include/net/a.hpp"), "net");
        assert_eq!(map.module_of("src/net/a.cpp"), "net");
        // A module's private headers belong to the module and are not public.
        assert_eq!(map.module_of("src/net/include/detail.hpp"), "net");
        assert_eq!(map.module_of("src/util/math/include/sum.hpp"), "util/math");
        assert!(map.is_public_location("include/net/a.hpp"));
        assert!(!map.is_public_location("src/net/include/detail.hpp"));
    }

    #[test]
    fn a_library_folder_in_include_takes_the_flat_sources() {
        // fmt and spdlog: include/fmt/*.h with src/*.cc.
        let files = [
            "include/fmt/format.h".to_string(),
            "include/fmt/detail/x.h".to_string(),
            "src/format.cc".to_string(),
            "test/format-test.cc".to_string(),
        ];
        let map = ModuleMap::new(files.iter(), std::iter::empty());
        assert_eq!(map.module_of("include/fmt/format.h"), "fmt");
        assert_eq!(map.module_of("src/format.cc"), "fmt");
        assert_eq!(map.module_of("include/fmt/detail/x.h"), "fmt/detail");
        assert_eq!(map.module_of("test/format-test.cc"), "test");
        // SFML: the same folder on both sides stays as it is.
        let files = [
            "include/SFML/System/Clock.hpp".to_string(),
            "src/SFML/System/Clock.cpp".to_string(),
        ];
        let map = ModuleMap::new(files.iter(), std::iter::empty());
        assert_eq!(map.module_of("src/SFML/System/Clock.cpp"), "SFML/System");
        assert_eq!(
            map.module_of("include/SFML/System/Clock.hpp"),
            "SFML/System"
        );
    }

    #[test]
    fn components_can_have_their_own_include_and_src() {
        // googletest: googletest/{include/gtest,src} and googlemock likewise.
        let files = [
            "googletest/include/gtest/gtest.h".to_string(),
            "googletest/include/gtest/internal/port.h".to_string(),
            "googletest/src/gtest.cc".to_string(),
            "googlemock/include/gmock/gmock.h".to_string(),
            "googlemock/src/gmock.cc".to_string(),
            "googletest/test/gtest_unittest.cc".to_string(),
        ];
        let map = ModuleMap::new(files.iter(), std::iter::empty());
        assert_eq!(map.module_of("googletest/src/gtest.cc"), "googletest/gtest");
        assert_eq!(
            map.module_of("googletest/include/gtest/gtest.h"),
            "googletest/gtest"
        );
        assert_eq!(
            map.module_of("googletest/include/gtest/internal/port.h"),
            "googletest/gtest/internal"
        );
        assert_eq!(map.module_of("googlemock/src/gmock.cc"), "googlemock/gmock");
        assert_eq!(
            map.module_of("googletest/test/gtest_unittest.cc"),
            "googletest/test"
        );
        assert!(!map.is_public_location("googletest/src/gtest.cc"));
        assert!(map.is_public_location("googletest/include/gtest/gtest.h"));
    }
}
