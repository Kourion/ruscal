//! The analysis: turns a C++ and/or Rust project, or a Python project, into a
//! `model::Program`.
//!
//! Module group:
//! - `project`   finds C++ translation units (with their compiler arguments),
//!   the Cargo manifest and the Python sources, and says which languages a
//!   directory holds
//! - `cmake`     reads which libraries the CMake files find and link
//! - `pyproject` reads which libraries a Python project declares
//! - `extract`   parses one C++ translation unit with libclang into raw facts
//! - `shared`    decides which library headers to read once for many units
//! - `rust`      loads the Cargo workspace with rust-analyzer into raw facts
//! - `python`    parses the Python sources with tree-sitter into raw facts
//! - `facts`     the raw-fact vocabulary shared by the modules above/below
//! - `points_to` a generic solver for "which functions can reach which slot"
//! - `link`      merges all facts into a program around the solver
//! - `by_name`   finds calls by name in the source text, for code the
//!   compilers could not resolve
//! - `exclude`   leaves the functions named with `--exclude-function` out of
//!   the linked program
//!
//! This file only sequences them. It keeps the facts of every translation
//! unit (and of the Rust workspace), so after a file change only the affected
//! units are parsed again; linking and solving always run over the whole
//! program (they are cheap). C++ and Rust are analysed together; Python on
//! its own: where a directory holds both, someone chooses ([`choices`]).
//!
//! Entry points: [`analyze_once`] for one-shot use and [`spawn`] for the
//! long-running analysis thread fed by file-change batches.

mod by_name;
mod cmake;
mod exclude;
mod extract;
mod facts;
mod link;
mod points_to;
mod project;
mod pyproject;
mod python;
mod rust;
mod shared;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender};

use crate::model::{AnalysisEvent, Language, Program};
use crate::{error, info};
use extract::Extractor;
use facts::{BuildLibrary, TuFacts, TuSpec};

#[derive(Debug, Clone)]
pub struct Settings {
    pub root: PathBuf,
    /// Explicit `compile_commands.json`; found automatically when `None`.
    pub compile_commands: Option<PathBuf>,
    /// Extra arguments for every translation unit (e.g. `-DNDEBUG`).
    pub extra_args: Vec<String>,
    /// Directory names to skip when scanning for sources.
    pub exclude: Vec<String>,
    /// The languages to analyse; found in the project when empty.
    pub languages: Vec<Language>,
    /// How many C++ files to parse at once; one per core when 0.
    pub jobs: usize,
    /// Whether to read the library headers once for all C++ files, with
    /// their function bodies skipped ([`shared`]).
    pub shared_headers: bool,
    /// Functions to leave out of the program: short or qualified names, `*`
    /// for any run of characters.
    pub exclude_functions: Vec<String>,
}

impl Settings {
    /// How many threads parse at once: `jobs`, or one per core.
    fn threads(&self) -> usize {
        match self.jobs {
            0 => std::thread::available_parallelism().map_or(1, |n| n.get()),
            n => n,
        }
    }
}

/// Whether a changed file can affect the analysis.
pub fn is_relevant_file(path: &Path) -> bool {
    project::is_relevant(path)
}

/// The languages of the project in `settings.root`.
pub fn detect(settings: &Settings) -> Vec<Language> {
    let root = settings
        .root
        .canonicalize()
        .unwrap_or_else(|_| settings.root.clone());
    project::detect(&root, &settings.exclude)
}

/// The sets of languages that can be analysed together, of those found: one
/// set, or Python and the others to choose from.
pub fn choices(found: &[Language]) -> Vec<Vec<Language>> {
    project::choices(found)
}

/// Whether these languages can be analysed together.
pub fn check_languages(languages: &[Language]) -> Result<(), String> {
    if languages.contains(&Language::Python) && languages.len() > 1 {
        return Err(format!(
            "Python is analysed on its own, not together with {}",
            Language::list(
                &languages
                    .iter()
                    .copied()
                    .filter(|l| *l != Language::Python)
                    .collect::<Vec<_>>()
            )
        ));
    }
    Ok(())
}

/// The languages to analyse: the ones asked for, else the ones found when
/// there is nothing to choose.
fn resolve_languages(settings: &Settings) -> Result<Vec<Language>, String> {
    if !settings.languages.is_empty() {
        check_languages(&settings.languages)?;
        return Ok(sorted(&settings.languages));
    }
    let found = detect(settings);
    match choices(&found).as_slice() {
        [] => Ok(Vec::new()),
        [only] => Ok(only.clone()),
        [_, others] => Err(format!(
            "{} holds a {} project; choose one with --language python or --language {}",
            settings.root.display(),
            Language::list(&found),
            others
                .iter()
                .map(|l| if *l == Language::Cpp { "cpp" } else { "rust" })
                .collect::<Vec<_>>()
                .join(",")
        )),
        _ => unreachable!("Python or the others"),
    }
}

fn sorted(languages: &[Language]) -> Vec<Language> {
    let mut out = languages.to_vec();
    out.sort();
    out.dedup();
    out
}

/// Runs `body` with a C++ parser when C++ is among the languages.
fn with_languages<R>(
    languages: &[Language],
    body: impl FnOnce(Option<&mut Extractor<'_>>) -> R,
) -> R {
    if languages.is_empty() || languages.contains(&Language::Cpp) {
        extract::with_extractor(|extractor| body(Some(extractor)))
    } else {
        body(None)
    }
}

/// Analyses the project once. A project of Python and C++ or Rust needs the
/// languages chosen in `settings`.
pub fn analyze_once(settings: &Settings) -> Result<Program, String> {
    let languages = resolve_languages(settings)?;
    with_languages(&languages, |extractor| {
        let mut session = Session::new(settings.clone(), languages.clone());
        let program = session.refresh(extractor, None);
        // Freeing a loaded Rust workspace takes up to a second; the caller
        // need not wait for it.
        std::thread::spawn(move || drop(session));
        program
    })
}

/// Starts the analysis thread. It waits for the languages to analyse on
/// `languages` (sent right away when there is nothing to choose, else once
/// someone chose), analyses the project, then again for every batch of
/// changed files received on `changes`.
pub fn spawn(
    settings: Settings,
    languages: Receiver<Vec<Language>>,
    changes: Receiver<Vec<PathBuf>>,
    events: Sender<AnalysisEvent>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("analysis".into())
        .spawn(move || {
            let Ok(chosen) = languages.recv() else {
                return;
            };
            let chosen = match check_languages(&chosen) {
                Ok(()) => sorted(&chosen),
                Err(message) => {
                    publish(&events, Err(message));
                    return;
                }
            };
            if !chosen.is_empty() {
                info!("analysing {}", Language::list(&chosen));
            }
            // Changes made while waiting for the choice are in the first
            // analysis.
            while changes.try_recv().is_ok() {}
            with_languages(&chosen, |mut extractor| {
                let mut session = Session::new(settings, chosen.clone());
                let _ = events.send(AnalysisEvent::Started {
                    reason: "initial analysis".into(),
                });
                publish(&events, session.refresh(extractor.as_deref_mut(), None));
                while let Ok(batch) = changes.recv() {
                    let mut changed: BTreeSet<PathBuf> = batch.into_iter().collect();
                    while let Ok(more) = changes.try_recv() {
                        changed.extend(more);
                    }
                    let reason = describe_change(&changed);
                    info!("re-analysing: {reason}");
                    let _ = events.send(AnalysisEvent::Started { reason });
                    publish(
                        &events,
                        session.refresh(extractor.as_deref_mut(), Some(&changed)),
                    );
                }
            });
        })
        .expect("spawn analysis thread")
}

fn publish(events: &Sender<AnalysisEvent>, result: Result<Program, String>) {
    let event = match result {
        Ok(program) => AnalysisEvent::Finished(Arc::new(program)),
        Err(message) => {
            error!("{message}");
            AnalysisEvent::Failed(message)
        }
    };
    let _ = events.send(event);
}

fn describe_change(changed: &BTreeSet<PathBuf>) -> String {
    let names: Vec<String> = changed
        .iter()
        .take(3)
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    let more = changed.len().saturating_sub(names.len());
    if more > 0 {
        format!("{} and {more} more changed", names.join(", "))
    } else {
        format!("{} changed", names.join(", "))
    }
}

/// Analysis state that survives between runs: facts per translation unit,
/// and of the Rust workspace.
struct Session {
    settings: Settings,
    /// The languages analysed; every one found when empty.
    languages: Vec<Language>,
    cache: BTreeMap<PathBuf, (TuSpec, TuFacts)>,
    /// The loaded Rust workspace (if it loaded) and its latest facts.
    rust: Option<(Option<rust::Workspace>, TuFacts)>,
    /// The libraries the CMake files named when the cached facts were
    /// extracted; headers are named after them.
    libraries: Vec<BuildLibrary>,
    /// The parsed Python sources, and what the project declares.
    python: Option<(python::Workspace, pyproject::Declared)>,
    /// The library headers read once for many C++ units.
    shared: shared::Store,
    generation: u64,
    /// How many functions each `--exclude-function` pattern last matched.
    excluded: Vec<usize>,
}

impl Session {
    fn new(settings: Settings, languages: Vec<Language>) -> Self {
        Session {
            settings,
            languages,
            cache: BTreeMap::new(),
            rust: None,
            libraries: Vec::new(),
            python: None,
            shared: shared::Store::new(),
            generation: 0,
            excluded: Vec::new(),
        }
    }

    fn analyses(&self, language: Language) -> bool {
        self.languages.is_empty() || self.languages.contains(&language)
    }

    /// Re-analyses the project. With `changed == None` every unit is parsed;
    /// otherwise only units that are new, have new arguments, or saw one of
    /// the changed files. `extractor` parses C++; without one there is none.
    /// The functions `--exclude-function` names are left out.
    fn refresh(
        &mut self,
        extractor: Option<&mut Extractor<'_>>,
        changed: Option<&BTreeSet<PathBuf>>,
    ) -> Result<Program, String> {
        let mut program = if self.languages == [Language::Python] {
            self.refresh_python(changed)?
        } else {
            self.refresh_linked(extractor, changed)?
        };
        let patterns = &self.settings.exclude_functions;
        let matched = exclude::apply(&mut program, patterns);
        // Said once, and again when a change to the sources changes it.
        if matched == self.excluded {
            return Ok(program);
        }
        for (pattern, count) in patterns.iter().zip(&matched) {
            if *count == 0 {
                crate::warn!("--exclude-function {pattern:?} matches no function");
            } else {
                info!("left out {count} functions matching {pattern:?}");
            }
        }
        self.excluded = matched;
        Ok(program)
    }

    /// [`Session::refresh`] for C++ and Rust.
    fn refresh_linked(
        &mut self,
        extractor: Option<&mut Extractor<'_>>,
        changed: Option<&BTreeSet<PathBuf>>,
    ) -> Result<Program, String> {
        let started = Instant::now();
        let s = &self.settings;
        let mut project = project::discover(
            &s.root,
            s.compile_commands.as_deref(),
            &s.extra_args,
            &s.exclude,
        )?;
        if !self.analyses(Language::Cpp) {
            project.units.clear();
            project.libraries.clear();
        }
        if !self.analyses(Language::Rust) {
            project.cargo_manifest = None;
        }
        if let Some(reason) = &project.database_ignored
            && !project.units.is_empty()
        {
            crate::warn!("{reason}");
        }
        if project.units.is_empty() && project.cargo_manifest.is_none() {
            let wanted = match self.languages.as_slice() {
                [Language::Cpp] => "no C++ sources (.cpp, .cc, .cxx, .c++, .C)",
                [Language::Rust] => "no Cargo.toml",
                _ => {
                    "no C++ sources (.cpp, .cc, .cxx, .c++, .C), no Cargo.toml and no Python sources"
                }
            };
            return Err(format!(
                "{wanted} found under {}. \
                 Build directories (named build, out, target, node_modules, CMakeFiles or \
                 cmake-build-*, or holding CMakeCache.txt, build.ninja, compile_commands.json \
                 or pyvenv.cfg), hidden directories and --exclude directories \
                 are not searched",
                project.root.display()
            ));
        }
        let mut units = project.units.clone();
        let check = match &extractor {
            Some(extractor) => extractor.check(),
            None => Err("C++ is not analysed".to_string()),
        };
        if let Err(reason) = check
            && !units.is_empty()
        {
            if project.cargo_manifest.is_none() {
                return Err(reason);
            }
            crate::warn!("{reason}; analysing only the Rust part");
            units.clear();
        }
        let extractor = extractor.filter(|_| !units.is_empty());
        if let Some(db) = &project.database {
            info!("using compilation database {}", db.display());
        }
        if let Some(container) = &project.container {
            info!(
                "the compilation database was written in a dev container; reading {} as {}",
                container.workspace.display(),
                project.root.display()
            );
            let missing = match container.missing_includes.as_slice() {
                [] => None,
                [only] => Some(format!(
                    "the include directory {} exists only in the container",
                    only.display()
                )),
                [first, ..] => Some(format!(
                    "{} include directories exist only in the container, such as {}",
                    container.missing_includes.len(),
                    first.display()
                )),
            };
            if let Some(missing) = missing {
                crate::warn!(
                    "{missing}; headers there count as not found. \
                     Run ruscal inside the container to read them"
                );
            }
        }
        let changed_files: HashSet<String> = changed
            .into_iter()
            .flatten()
            .filter_map(|p| relative_to(&project.root, p))
            .collect();

        self.cache
            .retain(|file, _| units.iter().any(|u| &u.file == file));
        // Library names come from the build files: when those name other
        // libraries, every unit names its headers again.
        if self.libraries != project.libraries {
            self.cache.clear();
            self.libraries = project.libraries.clone();
        }
        let known: Vec<String> = project.libraries.iter().map(|l| l.name.clone()).collect();
        let mut parsed = 0;
        let stale: Vec<&TuSpec> = units
            .iter()
            .filter(|spec| match (self.cache.get(&spec.file), changed) {
                (None, _) | (_, None) => true,
                (Some((old_spec, facts)), Some(_)) => {
                    old_spec != *spec
                        || facts
                            .files
                            .iter()
                            .chain(&facts.included_files)
                            .any(|f| changed_files.contains(f))
                }
            })
            .collect();
        if let Some(extractor) = extractor
            && !stale.is_empty()
        {
            let jobs = s.threads();
            let headers = OnceLock::new();
            let project_headers = || {
                headers
                    .get_or_init(|| project::headers(&project.root, &s.exclude))
                    .as_slice()
            };
            let shared = if s.shared_headers {
                prepare_shared(
                    &mut self.shared,
                    extractor,
                    &project.root,
                    &units,
                    &stale,
                    project_headers(),
                    jobs,
                )
            } else {
                vec![None; stale.len()]
            };
            let work: Vec<(&TuSpec, Option<PathBuf>)> = stale.iter().copied().zip(shared).collect();
            let results = extractor.run_parallel(&work, jobs, |extractor, (spec, shared)| {
                extract_unit(
                    extractor,
                    &project.root,
                    spec,
                    &known,
                    shared.as_deref(),
                    &project_headers,
                )
            });
            for (spec, facts) in stale.into_iter().zip(results) {
                crate::debug!(
                    "{}: {} functions, {} calls, {} flows in {:.2}s",
                    spec.file.display(),
                    facts.functions.len(),
                    facts.calls.len(),
                    facts.flows.len(),
                    facts.parse_seconds
                );
                self.cache.insert(spec.file.clone(), (spec.clone(), facts));
                parsed += 1;
            }
        }

        let rust_stale = match (&self.rust, changed) {
            _ if project.cargo_manifest.is_none() => {
                self.rust = None;
                false
            }
            (None, _) | (_, None) => true,
            (Some((_, facts)), Some(_)) => facts.files.iter().any(|f| changed_files.contains(f)),
        };
        if rust_stale {
            let changed_paths: Vec<PathBuf> = changed.into_iter().flatten().cloned().collect();
            let mut workspace = match self.rust.take() {
                Some((Some(mut w), _)) if changed.is_some() => {
                    if w.update(&changed_paths) {
                        Ok(w)
                    } else {
                        drop(w);
                        rust::Workspace::load(&project.root, s.threads())
                    }
                }
                _ => rust::Workspace::load(&project.root, s.threads()),
            };
            let facts = match &mut workspace {
                Ok(w) => w.facts(),
                Err(message) => TuFacts {
                    files: vec!["Cargo.toml".to_string()],
                    diagnostics: vec![(None, message.clone())],
                    ..TuFacts::default()
                },
            };
            info!(
                "Rust workspace: {} files, {} functions, {} calls ({} unresolved), {} flows in {:.2}s",
                facts.files.len(),
                facts.functions.len(),
                facts.calls.len(),
                facts.unresolved_calls,
                facts.flows.len(),
                facts.parse_seconds
            );
            self.rust = Some((workspace.ok(), facts));
            parsed += 1;
        }

        self.generation += 1;
        let mut all_units: Vec<&TuFacts> = self.cache.values().map(|(_, facts)| facts).collect();
        all_units.extend(self.rust.as_ref().map(|(_, facts)| facts));
        let units = all_units;
        let linked = link::prepare(&project.root, &units, &project.libraries);
        let solution = points_to::solve(&linked.problem);
        let mut program = link::assemble(linked, &solution, &project.root, self.generation);
        program.languages = [
            (!self.cache.is_empty(), Language::Cpp),
            (self.rust.is_some(), Language::Rust),
        ]
        .into_iter()
        .filter_map(|(analysed, language)| analysed.then_some(language))
        .collect();
        info!(
            "generation {}: parsed {parsed}/{} units, {} modules, {} functions, {} calls ({} found by name only), {} indirect sites ({:.2}s)",
            program.generation,
            project.units.len(),
            program.modules.len(),
            program.functions.len(),
            program.calls.len(),
            program.stats.by_name_calls,
            program.indirect_sites.len(),
            started.elapsed().as_secs_f64()
        );
        Ok(program)
    }

    /// Re-analyses a Python project: the sources that changed are parsed
    /// again, the dependency files read again when one of them changed.
    fn refresh_python(&mut self, changed: Option<&BTreeSet<PathBuf>>) -> Result<Program, String> {
        let threads = self.settings.threads();
        let started = Instant::now();
        let root = self.settings.root.canonicalize().map_err(|e| {
            format!(
                "cannot open project root {}: {e}",
                self.settings.root.display()
            )
        })?;
        let files = project::python_files(&root, &self.settings.exclude);
        if files.is_empty() {
            return Err(format!(
                "no Python sources (.py) found under {}. Virtual environments (holding \
                 pyvenv.cfg), build directories, hidden directories and --exclude \
                 directories are not searched",
                root.display()
            ));
        }
        let manifest_changed = changed.is_none_or(|changed| {
            changed.iter().any(|p| {
                p.file_name().is_some_and(|n| {
                    project::PYTHON_DEPENDENCY_FILES.contains(&n.to_string_lossy().as_ref())
                })
            })
        });
        let (workspace, declared) = match &mut self.python {
            Some((workspace, declared)) if workspace.root() == root => {
                if manifest_changed {
                    *declared = pyproject::read(&root);
                }
                (workspace, declared)
            }
            python => {
                let declared = pyproject::read(&root);
                let workspace = python::Workspace::new(root.clone());
                let (w, d) = python.insert((workspace, declared));
                (w, d)
            }
        };
        let declared = &*declared;
        let parsed = workspace.refresh(&files, threads);
        let facts = workspace.facts(declared);
        info!(
            "Python: {} files ({parsed} parsed), {} functions, {} calls ({} unresolved), {} flows in {:.2}s",
            facts.files.len(),
            facts.functions.len(),
            facts.calls.len(),
            facts.unresolved_calls,
            facts.flows.len(),
            facts.parse_seconds
        );
        self.generation += 1;
        let linked = link::prepare(&root, &[&facts], &declared.libraries);
        let solution = points_to::solve(&linked.problem);
        let mut program = link::assemble(linked, &solution, &root, self.generation);
        program.languages = vec![Language::Python];
        info!(
            "generation {}: {} modules, {} functions, {} calls, {} indirect sites ({:.2}s)",
            program.generation,
            program.modules.len(),
            program.functions.len(),
            program.calls.len(),
            program.indirect_sites.len(),
            started.elapsed().as_secs_f64()
        );
        Ok(program)
    }
}

/// Headers named in "'x/y.hpp' file not found" diagnostics.
/// Parses one unit, then again with the project directories of the headers
/// clang did not find, a few rounds deep, since the headers found may
/// include more.
fn extract_unit<'h>(
    extractor: &mut Extractor<'_>,
    root: &Path,
    spec: &TuSpec,
    libraries: &[String],
    shared: Option<&Path>,
    project_headers: &dyn Fn() -> &'h [PathBuf],
) -> TuFacts {
    let mut facts = extractor.extract(root, spec, libraries, shared);
    let mut adjusted = spec.clone();
    for _ in 0..3 {
        let missing = missing_includes(&facts);
        if missing.is_empty() {
            break;
        }
        let headers = project_headers();
        let mut added = Vec::new();
        for include in missing {
            if let Some(dir) = project::include_dir_for(root, headers, &include, &spec.file) {
                let flag = format!("-I{}", dir.display());
                if !adjusted.args.contains(&flag) {
                    added.push(include);
                    adjusted.args.push(flag);
                }
            }
        }
        if added.is_empty() {
            break;
        }
        crate::debug!(
            "{}: found {} in the project; parsing again",
            spec.file.display(),
            added.join(", ")
        );
        facts = extractor.extract(root, &adjusted, libraries, shared);
    }
    facts
}

/// The shared header for each of the `stale` units, built where none fits
/// yet for a group of them.
fn prepare_shared(
    store: &mut shared::Store,
    extractor: &mut Extractor<'_>,
    root: &Path,
    units: &[TuSpec],
    stale: &[&TuSpec],
    project_headers: &[PathBuf],
    jobs: usize,
) -> Vec<Option<PathBuf>> {
    let groups = shared::groups(root, stale);
    let files: Vec<PathBuf> = units
        .iter()
        .map(|u| u.file.clone())
        .chain(project_headers.iter().map(|h| root.join(h)))
        .collect();
    let headers = shared::library_headers(&files, project_headers);
    if headers.is_empty() {
        return vec![None; stale.len()];
    }
    let jobs_to_build: Vec<shared::Job> = groups
        .iter()
        .filter(|g| g.units.len() >= shared::MIN_UNITS)
        .filter_map(|g| store.job(&g.args, &headers))
        .collect();
    if !jobs_to_build.is_empty() {
        let started = Instant::now();
        let built = extractor.run_parallel(&jobs_to_build, jobs, |extractor, job| {
            shared::build(job, &mut |source, args, output| {
                extractor.precompile(root, source, args, output)
            })
        });
        let kept: Vec<usize> = built.iter().flatten().map(Vec::len).collect();
        info!(
            "read {} library headers once for {} of {} argument sets in {:.2}s",
            kept.iter().max().copied().unwrap_or(0),
            kept.len(),
            jobs_to_build.len(),
            started.elapsed().as_secs_f64()
        );
        for (job, kept) in jobs_to_build.into_iter().zip(built) {
            store.finish(job, kept.is_some());
        }
    }
    let mut out = vec![None; stale.len()];
    for group in &groups {
        if let Some(pch) = store.get(&group.args) {
            for &unit in &group.units {
                out[unit] = Some(pch.to_path_buf());
            }
        }
    }
    out
}

fn missing_includes(facts: &TuFacts) -> Vec<String> {
    let mut out: Vec<String> = facts
        .diagnostics
        .iter()
        .filter(|(_, message)| message.ends_with("file not found"))
        .filter_map(|(_, message)| {
            let inner = message.strip_prefix('\'')?;
            Some(inner[..inner.find('\'')?].to_string())
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `path` relative to `root`, `/`-separated; works for deleted files too.
fn relative_to(root: &Path, path: &Path) -> Option<String> {
    let canonical = path.canonicalize().ok().or_else(|| {
        let parent = path.parent()?.canonicalize().ok()?;
        Some(parent.join(path.file_name()?))
    })?;
    let relative = canonical.strip_prefix(root).ok()?;
    Some(
        relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model;

    /// Targets of every indirect call site of the Rust sample, by call text.
    fn rust_sample() -> (Program, BTreeMap<String, BTreeSet<String>>) {
        let settings = Settings {
            root: Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/kiln"),
            compile_commands: None,
            extra_args: Vec::new(),
            exclude: Vec::new(),
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: Vec::new(),
        };
        let program = analyze_once(&settings).expect("the sample analyses");
        let mut sites = BTreeMap::new();
        for site in &program.indirect_sites {
            let targets = site
                .targets
                .iter()
                .map(|&t| program.functions[t].name.clone())
                .collect();
            sites.insert(site.text.clone(), targets);
        }
        (program, sites)
    }

    #[test]
    fn rust_function_values_reach_their_call_sites() {
        let (_, sites) = rust_sample();
        let expect = |text: &str, names: &[&str]| {
            let found = sites
                .get(text)
                .unwrap_or_else(|| panic!("no site {text}: {sites:?}"));
            for name in names {
                assert!(found.contains(*name), "{text} misses {name}: {found:?}");
            }
            assert_eq!(found.len(), names.len(), "{text}: {found:?}");
        };
        expect("handler(event)", &["λ", "report_done"]);
        expect("(step.action)(ctx)", &["steps::prepare", "steps::clean"]);
        expect("hook(\"start\")", &["jobs::audit", "builtin::announce"]);
        expect(
            "jobs::pick(\"clean\")(&mut ctx)",
            &["steps::prepare", "steps::clean"],
        );
        expect("f(x)", &["λ", "math::negate"]);
        expect("(self.attempt)()", &["λ"]);
        expect("next()", &["λ"]);
    }

    #[test]
    fn templates_keep_operators_and_call_local_functors() {
        // fmt and SFML: a callable struct in a template, and operators on
        // template parameters with a project operator in scope.
        let root =
            std::env::temp_dir().join(format!("ruscal-test-templates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).expect("writable");
        std::fs::write(
            root.join("src/t.cc"),
            r#"#include <iterator>
namespace n {
void sink(int) {}
struct Time { int v; };
Time operator*(Time a, int b) { return {a.v * b}; }
template <typename It, typename Out>
Out copy_bits(It begin, It end, Out output) {
    while (begin != end) *output++ = static_cast<char>(*begin++);
    return output;
}
template <typename Char>
const Char* parse(const Char* begin, const Char* end) {
    auto enter = [&](int s) { sink(s); };
    struct {
        int base;
        void operator()(int x) const { sink(base + x); }
    } presentation{1};
    for (; begin != end; ++begin) {
        Char c = Char(*begin);
        enter(c);
        presentation(2);
    }
    return begin;
}
}  // namespace n
int main() {
    char buf[4]{};
    n::copy_bits(buf, buf + 2, buf + 2);
    n::parse(buf, buf + 4);
}
"#,
        )
        .expect("writable");
        let settings = Settings {
            root: root.clone(),
            compile_commands: None,
            extra_args: vec!["-std=c++20".to_string()],
            exclude: Vec::new(),
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: Vec::new(),
        };
        let program = analyze_once(&settings).expect("the sample analyses");
        let _ = std::fs::remove_dir_all(&root);
        let sites: Vec<&str> = program
            .indirect_sites
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(sites, vec!["enter(c)"]);
        let name = |id: model::FunctionId| program.functions[id].qualified.as_str();
        let functor = "n::parse::presentation::operator()";
        assert!(
            program
                .calls
                .iter()
                .any(|c| name(c.caller) == "n::parse" && name(c.callee) == functor),
            "{:?}",
            program
                .functions
                .iter()
                .map(|f| &f.qualified)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn calls_survive_missing_include_paths_and_inactive_code() {
        // `#include "other.hpp"` from another module, with no -I for it,
        // and a call that only a build with FEATURE_X compiles.
        let root = std::env::temp_dir().join(format!("ruscal-test-by-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("app")).expect("writable");
        std::fs::create_dir_all(root.join("othermodule")).expect("writable");
        let write =
            |path: &str, text: &str| std::fs::write(root.join(path), text).expect("writable");
        write(
            "othermodule/other.hpp",
            "#pragma once\nnamespace software::othermodule {\nint somefunc();\nint guarded();\n}\n",
        );
        write(
            "othermodule/other.cpp",
            "#include \"other.hpp\"\nnamespace software::othermodule {\nint somefunc() { return 1; }\nint guarded() { return 2; }\n}\n",
        );
        write(
            "app/main.cpp",
            r#"#include "other.hpp"
namespace software::app {
int run(int argc) {
    if (argc > 1) {
        return software::othermodule::somefunc();
    }
#ifdef FEATURE_X
    software::othermodule::guarded();
#endif
    return 0;
}
}
"#,
        );
        let settings = Settings {
            root: root.canonicalize().expect("exists"),
            compile_commands: None,
            extra_args: Vec::new(),
            exclude: Vec::new(),
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: Vec::new(),
        };
        let program = analyze_once(&settings).expect("the sample analyses");
        let _ = std::fs::remove_dir_all(&root);
        let name = |id: model::FunctionId| program.functions[id].qualified.as_str();
        let calls: BTreeSet<(&str, model::CallKind)> = program
            .calls
            .iter()
            .filter(|c| name(c.caller) == "software::app::run")
            .map(|c| (name(c.callee), c.kind))
            .collect();
        let expected: BTreeSet<(&str, model::CallKind)> = [
            ("software::othermodule::somefunc", model::CallKind::Direct),
            ("software::othermodule::guarded", model::CallKind::ByName),
        ]
        .into_iter()
        .collect();
        assert_eq!(calls, expected);
        assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
    }

    /// Writes a project into a fresh temporary directory and analyses it.
    fn analyse_files(name: &str, files: &[(&str, &str)], extra_args: &[String]) -> Program {
        let root = std::env::temp_dir().join(format!("ruscal-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("writable");
            std::fs::write(path, text).expect("writable");
        }
        let root = root.canonicalize().expect("exists");
        let args = extra_args
            .iter()
            .map(|a| a.replace("{root}", &root.display().to_string()))
            .collect();
        let settings = Settings {
            root: root.clone(),
            compile_commands: None,
            extra_args: args,
            exclude: vec!["stub".to_string()],
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: Vec::new(),
        };
        let program = analyze_once(&settings).expect("the project analyses");
        let _ = std::fs::remove_dir_all(&root);
        program
    }

    /// Caller and callee of every call, by qualified name.
    fn call_pairs(program: &Program) -> BTreeSet<(String, String)> {
        let name = |id: model::FunctionId| program.functions[id].qualified.clone();
        program
            .calls
            .iter()
            .map(|c| (name(c.caller), name(c.callee)))
            .collect()
    }

    /// A logging module in the style of a spdlog wrapper: a singleton and
    /// `debug`, `info` and `error` templates taking spdlog's format string.
    const LOGGING_PROJECT: &[(&str, &str)] = &[
        (
            "CMakeLists.txt",
            "find_package(spdlog REQUIRED)\nadd_executable(app app/main.cpp core/engine.cpp logging/logging.cpp)\ntarget_link_libraries(app PRIVATE spdlog::spdlog)\n",
        ),
        (
            "logging/logging.hpp",
            r#"#pragma once
#include <memory>
#include <utility>
#include <spdlog/spdlog.h>
namespace krn::logging {
class Logger {
public:
    static Logger& instance();
    spdlog::logger& get();
private:
    Logger();
    std::shared_ptr<spdlog::logger> logger_;
};
void init(const char* pattern);
template <typename... Args>
void debug(spdlog::format_string_t<Args...> fmt, Args&&... args) {
    Logger::instance().get().debug(fmt, std::forward<Args>(args)...);
}
template <typename... Args>
void info(spdlog::format_string_t<Args...> fmt, Args&&... args) {
    Logger::instance().get().info(fmt, std::forward<Args>(args)...);
}
template <typename... Args>
void error(spdlog::format_string_t<Args...> fmt, Args&&... args) {
    Logger::instance().get().error(fmt, std::forward<Args>(args)...);
}
}  // namespace krn::logging
"#,
        ),
        (
            "logging/logging.cpp",
            r#"#include "logging/logging.hpp"
namespace krn::logging {
Logger& Logger::instance() {
    static Logger logger;
    return logger;
}
spdlog::logger& Logger::get() { return *logger_; }
Logger::Logger() : logger_(spdlog::stdout_color_mt("krn")) {}
void init(const char* pattern) { Logger::instance().get().set_pattern(pattern); }
}  // namespace krn::logging
"#,
        ),
        (
            "core/engine.hpp",
            r#"#pragma once
#include <string>
namespace krn::core {
class Engine {
public:
    void start(const std::string& name);
    int tick(int n);
private:
    void warm_up();
    int step(int n);
};
int count();
}  // namespace krn::core
"#,
        ),
        (
            "core/engine.cpp",
            r#"#include "core/engine.hpp"
#include "logging/logging.hpp"
namespace krn::core {
namespace {
int clamp(int n) {
    logging::debug("clamp {}", n);
    return n < 0 ? 0 : n;
}
}  // namespace
void Engine::start(const std::string& name) {
    krn::logging::info("starting {}", name);
    warm_up();
}
int Engine::tick(int n) {
    logging::info("tick {}", n);
    if (n > 100) {
        namespace log = krn::logging;
        log::error("too many ticks: {}", n);
    }
    return step(clamp(n));
}
void Engine::warm_up() { logging::debug("warm up"); }
int Engine::step(int n) {
    krn::logging::debug("step {}", n);
    return n + 1;
}
int count() {
    using namespace krn::logging;
    info("count");
    return 3;
}
}  // namespace krn::core
"#,
        ),
        (
            "app/main.cpp",
            r#"#include "core/engine.hpp"
#include "logging/logging.hpp"
int main() {
    krn::logging::init("%v");
    krn::logging::info("main");
    krn::core::Engine engine;
    engine.start("x");
    return engine.tick(krn::core::count());
}
"#,
        ),
        // A stand-in for spdlog, outside the project's modules.
        (
            "stub/spdlog/spdlog.h",
            r#"#pragma once
#include <memory>
#include <string_view>
namespace spdlog {
template <typename... Args>
using format_string_t = std::string_view;
class logger {
public:
    template <typename... Args> void debug(format_string_t<Args...>, Args&&...) {}
    template <typename... Args> void info(format_string_t<Args...>, Args&&...) {}
    template <typename... Args> void error(format_string_t<Args...>, Args&&...) {}
    void set_pattern(const char*) {}
};
inline std::shared_ptr<logger> stdout_color_mt(const char*) { return std::make_shared<logger>(); }
}  // namespace spdlog
"#,
        ),
    ];

    #[test]
    fn a_logging_wrapper_is_called_whether_its_library_is_found_or_not() {
        let found = analyse_files(
            "logging-found",
            LOGGING_PROJECT,
            &["-isystem{root}/stub".to_string()],
        );
        let missing = analyse_files("logging-missing", LOGGING_PROJECT, &[]);
        assert!(
            found.diagnostics.is_empty(),
            "the stand-in parses: {:?}",
            found.diagnostics
        );
        assert!(
            missing
                .diagnostics
                .iter()
                .any(|d| d.message.contains("spdlog/spdlog.h")),
            "{:?}",
            missing.diagnostics
        );
        let pairs = call_pairs(&found);
        assert_eq!(pairs, call_pairs(&missing));
        // The templates reach the singleton's logger: by name, through the
        // class whose static function returns it.
        for level in ["debug", "info", "error"] {
            assert!(
                pairs.contains(&(
                    format!("krn::logging::{level}"),
                    "krn::logging::Logger::get".to_string()
                )),
                "{pairs:?}"
            );
        }
        // The call in the constructor's member initialiser names spdlog
        // whether its headers are found or not: then clang drops the
        // initialiser, and the call is read from the text by its namespace.
        for program in [&found, &missing] {
            assert!(
                library_uses(program).contains(&(
                    "krn::logging::Logger::Logger".to_string(),
                    "spdlog".to_string(),
                    "spdlog::stdout_color_mt".to_string()
                )),
                "{:?}",
                library_uses(program)
            );
        }
        // A call into spdlog that waits for the template's arguments still
        // names its library.
        let spdlog = found.libraries.iter().position(|l| l.name == "spdlog");
        assert!(
            found.library_calls.iter().any(|c| Some(c.library) == spdlog
                && found.functions[c.caller].qualified == "krn::logging::info"),
            "{:?}",
            found.library_calls
        );
        // Every public function of core logs at info, every internal one at
        // debug, whichever way the calls were found.
        for program in [&found, &missing] {
            let core = program.module_by_path("core").expect("core");
            for f in program.functions.iter().filter(|f| f.module == core) {
                let level = match f.visibility {
                    model::Visibility::Public => "krn::logging::info",
                    model::Visibility::Internal => "krn::logging::debug",
                };
                assert!(
                    pairs.contains(&(f.qualified.clone(), level.to_string())),
                    "{} misses {level}: {pairs:?}",
                    f.qualified
                );
            }
            assert!(
                pairs.contains(&(
                    "krn::core::Engine::tick".into(),
                    "krn::logging::error".into()
                )),
                "{pairs:?}"
            );
            assert!(
                program.indirect_sites.is_empty(),
                "{:?}",
                program.indirect_sites
            );
        }
        // With spdlog the compiler resolves the calls. Without it, the
        // templates read as variables: they are read from the text, and
        // the calls to them are found by name. Everything else resolves.
        let kinds = |program: &Program, callee: &str| -> BTreeSet<model::CallKind> {
            program
                .calls
                .iter()
                .filter(|c| program.functions[c.callee].qualified == callee)
                .map(|c| c.kind)
                .collect()
        };
        assert_eq!(
            kinds(&found, "krn::logging::info"),
            BTreeSet::from([model::CallKind::Direct])
        );
        assert_eq!(
            kinds(&missing, "krn::logging::info"),
            BTreeSet::from([model::CallKind::ByName])
        );
        assert_eq!(
            kinds(&missing, "krn::core::Engine::start"),
            BTreeSet::from([model::CallKind::Direct]),
            "a missing header does not stop the rest from resolving"
        );
    }

    /// (caller, library, library function) of every library call.
    fn library_uses(program: &Program) -> BTreeSet<(String, String, String)> {
        program
            .library_calls
            .iter()
            .map(|c| {
                (
                    program.functions[c.caller].qualified.clone(),
                    program.libraries[c.library].name.clone(),
                    c.function.clone(),
                )
            })
            .collect()
    }

    #[test]
    fn calls_written_with_a_library_namespace_count_without_its_headers() {
        let program = analyse_files(
            "namespace-calls",
            &[
                (
                    "CMakeLists.txt",
                    "find_package(OpenCV CONFIG REQUIRED)\nfind_package(spdlog REQUIRED)\nadd_executable(app main.cpp view.cpp util.cpp)\ntarget_link_libraries(app PRIVATE opencv_core opencv_highgui spdlog::spdlog)\n",
                ),
                (
                    "main.cpp",
                    "#include <opencv2/imgcodecs.hpp>\n#include <spdlog/spdlog.h>\nnamespace sl = spdlog;\nnamespace app { int run(); }\nint main(int argc, char** argv) {\n    cv::Mat image = cv::imread(argv[1]);\n    spdlog::info(\"read {}\", argv[1]);\n    sl::warn(\"twice\");\n    return app::run();\n}\n",
                ),
                (
                    "view.cpp",
                    "#include <opencv2/highgui.hpp>\nusing namespace cv;\nnamespace app {\nvoid show(const Mat& image, int delay) {\n    imshow(\"app\", image);\n    waitKey(delay);\n    auto done = [] {};\n    done();\n}\nint run() {\n    show(Mat(), 0);\n    return 0;\n}\n}\n",
                ),
                (
                    "util.cpp",
                    "namespace util {\nint twice(int x) { return mystery::scale(x, 2); }\n}\n",
                ),
            ],
            &[],
        );
        let uses = library_uses(&program);
        let expected: BTreeSet<(String, String, String)> = [
            ("main", "OpenCV", "cv::imread"),
            ("main", "spdlog", "spdlog::info"),
            ("main", "spdlog", "spdlog::warn"),
            ("app::show", "OpenCV", "cv::imshow"),
            ("app::show", "OpenCV", "cv::waitKey"),
        ]
        .into_iter()
        .map(|(c, l, f)| (c.to_string(), l.to_string(), f.to_string()))
        .collect();
        assert_eq!(uses, expected);
        let opencv = program
            .libraries
            .iter()
            .find(|l| l.name == "OpenCV")
            .expect("OpenCV is listed");
        assert_eq!(opencv.linked_as, vec!["opencv_core", "opencv_highgui"]);
        assert!(call_pairs(&program).contains(&("app::run".to_string(), "app::show".to_string())));
    }

    #[test]
    fn vendored_libraries_and_their_function_values_are_libraries() {
        // `vcpkg install` in manifest mode puts the libraries into the
        // project: they are found there, and stay libraries.
        let program = analyse_files(
            "vendored",
            &[
                (
                    "CMakeLists.txt",
                    "find_package(imgkit CONFIG REQUIRED)\nadd_executable(app main.cpp)\ntarget_link_libraries(app PRIVATE imgkit::imgkit)\n",
                ),
                (
                    "vcpkg_installed/x64-linux/include/imgkit/filters.hpp",
                    "#pragma once\nnamespace imgkit {\nvoid blur(int);\nvoid sharpen(int);\nint apply(void (*)(int), int);\ninline int level() { return 3; }\n}\n",
                ),
                (
                    "vcpkg_installed/x64-linux/share/imgkit/imgkitConfig.cmake",
                    "add_library(imgkit::imgkit SHARED IMPORTED)\ntarget_link_libraries(imgkit::imgkit INTERFACE internal_dep)\n",
                ),
                (
                    "main.cpp",
                    "#include <imgkit/filters.hpp>\nusing Filter = void (*)(int);\nstatic const Filter table[] = {imgkit::blur, &imgkit::sharpen};\nint main() {\n    Filter chosen = table[0];\n    chosen(1);\n    return imgkit::apply(imgkit::sharpen, imgkit::level());\n}\n",
                ),
            ],
            &[],
        );
        assert!(
            program.diagnostics.is_empty(),
            "the headers are found: {:?}",
            program.diagnostics
        );
        let modules: Vec<&str> = program.modules.iter().map(|m| m.path.as_str()).collect();
        assert!(
            !modules.iter().any(|m| m.contains("vcpkg_installed")),
            "{modules:?}"
        );
        assert!(
            !program
                .functions
                .iter()
                .any(|f| f.qualified.starts_with("imgkit::")),
            "imgkit's functions are no project functions"
        );
        let names: Vec<&str> = program.libraries.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["imgkit"],
            "nothing from the vendored cmake files"
        );
        let uses: BTreeSet<(String, String)> = library_uses(&program)
            .into_iter()
            .map(|(caller, _, function)| {
                let caller = if caller.starts_with("[static init]") {
                    "[static init]".to_string()
                } else {
                    caller
                };
                (caller, function)
            })
            .collect();
        let expected: BTreeSet<(String, String)> = [
            ("[static init]", "imgkit::blur"),
            ("[static init]", "imgkit::sharpen"),
            ("main", "imgkit::apply"),
            ("main", "imgkit::level"),
            ("main", "imgkit::sharpen"),
        ]
        .into_iter()
        .map(|(c, f)| (c.to_string(), f.to_string()))
        .collect();
        assert_eq!(uses, expected);
    }

    #[test]
    fn member_calls_in_templates_reach_every_overload() {
        let program = analyse_files(
            "template-members",
            &[
                (
                    "store/store.hpp",
                    r#"#pragma once
#include <vector>
namespace krn::store {
class Store {
public:
    void put(int x);
    void put(double x);
    template <typename T>
    void add(T value) {
        put(value);
        this->put(value);
        items_.push_back(value);
    }
private:
    std::vector<double> items_;
};
template <typename T>
void fill(Store& store, T value) {
    store.put(value);
}
}  // namespace krn::store
"#,
                ),
                (
                    "store/store.cpp",
                    "#include \"store/store.hpp\"\nnamespace krn::store {\nvoid Store::put(int x) { items_.push_back(x); }\nvoid Store::put(double x) { items_.push_back(x); }\n}\n",
                ),
                (
                    "app/main.cpp",
                    "#include \"store/store.hpp\"\nint main() {\n    krn::store::Store s;\n    s.add(1);\n    krn::store::fill(s, 2.0);\n}\n",
                ),
            ],
            &[],
        );
        // `obj.put(value)` with `value` of a template type: either overload,
        // as clang leaves it to the instantiation.
        let calls = |caller: &str| -> BTreeSet<(String, model::CallKind)> {
            program
                .calls
                .iter()
                .filter(|c| program.functions[c.caller].qualified == caller)
                .map(|c| (program.functions[c.callee].signature.clone(), c.kind))
                .collect()
        };
        let both = BTreeSet::from([
            ("put(int)".to_string(), model::CallKind::Dependent),
            ("put(double)".to_string(), model::CallKind::Dependent),
        ]);
        assert_eq!(calls("krn::store::Store::add"), both);
        assert_eq!(calls("krn::store::fill"), both);
    }

    #[test]
    fn functions_with_unknown_parameter_types_keep_their_calls() {
        let program = analyse_files(
            "misread",
            &[
                (
                    "lib/api.hpp",
                    r#"#pragma once
#include <fmt/format.h>
#include <nlohmann/json.hpp>
namespace krn::lib {
void plain(ns::tmpl<1> x);
void pair(ns::tmpl<int, ns::U> x) { plain(x); }
template <class T> void typed(ns::tmpl<T> x) { plain(x); }
template <class... A> int counted(fmt::format_string<A...> f, A&&... a) { return 0; }
int known(const nlohmann::json& j);
struct Box {
    void open(nlohmann::json cfg);
    template <typename... A>
    static void say(fmt::format_string<A...> f, A&&... a) { known(1); }
};
}  // namespace krn::lib
"#,
                ),
                (
                    "lib/api.cpp",
                    r#"#include "lib/api.hpp"
namespace krn::lib {
void plain(ns::tmpl<1> x) {}
int known(const nlohmann::json& j) { return counted("{}", 1); }
void Box::open(nlohmann::json cfg) {}
}  // namespace krn::lib
"#,
                ),
                (
                    "app/main.cpp",
                    r#"#include "lib/api.hpp"
namespace lib = krn::lib;
int main() {
    nlohmann::json cfg;
    krn::lib::Box box;
    box.open(cfg);
    lib::pair(cfg);
    krn::lib::typed(cfg);
    krn::lib::Box::say("x {}", 1);
    return lib::known(cfg);
}
"#,
                ),
            ],
            &[],
        );
        let pairs = call_pairs(&program);
        let expected = [
            ("main", "krn::lib::Box::open"),
            ("main", "krn::lib::pair"),
            ("main", "krn::lib::typed"),
            ("main", "krn::lib::Box::say"),
            ("main", "krn::lib::known"),
            ("krn::lib::pair", "krn::lib::plain"),
            ("krn::lib::typed", "krn::lib::plain"),
            ("krn::lib::Box::say", "krn::lib::known"),
            ("krn::lib::known", "krn::lib::counted"),
        ];
        for (caller, callee) in expected {
            assert!(
                pairs.contains(&(caller.to_string(), callee.to_string())),
                "{caller} -> {callee} missing: {pairs:?}"
            );
        }
        // Declaration and definition of a function read from the text are
        // one function.
        let plain = program
            .functions
            .iter()
            .filter(|f| f.qualified == "krn::lib::plain")
            .count();
        assert_eq!(plain, 1);
        assert!(
            program.indirect_sites.is_empty(),
            "{:?}",
            program.indirect_sites
        );
    }

    #[test]
    fn project_headers_included_as_system_headers_keep_every_call() {
        // googletest and CMake's imported targets put project headers on
        // `-isystem`: clang then counts their functions as a library's.
        let program = analyse_files(
            "isystem",
            &[
                (
                    "util/text.hpp",
                    "#pragma once\nnamespace util {\ninline int join(int a) { return a; }\ninline int join(int a, int b) { return a + b; }\n}\n",
                ),
                (
                    "util/text.cpp",
                    "#include \"text.hpp\"\nnamespace util { int used() { return join(1); } }\n",
                ),
                (
                    "app/main.cpp",
                    "#include <text.hpp>\nint main() {\n    int a = util::join(1);\n    int b = util::join(1, 2);\n    return util::join(a, b) + util::join(b);\n}\n",
                ),
            ],
            &["-isystem{root}/util".to_string()],
        );
        let sites: BTreeSet<(String, u32)> = program
            .calls
            .iter()
            .filter(|c| program.functions[c.caller].qualified == "main")
            .map(|c| (program.functions[c.callee].signature.clone(), c.site.line))
            .collect();
        let expected: BTreeSet<(String, u32)> = [
            ("join(int)", 3),
            ("join(int, int)", 4),
            ("join(int, int)", 5),
            ("join(int)", 5),
        ]
        .into_iter()
        .map(|(s, l)| (s.to_string(), l))
        .collect();
        assert_eq!(sites, expected);
    }

    #[test]
    fn cpp_function_values_reach_their_call_sites() {
        let settings = Settings {
            root: Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/hearth"),
            compile_commands: None,
            extra_args: Vec::new(),
            exclude: Vec::new(),
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: Vec::new(),
        };
        let program = analyze_once(&settings).expect("the C++ sample analyses");
        let sites: BTreeMap<&str, BTreeSet<&str>> = program
            .indirect_sites
            .iter()
            .map(|site| {
                let targets = site
                    .targets
                    .iter()
                    .map(|&t| program.functions[t].qualified.as_str())
                    .collect();
                (site.text.as_str(), targets)
            })
            .collect();
        let expected: &[(&str, &[&str])] = &[
            (
                "step(*this)",
                &[
                    "krn::app::Controller::step_load_devices",
                    "krn::app::Controller::step_install_rules",
                    "krn::app::Controller::step_wire_events",
                ],
            ),
            (
                "handler(event)",
                &[
                    "λ@controller.cpp:103",
                    "λ@controller.cpp:104",
                    "λ@controller.cpp:105",
                ],
            ),
            (
                "task.run(task.context)",
                &["λ@controller.cpp:109", "krn::app::Controller::on_tick"],
            ),
            (
                "factory(name)",
                &["krn::devices::make_lamp", "krn::devices::make_thermostat"],
            ),
            (
                "sensor_()",
                &["λ@controller.cpp:81", "krn::devices::default_sensor"],
            ),
            (
                "t->on_message(message.c_str(),t->user)",
                &["krn::app::Controller::on_message"],
            ),
            (
                "rule.when(reading)",
                &[
                    "krn::rules::too_cold",
                    "krn::rules::too_hot",
                    "krn::rules::always",
                ],
            ),
            (
                "resolve_(rule.device,user_)",
                &["krn::app::Controller::resolve_device"],
            ),
            (
                "(device->*rule.then)()",
                &[
                    "krn::devices::Lamp::turn_on",
                    "krn::devices::Lamp::turn_off",
                    "krn::devices::Thermostat::turn_on",
                    "krn::devices::Thermostat::turn_off",
                ],
            ),
            ("f(a)", &["λ@thermostat.cpp:32"]),
            ("f(b)", &["λ@thermostat.cpp:32"]),
            ("f(a+i*h)", &["λ@thermostat.cpp:32"]),
            ("std::invoke(f,i)", &["λ@controller.cpp:169"]),
        ];
        assert_eq!(sites.len(), expected.len(), "{sites:?}");
        for (text, targets) in expected {
            let found = sites
                .get(text)
                .unwrap_or_else(|| panic!("no site {text}: {sites:?}"));
            let wanted: BTreeSet<&str> = targets.iter().copied().collect();
            assert_eq!(found, &wanted, "{text}");
        }
    }

    #[test]
    fn rust_dispatch_and_modules() {
        let (program, _) = rust_sample();
        let calls = |caller: &str, kind: model::CallKind| -> BTreeSet<String> {
            program
                .calls
                .iter()
                .filter(|c| program.functions[c.caller].name == caller && c.kind == kind)
                .map(|c| program.functions[c.callee].name.clone())
                .collect()
        };
        let virtual_calls = calls("main", model::CallKind::Virtual);
        for name in ["Compile::run", "Test::run", "Package::run"] {
            assert!(virtual_calls.contains(name), "{virtual_calls:?}");
        }
        let generic = calls("jobs::run_all", model::CallKind::Dependent);
        for name in ["Compile::run", "Package::describe", "Job::describe"] {
            assert!(generic.contains(name), "{generic:?}");
        }
        let modules: Vec<&str> = program.modules.iter().map(|m| m.path.as_str()).collect();
        assert!(
            modules.contains(&"jobs/builtin") && modules.contains(&"util/math"),
            "{modules:?}"
        );
        assert!(
            !program
                .functions
                .iter()
                .any(|f| f.name.contains("compiles")),
            "#[cfg(test)] code is left out"
        );
        let logging = calls("main", model::CallKind::Direct);
        assert!(
            logging.contains("log::write"),
            "calls inside macros count: {logging:?}"
        );
    }

    fn python_sample() -> Program {
        let settings = Settings {
            root: Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/pantry"),
            compile_commands: None,
            extra_args: Vec::new(),
            exclude: Vec::new(),
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: Vec::new(),
        };
        analyze_once(&settings).expect("the Python sample analyses")
    }

    fn function<'p>(program: &'p Program, qualified: &str) -> &'p model::Function {
        program
            .functions
            .iter()
            .find(|f| f.qualified == qualified)
            .unwrap_or_else(|| panic!("no function {qualified}"))
    }

    /// Callees of a function, with the kind of call, by qualified name.
    fn callees(program: &Program, caller: &str) -> BTreeSet<(String, model::CallKind)> {
        program
            .calls
            .iter()
            .filter(|c| program.functions[c.caller].qualified == caller)
            .map(|c| (program.functions[c.callee].qualified.clone(), c.kind))
            .collect()
    }

    #[test]
    fn python_packages_are_modules_and_their_init_decides_what_is_public() {
        let program = python_sample();
        assert_eq!(program.languages, vec![Language::Python]);
        let modules: Vec<&str> = program.modules.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(modules, vec!["", "pantry", "pantry/kitchen", "pantry/sync"]);
        let public = |name: &str| function(&program, name).visibility == model::Visibility::Public;
        // `pantry/__init__.py` has an `__all__`: what it lists.
        assert!(public("pantry.core.Pantry.cook"));
        assert!(public("pantry.core.stock"));
        assert!(!public("pantry.core.restock"), "imported, not in __all__");
        assert!(!public("pantry.core._helper"));
        // `pantry/kitchen/__init__.py` has none: the public names of its
        // submodules.
        assert!(public("pantry.kitchen.recipes.boil"));
        assert!(public("pantry.kitchen.stove.Stove.heat"));
        assert!(public("pantry.kitchen.timer.Timer.__init__"));
        assert!(!public("pantry.kitchen.recipes._season"));
        // `pantry/sync/__init__.py` lists `fetch` only.
        assert!(public("pantry.sync.remote.fetch"));
        assert!(!public("pantry.sync.remote.parse"));
        assert!(!public("pantry.sync._cache.lookup"));
        // Outside packages everything is public.
        assert!(public("main.main"));
        assert_eq!(
            program.modules[function(&program, "main.main").module].path,
            ""
        );
        // An abstract method has no body of its own.
        assert!(!function(&program, "pantry.kitchen.stove.Appliance.heat").has_body);
    }

    #[test]
    fn python_calls_follow_classes_and_function_values() {
        use model::CallKind::{Dependent, Direct, Virtual};
        let program = python_sample();
        let cook = callees(&program, "pantry.core.Pantry.cook");
        for expected in [
            ("pantry.kitchen.stove.Stove.heat", Virtual),
            ("pantry.kitchen.stove.Oven.heat", Virtual),
            ("pantry.kitchen.recipes.run", Direct),
        ] {
            assert!(
                cook.contains(&(expected.0.to_string(), expected.1)),
                "{expected:?} in {cook:?}"
            );
        }
        assert!(
            callees(&program, "pantry.kitchen.stove.Stove.__init__").contains(&(
                "pantry.kitchen.stove.Appliance.__init__".to_string(),
                Direct
            ))
        );
        assert!(
            callees(&program, "main.main")
                .contains(&("pantry.core.Pantry.__init__".to_string(), Direct))
        );
        // `thing` could be anything: every method of that name.
        assert_eq!(
            callees(&program, "pantry.kitchen.stove.warm"),
            [("pantry.kitchen.stove.Oven.preheat".to_string(), Dependent)].into()
        );
        // Reading a property calls it.
        assert!(
            callees(&program, "pantry.core._helper")
                .contains(&("pantry.core.Pantry.size".to_string(), Direct))
        );
        let mut sites = BTreeMap::new();
        for site in &program.indirect_sites {
            let targets: BTreeSet<String> = site
                .targets
                .iter()
                .map(|&t| program.functions[t].name.clone())
                .collect();
            sites.insert(site.text.clone(), targets);
        }
        let expect = |text: &str, names: &[&str]| {
            let found = sites
                .get(text)
                .unwrap_or_else(|| panic!("no site {text}: {sites:?}"));
            let names: BTreeSet<String> = names.iter().map(|n| n.to_string()).collect();
            assert_eq!(found, &names, "{text}");
        };
        expect("STEPS[name](pot)", &["recipes.boil", "recipes.bake"]);
        expect("self.on_done(self)", &["λ", "recipes.report_done"]);
        expect("cleanup()", &["Pantry.tidy", "core._helper"]);
        assert_eq!(sites.len(), 3, "{sites:?}");
        // The key function handed to `sorted` is part of its caller.
        assert_eq!(
            program
                .functions
                .iter()
                .filter(|f| f.kind == model::FunctionKind::Lambda)
                .count(),
            1
        );
    }

    #[test]
    fn python_libraries_are_what_any_dependency_file_declares() {
        let program = python_sample();
        let names: Vec<&str> = program.libraries.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "PyYAML", "httpx", "pytest", "requests", "rich", "std", "urllib3"
            ]
        );
        let library = |name: &str| {
            program
                .libraries
                .iter()
                .position(|l| l.name == name)
                .expect("listed")
        };
        let calls = |name: &str| -> BTreeSet<String> {
            program
                .library_calls
                .iter()
                .filter(|c| c.library == library(name))
                .map(|c| c.function.clone())
                .collect()
        };
        assert_eq!(calls("requests"), ["requests.get".to_string()].into());
        assert!(calls("rich").contains("rich.console.Console.print"));
        assert!(calls("std").contains("json.loads"));
        // PyYAML is imported, and nothing in it called.
        assert!(calls("PyYAML").is_empty());
        let yaml: Vec<&model::LibraryInclude> = program
            .library_includes
            .iter()
            .filter(|i| i.library == library("PyYAML"))
            .collect();
        assert_eq!(yaml.len(), 1);
        assert_eq!(yaml[0].header, "yaml");
        assert_eq!(program.modules[yaml[0].module].path, "pantry/kitchen");
    }

    #[test]
    fn python_scoping_imports_and_dispatch() {
        let program = analyse_files(
            "python-scopes",
            &[
                (
                    "app/__init__.py",
                    "from .shapes import *\nfrom . import util\n__all__ = [\"run\"] + shapes.__all__\n__all__ += [\"util\"]\n",
                ),
                (
                    "app/shapes.py",
                    r#"import functools

__all__ = ["Shape", "Square"]


class Shape:
    registry = {}

    def __init__(self):
        self.listeners = []

    def area(self) -> float:
        raise NotImplementedError

    @classmethod
    def make(cls):
        return cls()

    @staticmethod
    def unit() -> "Square":
        return Square(1)

    def describe(self):
        return f"{self.area()}"


class Square(Shape):
    def __init__(self, side):
        super().__init__()
        self.side = side

    def area(self) -> float:
        return self.side * self.side


def _private():
    pass
"#,
                ),
                (
                    "app/util.py",
                    r#"from app.shapes import Shape, Square


def counter():
    count = 0

    def bump():
        nonlocal count
        count += 1
        report()

    return bump


def report():
    pass


def run(shape: Shape):
    tick = counter()
    tick()
    shape.describe()
    Shape.describe(shape)
    Square.unit().area()
    handlers = {}
    handlers.setdefault("x", report)
    handlers.get("x", report)()
    s = Square(2)
    s.listeners.append(report)
    for listener in s.listeners:
        listener()


def broken(:
    pass


def after():
    report()
"#,
                ),
            ],
            &[],
        );
        let pairs = call_pairs(&program);
        let has = |a: &str, b: &str| pairs.contains(&(a.to_string(), b.to_string()));
        // A closure returned and called.
        assert!(has("app.util.run", "app.util.counter.bump"));
        assert!(has("app.util.counter.bump", "app.util.report"));
        // Annotated parameter: virtual call, reaching the override.
        assert!(has("app.util.run", "app.shapes.Shape.describe"));
        assert!(has("app.shapes.Shape.describe", "app.shapes.Square.area"));
        // A static method's string-annotated return type.
        assert!(has("app.util.run", "app.shapes.Shape.unit"));
        assert!(has("app.util.run", "app.shapes.Square.area"));
        // Function values in a dict and a list attribute.
        assert!(has("app.util.run", "app.util.report"));
        let listener = program
            .indirect_sites
            .iter()
            .find(|s| s.text == "listener()")
            .expect("the listener call");
        assert_eq!(
            listener
                .targets
                .iter()
                .map(|&t| program.functions[t].qualified.as_str())
                .collect::<Vec<_>>(),
            vec!["app.util.report"]
        );
        // `raise NotImplementedError` makes a method abstract.
        let area = program
            .functions
            .iter()
            .find(|f| f.qualified == "app.shapes.Shape.area")
            .expect("area");
        assert!(!area.has_body && area.is_virtual);
        // A syntax error is reported, and what follows still parses.
        assert!(
            program
                .diagnostics
                .iter()
                .any(|d| d.message.starts_with("syntax error")),
            "{:?}",
            program.diagnostics
        );
        assert!(has("app.util.after", "app.util.report"));
        // `__all__` built from another module's `__all__`.
        let public = |name: &str| {
            program
                .functions
                .iter()
                .find(|f| f.qualified == name)
                .is_some_and(|f| f.visibility == model::Visibility::Public)
        };
        assert!(public("app.shapes.Square.area"));
        assert!(public("app.util.run"));
        assert!(public("app.util.report"), "util is listed");
        assert!(!public("app.shapes._private"));
    }

    #[test]
    fn python_and_rust_in_one_directory_need_a_choice() {
        let root = std::env::temp_dir().join(format!("ruscal-test-choice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in [
            (
                "Cargo.toml",
                "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("src/main.rs", "fn main() {}\n"),
            ("scripts/pkg/__init__.py", "def hello():\n    pass\n"),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("writable");
            std::fs::write(path, text).expect("writable");
        }
        let mut settings = Settings {
            root: root.clone(),
            compile_commands: None,
            extra_args: Vec::new(),
            exclude: Vec::new(),
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: Vec::new(),
        };
        assert_eq!(detect(&settings), vec![Language::Rust, Language::Python]);
        assert_eq!(
            choices(&detect(&settings)),
            vec![vec![Language::Python], vec![Language::Rust]]
        );
        let error = analyze_once(&settings).expect_err("ambiguous");
        assert!(error.contains("--language python"), "{error}");
        settings.languages = vec![Language::Python];
        let program = analyze_once(&settings).expect("Python analyses");
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(program.languages, vec![Language::Python]);
        let modules: Vec<&str> = program.modules.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(modules, vec!["pkg"]);
        assert!(check_languages(&[Language::Python, Language::Cpp]).is_err());
    }
}
