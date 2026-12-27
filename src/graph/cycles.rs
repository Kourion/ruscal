//! Circular dependencies: modules or files that depend on each other in a
//! loop, including loops the languages let through with a trick.
//!
//! One file depends on another when it includes, forward-declares or imports
//! something of it, or calls a function it defines. A module depends on
//! another when one of its files does. Each loop is a strongly connected
//! group of that graph.
//!
//! A link is plain when the code names the other side outright: an include,
//! an import at module level, or a direct call (except in a file that
//! imports the callee's module only inside a function or for type
//! checkers). Every other link is a trick: a forward declaration, an import
//! inside a function or under `if TYPE_CHECKING:`, or a call made at run
//! time (virtual, through a pointer or callable, generic) or found only by
//! name. A loop that needs a trick to close is hidden.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use crate::model::{CallKind, DependencyKind, Location, Program};
use crate::scene::{Cycle, CycleEvidence, CycleKind, CycleLevel, CycleLink, ViewOptions};

use super::views;

/// At most this many loops per level and setting, largest first.
const MAX_CYCLES: usize = 200;

/// The loops of the program for modules and files, each with and without
/// calls made at run time. Modules below a utility module count as part of
/// it, as in every view.
pub fn find(program: &Program, options: &ViewOptions) -> Vec<Cycle> {
    let program = &*views::with_utility_directories(program, &options.utilities);
    let shown_as = &views::fold(program, &options.utilities);
    let module_of_file: HashMap<&str, usize> = program
        .modules
        .iter()
        .enumerate()
        .flat_map(|(m, module)| module.files.iter().map(move |f| (f.as_str(), shown_as[m])))
        .collect();
    let mut cycles = Vec::new();
    for level in [CycleLevel::Modules, CycleLevel::Files] {
        let graph = Graph::new(program, &module_of_file, level);
        for runtime_calls in [true, false] {
            cycles.extend(graph.cycles(program, &module_of_file, level, runtime_calls));
        }
    }
    cycles
}

/// What links one member to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Evidence {
    Dependency(DependencyKind),
    Call(CallKind),
}

impl Evidence {
    fn label(self) -> &'static str {
        match self {
            Evidence::Dependency(kind) => kind.label(),
            Evidence::Call(CallKind::Direct) => "direct call",
            Evidence::Call(CallKind::Virtual) => "virtual call",
            Evidence::Call(CallKind::FunctionPointer) => "call through a function pointer",
            Evidence::Call(CallKind::MemberPointer) => "call through a member pointer",
            Evidence::Call(CallKind::Callable) => "call through a callable",
            Evidence::Call(CallKind::Dependent) => "generic call",
            Evidence::Call(CallKind::ByName) => "call found by name",
        }
    }

    /// The label for `count` of them: "2 includes".
    fn counted(self, count: usize) -> String {
        if count == 1 {
            return format!("1 {}", self.label());
        }
        let plural = match self {
            Evidence::Dependency(DependencyKind::Include) => "includes",
            Evidence::Dependency(DependencyKind::ForwardDeclaration) => "forward declarations",
            Evidence::Dependency(DependencyKind::Import) => "imports",
            Evidence::Dependency(DependencyKind::DeferredImport) => "imports inside a function",
            Evidence::Dependency(DependencyKind::TypeCheckingImport) => "TYPE_CHECKING imports",
            Evidence::Call(CallKind::Direct) => "direct calls",
            Evidence::Call(CallKind::Virtual) => "virtual calls",
            Evidence::Call(CallKind::FunctionPointer) => "calls through a function pointer",
            Evidence::Call(CallKind::MemberPointer) => "calls through a member pointer",
            Evidence::Call(CallKind::Callable) => "calls through a callable",
            Evidence::Call(CallKind::Dependent) => "generic calls",
            Evidence::Call(CallKind::ByName) => "calls found by name",
        };
        format!("{count} {plural}")
    }

    /// Made at run time or found by name: left out without run-time calls.
    fn is_runtime(self) -> bool {
        matches!(self, Evidence::Call(kind) if kind != CallKind::Direct)
    }

    fn is_trick(self) -> bool {
        !matches!(
            self,
            Evidence::Dependency(DependencyKind::Include | DependencyKind::Import)
                | Evidence::Call(CallKind::Direct)
        )
    }
}

/// Everything one member has of another: how many of each kind, and where
/// the first is.
#[derive(Default)]
struct Link {
    evidence: BTreeMap<Evidence, (usize, Location)>,
}

impl Link {
    fn add(&mut self, evidence: Evidence, site: &Location) {
        let entry = self
            .evidence
            .entry(evidence)
            .or_insert_with(|| (0, site.clone()));
        entry.0 += 1;
        if *site < entry.1 {
            entry.1 = site.clone();
        }
    }

    fn kinds(&self, runtime_calls: bool) -> impl Iterator<Item = Evidence> + '_ {
        self.evidence
            .keys()
            .copied()
            .filter(move |e| runtime_calls || !e.is_runtime())
    }

    fn exists(&self, runtime_calls: bool) -> bool {
        self.kinds(runtime_calls).next().is_some()
    }

    /// An include, an import at module level, or a direct call that no
    /// deferred or type-checking import accounts for.
    fn is_plain(&self) -> bool {
        let has = |e: Evidence| self.evidence.contains_key(&e);
        has(Evidence::Dependency(DependencyKind::Include))
            || has(Evidence::Dependency(DependencyKind::Import))
            || (has(Evidence::Call(CallKind::Direct))
                && !has(Evidence::Dependency(DependencyKind::DeferredImport))
                && !has(Evidence::Dependency(DependencyKind::TypeCheckingImport)))
    }
}

/// The dependency graph of one level: members and the links between them.
struct Graph {
    members: Vec<String>,
    links: BTreeMap<(usize, usize), Link>,
}

impl Graph {
    fn new(program: &Program, module_of_file: &HashMap<&str, usize>, level: CycleLevel) -> Self {
        let members: Vec<String> = match level {
            CycleLevel::Modules => program.modules.iter().map(|m| m.path.clone()).collect(),
            CycleLevel::Files => program
                .modules
                .iter()
                .flat_map(|m| m.files.iter().cloned())
                .collect(),
        };
        let ids: HashMap<&str, usize> = members
            .iter()
            .enumerate()
            .map(|(i, m)| (m.as_str(), i))
            .collect();
        let member_of = |file: &str| -> Option<usize> {
            match level {
                CycleLevel::Modules => module_of_file.get(file).copied(),
                CycleLevel::Files => ids.get(file).copied(),
            }
        };
        let mut links: BTreeMap<(usize, usize), Link> = BTreeMap::new();
        let mut add = |from: &str, to: &str, evidence: Evidence, site: &Location| {
            if level == CycleLevel::Files && partners(module_of_file, from, to) {
                return;
            }
            let (Some(from), Some(to)) = (member_of(from), member_of(to)) else {
                return;
            };
            if from != to {
                links.entry((from, to)).or_default().add(evidence, site);
            }
        };
        for dependency in &program.dependencies {
            add(
                &dependency.site.file,
                &dependency.target,
                Evidence::Dependency(dependency.kind),
                &dependency.site,
            );
        }
        for call in &program.calls {
            add(
                &program.functions[call.caller].location.file,
                &program.functions[call.callee].location.file,
                Evidence::Call(call.kind),
                &call.site,
            );
        }
        Graph { members, links }
    }

    fn cycles(
        &self,
        program: &Program,
        module_of_file: &HashMap<&str, usize>,
        level: CycleLevel,
        runtime_calls: bool,
    ) -> Vec<Cycle> {
        let n = self.members.len();
        let mut all = vec![Vec::new(); n];
        let mut plain = vec![Vec::new(); n];
        for (&(from, to), link) in &self.links {
            if link.exists(runtime_calls) {
                all[from].push(to);
                if link.is_plain() {
                    plain[from].push(to);
                }
            }
        }
        let plain_groups: Vec<Vec<usize>> = components(&plain)
            .into_iter()
            .filter(|g| g.len() > 1)
            .collect();
        let mut on_plain_loop = vec![false; n];
        for group in &plain_groups {
            for &m in group {
                on_plain_loop[m] = true;
            }
        }
        let mut groups: Vec<Vec<usize>> = components(&all)
            .into_iter()
            .filter(|g| g.len() > 1)
            .collect();
        groups.sort_by(|a, b| {
            b.len()
                .cmp(&a.len())
                .then_with(|| self.name(a[0]).cmp(self.name(b[0])))
        });
        groups.truncate(MAX_CYCLES);
        groups
            .into_iter()
            .map(|group| {
                self.cycle(
                    program,
                    module_of_file,
                    level,
                    runtime_calls,
                    &group,
                    &all,
                    &on_plain_loop,
                )
            })
            .collect()
    }

    fn name(&self, member: usize) -> &str {
        &self.members[member]
    }

    #[allow(clippy::too_many_arguments)]
    fn cycle(
        &self,
        program: &Program,
        module_of_file: &HashMap<&str, usize>,
        level: CycleLevel,
        runtime_calls: bool,
        group: &[usize],
        all: &[Vec<usize>],
        on_plain_loop: &[bool],
    ) -> Cycle {
        let inside: BTreeSet<usize> = group.iter().copied().collect();
        let mut members: Vec<String> = group.iter().map(|&m| self.name(m).to_string()).collect();
        members.sort();
        let plain: Vec<String> = members
            .iter()
            .filter(|m| {
                group
                    .iter()
                    .any(|&g| self.name(g) == m.as_str() && on_plain_loop[g])
            })
            .cloned()
            .collect();
        let kind = if plain.len() == members.len() {
            CycleKind::Plain
        } else if plain.is_empty() {
            CycleKind::Hidden
        } else {
            CycleKind::Partly
        };
        let start = group
            .iter()
            .copied()
            .min_by_key(|&m| self.name(m))
            .expect("a group has members");
        let path = shortest_loop(start, all, &inside)
            .into_iter()
            .map(|m| self.name(m).to_string())
            .collect();
        let mut tricks = BTreeSet::new();
        let mut also = BTreeSet::new();
        let mut links = Vec::new();
        for (&(from, to), link) in &self.links {
            if !inside.contains(&from) || !inside.contains(&to) || !link.exists(runtime_calls) {
                continue;
            }
            let mut evidence = Vec::new();
            let mut summary = Vec::new();
            for e in link.kinds(runtime_calls) {
                let (count, site) = &link.evidence[&e];
                if e.is_trick() {
                    if link.is_plain() {
                        also.insert(e.label());
                    } else {
                        tricks.insert(e.label());
                    }
                }
                summary.push(e.counted(*count));
                evidence.push(CycleEvidence {
                    label: e.label().to_string(),
                    trick: e.is_trick(),
                    source: views::source(program, site),
                });
            }
            links.push(CycleLink {
                from: self.name(from).to_string(),
                to: self.name(to).to_string(),
                hidden: !link.is_plain(),
                summary: summary.join(", "),
                evidence,
            });
        }
        links.sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
        let modules: Vec<String> = match level {
            CycleLevel::Modules => members.clone(),
            CycleLevel::Files => members
                .iter()
                .filter_map(|f| module_of_file.get(f.as_str()))
                .map(|&m| program.modules[m].path.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        };
        let files: Vec<&str> = match level {
            CycleLevel::Files => members.iter().map(String::as_str).collect(),
            CycleLevel::Modules => program
                .modules
                .iter()
                .filter(|m| members.contains(&m.path))
                .flat_map(|m| m.files.iter().map(String::as_str))
                .collect(),
        };
        let note = files.iter().all(|f| f.ends_with(".rs")).then(|| {
            "Rust compiles the modules of a crate together, so they may use each other \
                 without any declaration."
                .to_string()
        });
        let level_name = match level {
            CycleLevel::Modules => "m",
            CycleLevel::Files => "f",
        };
        Cycle {
            key: format!("{level_name}:{}", members.join("|")),
            level,
            runtime_calls,
            kind,
            members,
            plain,
            path,
            modules,
            also: also.difference(&tricks).map(|t| t.to_string()).collect(),
            tricks: tricks.into_iter().map(str::to_string).collect(),
            note,
            links,
        }
    }
}

/// Whether two files are the halves of one unit, a header and its source
/// (`bus.hpp` and `bus.cpp`, also in a split layout) or a module and its
/// stub (`a.py` and `a.pyi`): files of one module with the same name.
/// Their links are no loop of interest: the header of a pimpl names a type
/// its source defines, and an inline template calls into its source.
fn partners(module_of_file: &HashMap<&str, usize>, a: &str, b: &str) -> bool {
    let stem = |file: &str| {
        let name = file.rsplit('/').next().unwrap_or(file);
        name.split_once('.')
            .map_or(name, |(stem, _)| stem)
            .to_string()
    };
    stem(a) == stem(b)
        && module_of_file.get(a).is_some()
        && module_of_file.get(a) == module_of_file.get(b)
}

/// The strongly connected components of a graph (Tarjan's algorithm,
/// without recursion).
fn components(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = edges.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut next = 0;
    let mut out = Vec::new();
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        // (node, next edge to look at)
        let mut work = vec![(root, 0)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (node, ref mut edge)) = work.last_mut() {
            if let Some(&to) = edges[node].get(*edge) {
                *edge += 1;
                if index[to] == usize::MAX {
                    index[to] = next;
                    low[to] = next;
                    next += 1;
                    stack.push(to);
                    on_stack[to] = true;
                    work.push((to, 0));
                } else if on_stack[to] {
                    low[node] = low[node].min(index[to]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[node]);
            }
            if low[node] == index[node] {
                let mut group = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    group.push(member);
                    if member == node {
                        break;
                    }
                }
                out.push(group);
            }
        }
    }
    out
}

/// The shortest loop from `start` back to it, through `inside` only:
/// `[start, …]`, each depending on the next and the last on `start`.
fn shortest_loop(start: usize, edges: &[Vec<usize>], inside: &BTreeSet<usize>) -> Vec<usize> {
    let mut before: HashMap<usize, usize> = HashMap::new();
    let mut queue = VecDeque::from([start]);
    while let Some(node) = queue.pop_front() {
        let mut next: Vec<usize> = edges[node]
            .iter()
            .copied()
            .filter(|t| inside.contains(t))
            .collect();
        next.sort_unstable();
        for to in next {
            if to == start {
                let mut path = vec![node];
                let mut at = node;
                while at != start {
                    at = before[&at];
                    path.push(at);
                }
                path.reverse();
                return path;
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = before.entry(to) {
                entry.insert(node);
                queue.push_back(to);
            }
        }
    }
    vec![start]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::tests::sample_at;

    /// Writes a project into a fresh temporary directory and analyses it.
    fn fixture(name: &str, files: &[(&str, &str)]) -> Program {
        let root =
            std::env::temp_dir().join(format!("ruscal-cycles-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("writable");
            std::fs::write(path, text).expect("writable");
        }
        let program = sample_at(&root.canonicalize().expect("exists"));
        let _ = std::fs::remove_dir_all(&root);
        program
    }

    fn found<'c>(
        cycles: &'c [Cycle],
        level: CycleLevel,
        runtime_calls: bool,
        members: &[&str],
    ) -> &'c Cycle {
        cycles
            .iter()
            .find(|c| c.level == level && c.runtime_calls == runtime_calls && c.members == members)
            .unwrap_or_else(|| {
                let listed: Vec<_> = cycles
                    .iter()
                    .filter(|c| c.level == level && c.runtime_calls == runtime_calls)
                    .map(|c| &c.members)
                    .collect();
                panic!("no loop of {members:?}; found {listed:?}")
            })
    }

    const BUS_AND_DEVICE: &[(&str, &str)] = &[
        (
            "core/bus.hpp",
            "#pragma once\nnamespace app {\nclass Device;\nclass Bus {\npublic:\n  \
             void attach(Device *d);\n  void publish();\n  Device *device_ = nullptr;\n};\n}\n",
        ),
        (
            "core/bus.cpp",
            "#include \"core/bus.hpp\"\n#include \"devices/device.hpp\"\n\
             void app::Bus::attach(Device *d) { device_ = d; }\n\
             void app::Bus::publish() { device_->notify(); }\n",
        ),
        (
            "devices/device.hpp",
            "#pragma once\n#include \"core/bus.hpp\"\nnamespace app {\nclass Device {\n\
             public:\n  explicit Device(Bus &bus);\n  void notify();\n  Bus &bus_;\n};\n}\n",
        ),
        (
            "devices/device.cpp",
            "#include \"devices/device.hpp\"\n\
             app::Device::Device(Bus &bus) : bus_(bus) { bus_.attach(this); }\n\
             void app::Device::notify() {}\n",
        ),
    ];

    #[test]
    fn a_forward_declaration_hides_a_loop_of_headers() {
        let program = fixture("cpp", BUS_AND_DEVICE);
        let cycles = find(&program, &ViewOptions::default());
        let modules = found(&cycles, CycleLevel::Modules, true, &["core", "devices"]);
        assert_eq!(modules.kind, CycleKind::Plain);
        assert!(modules.tricks.is_empty());
        assert_eq!(modules.also, vec!["forward declaration"]);
        let headers = found(
            &cycles,
            CycleLevel::Files,
            true,
            &["core/bus.hpp", "devices/device.hpp"],
        );
        assert_eq!(headers.kind, CycleKind::Hidden);
        assert_eq!(headers.tricks, vec!["forward declaration"]);
        let forward = headers
            .links
            .iter()
            .find(|l| l.from == "core/bus.hpp")
            .expect("the header names the device");
        assert!(forward.hidden);
        assert_eq!(forward.summary, "1 forward declaration");
        assert_eq!(forward.evidence[0].source.label, "core/bus.hpp:3");
        let sources = found(
            &cycles,
            CycleLevel::Files,
            true,
            &["core/bus.cpp", "devices/device.cpp"],
        );
        assert_eq!(sources.kind, CycleKind::Plain);
        assert_eq!(sources.path, vec!["core/bus.cpp", "devices/device.cpp"]);
    }

    #[test]
    fn imports_inside_functions_and_for_type_checkers_hide_a_loop() {
        let program = fixture(
            "python",
            &[
                ("orders/__init__.py", ""),
                (
                    "orders/core.py",
                    "from billing.core import charge\n\n\nclass Order:\n    pass\n\n\n\
                     def place():\n    return charge()\n\n\ndef total():\n    return 1\n",
                ),
                ("billing/__init__.py", ""),
                (
                    "billing/core.py",
                    "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    \
                     from orders.core import Order\n\n\ndef charge():\n    \
                     from orders.core import total\n    return total()\n",
                ),
            ],
        );
        let kinds: BTreeSet<(String, DependencyKind)> = program
            .dependencies
            .iter()
            .map(|d| (d.site.short(), d.kind))
            .collect();
        assert!(kinds.contains(&("orders/core.py:1".into(), DependencyKind::Import)));
        assert!(kinds.contains(&(
            "billing/core.py:4".into(),
            DependencyKind::TypeCheckingImport
        )));
        assert!(kinds.contains(&("billing/core.py:8".into(), DependencyKind::DeferredImport)));
        let cycles = find(&program, &ViewOptions::default());
        let modules = found(&cycles, CycleLevel::Modules, false, &["billing", "orders"]);
        assert_eq!(modules.kind, CycleKind::Hidden);
        assert_eq!(
            modules.tricks,
            vec!["TYPE_CHECKING import", "import inside a function"]
        );
        let back = modules
            .links
            .iter()
            .find(|l| l.from == "billing")
            .expect("billing names orders");
        assert!(back.hidden, "{}", back.summary);
        assert!(
            !modules
                .links
                .iter()
                .find(|l| l.from == "orders")
                .unwrap()
                .hidden
        );
    }

    #[test]
    fn rust_modules_that_call_each_other_form_a_plain_loop() {
        let program = fixture(
            "rust",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"loop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                ),
                (
                    "src/main.rs",
                    "mod a;\nmod b;\n\nfn main() {\n    a::f();\n}\n",
                ),
                (
                    "src/a.rs",
                    "pub fn f() {\n    crate::b::g();\n}\n\npub fn h() {}\n",
                ),
                ("src/b.rs", "pub fn g() {\n    crate::a::h();\n}\n"),
            ],
        );
        let cycles = find(&program, &ViewOptions::default());
        let modules = found(&cycles, CycleLevel::Modules, false, &["a", "b"]);
        assert_eq!(modules.kind, CycleKind::Plain);
        assert!(modules.note.as_deref().unwrap_or_default().contains("Rust"));
        assert!(modules.tricks.is_empty());
    }

    #[test]
    fn calls_at_run_time_close_loops_only_when_counted() {
        // The sample's modules call back into each other only through
        // virtual calls, function pointers and callables.
        let program =
            sample_at(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/hearth"));
        let cycles = find(&program, &ViewOptions::default());
        let modules = |runtime_calls| -> Vec<&Cycle> {
            cycles
                .iter()
                .filter(|c| c.level == CycleLevel::Modules && c.runtime_calls == runtime_calls)
                .collect()
        };
        assert!(modules(false).is_empty(), "{:?}", modules(false));
        let [hidden] = modules(true)[..] else {
            panic!("one loop: {:?}", modules(true));
        };
        assert_eq!(hidden.kind, CycleKind::Hidden);
        assert!(hidden.members.contains(&"core".to_string()));
        assert!(!hidden.tricks.is_empty());
        assert!(
            hidden.tricks.iter().all(|t| t.contains("call")),
            "{:?}",
            hidden.tricks
        );
        assert!(!hidden.members.contains(&"logging".to_string()));
        // A header and its own source are one unit: no loop between them.
        assert!(
            cycles
                .iter()
                .all(|c| c.members != ["logging/logging.cpp", "logging/logging.hpp"]),
        );
    }

    #[test]
    fn components_find_loops_and_singletons() {
        let edges = vec![vec![1], vec![2], vec![0, 3], vec![], vec![4]];
        let mut groups: Vec<Vec<usize>> = components(&edges)
            .into_iter()
            .map(|mut g| {
                g.sort();
                g
            })
            .collect();
        groups.sort();
        assert_eq!(groups, vec![vec![0, 1, 2], vec![3], vec![4]]);
        let inside = [0, 1, 2].into();
        assert_eq!(shortest_loop(1, &edges, &inside), vec![1, 2, 0]);
    }

    #[test]
    fn counted_labels_read_as_english() {
        let c = |e, n| Evidence::counted(e, n);
        assert_eq!(
            c(Evidence::Dependency(DependencyKind::Include), 2),
            "2 includes"
        );
        assert_eq!(c(Evidence::Call(CallKind::Direct), 1), "1 direct call");
        assert_eq!(
            c(Evidence::Call(CallKind::FunctionPointer), 3),
            "3 calls through a function pointer"
        );
        assert_eq!(c(Evidence::Call(CallKind::Virtual), 2), "2 virtual calls");
        assert_eq!(
            c(Evidence::Dependency(DependencyKind::DeferredImport), 2),
            "2 imports inside a function"
        );
        assert_eq!(
            c(Evidence::Dependency(DependencyKind::ForwardDeclaration), 2),
            "2 forward declarations"
        );
    }
}
