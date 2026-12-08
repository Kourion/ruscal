//! Renders a `model::Program` as a plain-text report (used by `--report`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;

use crate::model::{Call, CallKind, FlowSource, FunctionId, Language, Program, Visibility};

pub fn render(program: &Program) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "ruscal report: {} (generation {})",
        program.root.display(),
        program.generation
    );
    let _ = writeln!(
        out,
        "  {} translation units ({} files, {:.1}s of parsing), {} modules, {} functions, {} call edges, {} indirect call sites, {} unresolved calls\n",
        program.stats.translation_units,
        program.stats.files,
        program.stats.parse_seconds,
        program.modules.len(),
        program.functions.len(),
        program.calls.len(),
        program.indirect_sites.len(),
        program.stats.unresolved_calls
    );
    if program.stats.saturated_slots > 0 {
        let _ = writeln!(
            out,
            "  {} slots could hold too many functions to follow; calls through them have no targets\n",
            program.stats.saturated_slots
        );
    }
    modules(program, &mut out);
    dependencies(program, &mut out);
    libraries(program, &mut out);
    indirect_sites(program, &mut out);
    functions(program, &mut out);
    if !program.diagnostics.is_empty() {
        let _ = writeln!(out, "DIAGNOSTICS");
        for d in &program.diagnostics {
            let at = d.location.as_ref().map(|l| l.short()).unwrap_or_default();
            let _ = writeln!(out, "  {at} {}", d.message);
        }
    }
    out
}

fn modules(program: &Program, out: &mut String) {
    let _ = writeln!(out, "MODULES (public / internal functions)");
    for (id, module) in program.modules.iter().enumerate() {
        let public = program
            .functions
            .iter()
            .filter(|f| f.module == id && f.visibility == Visibility::Public)
            .count();
        let internal = program
            .functions
            .iter()
            .filter(|f| f.module == id && f.visibility == Visibility::Internal)
            .count();
        let _ = writeln!(
            out,
            "  {:<14} {public:>3} / {internal:<3} {}",
            module.display_name(),
            module.files.join(" ")
        );
    }
    out.push('\n');
}

fn dependencies(program: &Program, out: &mut String) {
    let _ = writeln!(
        out,
        "MODULE DEPENDENCIES (caller -> callee: call edges by kind)"
    );
    let mut edges: BTreeMap<(String, String), BTreeMap<CallKind, usize>> = BTreeMap::new();
    for call in &program.calls {
        let from = program.functions[call.caller].module;
        let to = program.functions[call.callee].module;
        if from != to {
            let key = (
                program.modules[from].display_name().to_string(),
                program.modules[to].display_name().to_string(),
            );
            *edges.entry(key).or_default().entry(call.kind).or_default() += 1;
        }
    }
    for ((from, to), kinds) in edges {
        let kinds: Vec<String> = kinds
            .iter()
            .map(|(k, n)| format!("{} {n}", k.label()))
            .collect();
        let _ = writeln!(out, "  {from:>10} -> {to:<10} {}", kinds.join(", "));
    }
    out.push('\n');
}

fn libraries(program: &Program, out: &mut String) {
    // Per module and library: the distinct functions called; none for a
    // library the module only includes.
    let mut uses: BTreeMap<(String, &str), BTreeSet<&str>> = BTreeMap::new();
    for call in &program.library_calls {
        let module = program.functions[call.caller].module;
        let key = (
            program.modules[module].display_name().to_string(),
            program.libraries[call.library].name.as_str(),
        );
        uses.entry(key).or_default().insert(call.function.as_str());
    }
    for include in &program.library_includes {
        let key = (
            program.modules[include.module].display_name().to_string(),
            program.libraries[include.library].name.as_str(),
        );
        uses.entry(key).or_default();
    }
    let include_only = uses.values().any(BTreeSet::is_empty);
    let imports = program.languages.contains(&Language::Python);
    let _ = writeln!(
        out,
        "LIBRARIES (module -> library: distinct library functions called{})",
        match (include_only, imports) {
            (false, _) => "",
            (true, false) => ", i: included, nothing called",
            (true, true) => ", i: imported, nothing called",
        }
    );
    let mut current = String::new();
    for ((module, library), functions) in uses {
        if module != current {
            let _ = write!(
                out,
                "{}  {module:>10} ->",
                if current.is_empty() { "" } else { "\n" }
            );
            current = module;
        }
        if functions.is_empty() {
            let _ = write!(out, " {library} i");
        } else {
            let _ = write!(out, " {library} {}", functions.len());
        }
    }
    let unused: Vec<&str> = program
        .libraries
        .iter()
        .enumerate()
        .filter(|(i, library)| {
            library.is_linked()
                && !program.library_calls.iter().any(|c| c.library == *i)
                && !program.library_includes.iter().any(|c| c.library == *i)
        })
        .map(|(_, library)| library.name.as_str())
        .collect();
    if !unused.is_empty() {
        let _ = write!(
            out,
            "{}  {}, not used: {}",
            if current.is_empty() { "" } else { "\n" },
            if imports { "declared" } else { "linked" },
            unused.join(", ")
        );
    }
    out.push_str("\n\n");
}

fn indirect_sites(program: &Program, out: &mut String) {
    let _ = writeln!(out, "INDIRECT CALL SITES");
    let taken = taken_at(program);
    for site in &program.indirect_sites {
        let _ = writeln!(
            out,
            "  {:<28} {:<40} {}, in {}",
            site.site.short(),
            site.text,
            site.kind.label(),
            program.functions[site.caller].qualified
        );
        if site.targets.is_empty() {
            let _ = writeln!(out, "      -> (no target found)");
        }
        for &target in &site.targets {
            let _ = writeln!(
                out,
                "      -> {:<40} {}",
                program.functions[target].qualified,
                taken.get(&target).map(String::as_str).unwrap_or_default()
            );
        }
    }
    out.push('\n');
}

fn functions(program: &Program, out: &mut String) {
    let _ = writeln!(out, "FUNCTIONS BY MODULE (+ public, - internal)");
    let mut by_module: Vec<Vec<FunctionId>> = vec![Vec::new(); program.modules.len()];
    for (id, function) in program.functions.iter().enumerate() {
        by_module[function.module].push(id);
    }
    let mut calls_from: Vec<Vec<&Call>> = vec![Vec::new(); program.functions.len()];
    for call in &program.calls {
        calls_from[call.caller].push(call);
    }
    for (module_id, module) in program.modules.iter().enumerate() {
        let _ = writeln!(out, "  [{}]", module.display_name());
        for &id in &by_module[module_id] {
            let function = &program.functions[id];
            let mark = if function.visibility == Visibility::Public {
                '+'
            } else {
                '-'
            };
            let _ = writeln!(
                out,
                "    {mark} {:<44} {}",
                function.qualified,
                function.location.short()
            );
            for call in &calls_from[id] {
                let callee = &program.functions[call.callee];
                let elsewhere = if callee.module != module_id {
                    format!("  [{}]", program.modules[callee.module].display_name())
                } else {
                    String::new()
                };
                let kind = if call.kind == CallKind::Direct {
                    String::new()
                } else {
                    format!("  ({})", call.kind.label())
                };
                let _ = writeln!(out, "        -> {}{elsewhere}{kind}", callee.qualified);
            }
        }
    }
    out.push('\n');
}

/// Where each function's address is taken, for the indirect-site listing.
fn taken_at(program: &Program) -> HashMap<FunctionId, String> {
    let mut sites: HashMap<FunctionId, Vec<String>> = HashMap::new();
    for flow in &program.flows {
        if let (FlowSource::Function(function), Some(site)) = (flow.from, &flow.site) {
            sites.entry(function).or_default().push(site.short());
        }
    }
    sites
        .into_iter()
        .map(|(function, mut sites)| {
            sites.sort();
            sites.dedup();
            (function, format!("(taken at {})", sites.join(", ")))
        })
        .collect()
}
