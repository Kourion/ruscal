//! The analysis: turns a C++ and/or Rust project into a `model::Program`.
//!
//! Module group:
//! - `project`   finds C++ translation units (with their compiler arguments)
//!   and the Cargo manifest
//! - `extract`   parses one C++ translation unit with libclang into raw facts
//! - `rust`      loads the Cargo workspace with rust-analyzer into raw facts
//! - `facts`     the raw-fact vocabulary shared by the modules above/below
//! - `points_to` a generic solver for "which functions can reach which slot"
//! - `link`      merges all facts into a program around the solver
//! - `by_name`   finds calls by name in the source text, for code the
//!   compilers could not resolve
//!
//! This file only sequences them. It keeps the facts of every translation
//! unit (and of the Rust workspace), so after a file change only the affected
//! units are parsed again; linking and solving always run over the whole
//! program (they are cheap).
//!
//! Entry points: [`analyze_once`] for one-shot use and [`spawn`] for the
//! long-running analysis thread fed by file-change batches.

mod by_name;
mod extract;
mod facts;
mod link;
mod points_to;
mod project;
mod rust;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender};

use crate::model::{AnalysisEvent, Program};
use crate::{error, info};
use extract::Extractor;
use facts::{TuFacts, TuSpec};

#[derive(Debug, Clone)]
pub struct Settings {
    pub root: PathBuf,
    /// Explicit `compile_commands.json`; found automatically when `None`.
    pub compile_commands: Option<PathBuf>,
    /// Extra arguments for every translation unit (e.g. `-DNDEBUG`).
    pub extra_args: Vec<String>,
    /// Directory names to skip when scanning for sources.
    pub exclude: Vec<String>,
}

/// Whether a changed file can affect the analysis.
pub fn is_relevant_file(path: &Path) -> bool {
    project::is_relevant(path)
}

/// Analyses the project once.
pub fn analyze_once(settings: &Settings) -> Result<Program, String> {
    extract::with_extractor(|extractor| Session::new(settings.clone()).refresh(extractor, None))
}

/// Starts the analysis thread. It analyses the project immediately, then
/// again for every batch of changed files received on `changes`.
pub fn spawn(
    settings: Settings,
    changes: Receiver<Vec<PathBuf>>,
    events: Sender<AnalysisEvent>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("analysis".into())
        .spawn(move || {
            extract::with_extractor(|extractor| {
                let mut session = Session::new(settings);
                let _ = events.send(AnalysisEvent::Started {
                    reason: "initial analysis".into(),
                });
                publish(&events, session.refresh(extractor, None));
                while let Ok(batch) = changes.recv() {
                    let mut changed: BTreeSet<PathBuf> = batch.into_iter().collect();
                    while let Ok(more) = changes.try_recv() {
                        changed.extend(more);
                    }
                    let reason = describe_change(&changed);
                    info!("re-analysing: {reason}");
                    let _ = events.send(AnalysisEvent::Started { reason });
                    publish(&events, session.refresh(extractor, Some(&changed)));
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
    cache: BTreeMap<PathBuf, (TuSpec, TuFacts)>,
    /// The loaded Rust workspace (if it loaded) and its latest facts.
    rust: Option<(Option<rust::Workspace>, TuFacts)>,
    generation: u64,
}

impl Session {
    fn new(settings: Settings) -> Self {
        Session {
            settings,
            cache: BTreeMap::new(),
            rust: None,
            generation: 0,
        }
    }

    /// Re-analyses the project. With `changed == None` every unit is parsed;
    /// otherwise only units that are new, have new arguments, or saw one of
    /// the changed files.
    fn refresh(
        &mut self,
        extractor: &mut Extractor<'_>,
        changed: Option<&BTreeSet<PathBuf>>,
    ) -> Result<Program, String> {
        let started = Instant::now();
        let s = &self.settings;
        let project = project::discover(
            &s.root,
            s.compile_commands.as_deref(),
            &s.extra_args,
            &s.exclude,
        )?;
        if let Some(reason) = &project.database_ignored {
            crate::warn!("{reason}");
        }
        if project.units.is_empty() && project.cargo_manifest.is_none() {
            return Err(format!(
                "no C++ sources (.cpp, .cc, .cxx, .c++, .C) and no Cargo.toml found under {}. \
                 Build directories (named build, out, target, node_modules, CMakeFiles or \
                 cmake-build-*, or holding CMakeCache.txt, build.ninja or \
                 compile_commands.json), hidden directories and --exclude directories \
                 are not searched",
                project.root.display()
            ));
        }
        let mut units = project.units.clone();
        if let Err(reason) = extractor.check()
            && !units.is_empty()
        {
            if project.cargo_manifest.is_none() {
                return Err(reason);
            }
            crate::warn!("{reason}; analysing only the Rust part");
            units.clear();
        }
        if let Some(db) = &project.database {
            info!("using compilation database {}", db.display());
        }
        let changed_files: HashSet<String> = changed
            .into_iter()
            .flatten()
            .filter_map(|p| relative_to(&project.root, p))
            .collect();

        self.cache
            .retain(|file, _| units.iter().any(|u| &u.file == file));
        let mut parsed = 0;
        let mut headers: Option<Vec<PathBuf>> = None;
        for spec in &units {
            let stale = match (self.cache.get(&spec.file), changed) {
                (None, _) | (_, None) => true,
                (Some((old_spec, facts)), Some(_)) => {
                    old_spec != spec || facts.files.iter().any(|f| changed_files.contains(f))
                }
            };
            if !stale {
                continue;
            }
            let mut facts = extractor.extract(&project.root, spec, &project.packages);
            // Headers the compiler did not find, but the project has: parse
            // again with their directories, a few rounds deep, since the
            // headers found may include more.
            let mut adjusted = spec.clone();
            for _ in 0..3 {
                let missing = missing_includes(&facts);
                if missing.is_empty() {
                    break;
                }
                let headers =
                    headers.get_or_insert_with(|| project::headers(&project.root, &s.exclude));
                let mut added = Vec::new();
                for include in missing {
                    if let Some(dir) =
                        project::include_dir_for(&project.root, headers, &include, &spec.file)
                    {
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
                facts = extractor.extract(&project.root, &adjusted, &project.packages);
            }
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
                        rust::Workspace::load(&project.root)
                    }
                }
                _ => rust::Workspace::load(&project.root),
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
        let linked = link::prepare(&project.root, &units);
        let solution = points_to::solve(&linked.problem);
        let program = link::assemble(linked, &solution, &project.root, self.generation);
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
}

/// Headers named in "'x/y.hpp' file not found" diagnostics.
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

    #[test]
    fn cpp_function_values_reach_their_call_sites() {
        let settings = Settings {
            root: Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/hearth"),
            compile_commands: None,
            extra_args: Vec::new(),
            exclude: Vec::new(),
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
                    "app::Controller::step_load_devices",
                    "app::Controller::step_install_rules",
                    "app::Controller::step_wire_events",
                ],
            ),
            (
                "handler(event)",
                &[
                    "λ@controller.cpp:91",
                    "λ@controller.cpp:92",
                    "λ@controller.cpp:93",
                ],
            ),
            (
                "task.run(task.context)",
                &["λ@controller.cpp:97", "app::Controller::on_tick"],
            ),
            (
                "factory(name)",
                &["devices::make_lamp", "devices::make_thermostat"],
            ),
            (
                "sensor_()",
                &["λ@controller.cpp:71", "devices::default_sensor"],
            ),
            (
                "t->on_message(message.c_str(),t->user)",
                &["app::Controller::on_message"],
            ),
            (
                "rule.when(reading)",
                &["rules::too_cold", "rules::too_hot", "rules::always"],
            ),
            (
                "resolve_(rule.device,user_)",
                &["app::Controller::resolve_device"],
            ),
            (
                "(device->*rule.then)()",
                &[
                    "devices::Lamp::turn_on",
                    "devices::Lamp::turn_off",
                    "devices::Thermostat::turn_on",
                    "devices::Thermostat::turn_off",
                ],
            ),
            ("f(a)", &["λ@thermostat.cpp:26"]),
            ("f(b)", &["λ@thermostat.cpp:26"]),
            ("f(a+i*h)", &["λ@thermostat.cpp:26"]),
            ("std::invoke(f,i)", &["λ@controller.cpp:148"]),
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
}
