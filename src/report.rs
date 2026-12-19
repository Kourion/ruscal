//! Renders a `model::Program` as a plain-text report (used by `--report`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use crate::model::{CallKind, FlowSource, FunctionId, Language, Program, Visibility};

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
                taken_at(program, target)
            );
        }
    }
    out.push('\n');
}

fn functions(program: &Program, out: &mut String) {
    let _ = writeln!(out, "FUNCTIONS BY MODULE (+ public, - internal)");
    for (module_id, module) in program.modules.iter().enumerate() {
        let _ = writeln!(out, "  [{}]", module.display_name());
        for (id, function) in program
            .functions
            .iter()
            .enumerate()
            .filter(|(_, f)| f.module == module_id)
        {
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
            for call in program.calls.iter().filter(|c| c.caller == id) {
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

/// Where a function's address is taken, for the indirect-site listing.
fn taken_at(program: &Program, function: FunctionId) -> String {
    let mut sites: Vec<String> = program
        .flows
        .iter()
        .filter(|f| f.from == FlowSource::Function(function))
        .filter_map(|f| f.site.as_ref().map(|s| s.short()))
        .collect();
    sites.sort();
    sites.dedup();
    if sites.is_empty() {
        String::new()
    } else {
        format!("(taken at {})", sites.join(", "))
    }
}

/// The whole program as text, for comparing two analyses (`--dump-model`):
/// every module, function, call, slot, flow, indirect call site, library,
/// library call, include, diagnostic and count, with each reference written
/// as the key, path or name it points to and each list sorted. Two analyses
/// that found the same things give the same text, in whatever order they
/// found them. Timings are left out.
pub fn dump(program: &Program) -> String {
    let function = |id: FunctionId| program.functions[id].key.as_str();
    let slot = |id: usize| program.slots[id].key.as_str();
    let module = |id: usize| program.modules[id].path.as_str();
    let library = |id: usize| program.libraries[id].name.as_str();
    let sorted = |mut lines: Vec<String>| {
        lines.sort();
        lines
    };
    let keys = |ids: &[FunctionId]| sorted(ids.iter().map(|&f| function(f).to_string()).collect());

    let mut sections: Vec<(&str, Vec<String>)> = Vec::new();
    sections.push((
        "LANGUAGES",
        program.languages.iter().map(|l| format!("{l:?}")).collect(),
    ));
    sections.push((
        "MODULES",
        sorted(
            program
                .modules
                .iter()
                .map(|m| format!("{:?} files {:?}", m.path, m.files))
                .collect(),
        ),
    ));
    sections.push((
        "FUNCTIONS",
        sorted(
            program
                .functions
                .iter()
                .map(|f| {
                    format!(
                        "{:?} name {:?} qualified {:?} signature {:?} {:?} module {:?} at {:?} {:?} virtual {} body {} enclosing {:?} overridden by {:?}",
                        f.key,
                        f.name,
                        f.qualified,
                        f.signature,
                        f.kind,
                        module(f.module),
                        f.location,
                        f.visibility,
                        f.is_virtual,
                        f.has_body,
                        f.enclosing.map(function),
                        keys(&f.overridden_by),
                    )
                })
                .collect(),
        ),
    ));
    sections.push((
        "CALLS",
        sorted(
            program
                .calls
                .iter()
                .map(|c| {
                    format!(
                        "{:?} -> {:?} {:?} at {:?} via {:?}",
                        function(c.caller),
                        function(c.callee),
                        c.kind,
                        c.site,
                        c.via.map(slot),
                    )
                })
                .collect(),
        ),
    ));
    sections.push((
        "SLOTS",
        sorted(
            program
                .slots
                .iter()
                .map(|s| {
                    format!(
                        "{:?} name {:?} {:?} at {:?} owner {:?} targets {:?}",
                        s.key,
                        s.name,
                        s.kind,
                        s.location,
                        s.owner.map(function),
                        keys(&s.targets),
                    )
                })
                .collect(),
        ),
    ));
    sections.push((
        "FLOWS",
        sorted(
            program
                .flows
                .iter()
                .map(|f| {
                    let from = match f.from {
                        FlowSource::Function(id) => format!("function {:?}", function(id)),
                        FlowSource::Slot(id) => format!("slot {:?}", slot(id)),
                    };
                    format!("{from} -> {:?} at {:?}", slot(f.to), f.site)
                })
                .collect(),
        ),
    ));
    sections.push((
        "INDIRECT SITES",
        sorted(
            program
                .indirect_sites
                .iter()
                .map(|s| {
                    format!(
                        "{:?} slot {:?} {:?} at {:?} text {:?} targets {:?}",
                        function(s.caller),
                        slot(s.slot),
                        s.kind,
                        s.site,
                        s.text,
                        keys(&s.targets),
                    )
                })
                .collect(),
        ),
    ));
    sections.push((
        "LIBRARIES",
        sorted(
            program
                .libraries
                .iter()
                .map(|l| format!("{:?} linked as {:?}", l.name, l.linked_as))
                .collect(),
        ),
    ));
    sections.push((
        "LIBRARY CALLS",
        sorted(
            program
                .library_calls
                .iter()
                .map(|c| {
                    format!(
                        "{:?} -> {:?} {:?} at {:?}",
                        function(c.caller),
                        library(c.library),
                        c.function,
                        c.site,
                    )
                })
                .collect(),
        ),
    ));
    sections.push((
        "LIBRARY INCLUDES",
        sorted(
            program
                .library_includes
                .iter()
                .map(|i| {
                    format!(
                        "{:?} in {:?} at {:?} header {:?} found {}",
                        library(i.library),
                        module(i.module),
                        i.site,
                        i.header,
                        i.found,
                    )
                })
                .collect(),
        ),
    ));
    sections.push((
        "DIAGNOSTICS",
        sorted(
            program
                .diagnostics
                .iter()
                .map(|d| format!("{:?} {:?}", d.location, d.message))
                .collect(),
        ),
    ));
    let stats = &program.stats;
    sections.push((
        "COUNTS",
        vec![format!(
            "units {} files {} unresolved calls {} calls by name {}",
            stats.translation_units, stats.files, stats.unresolved_calls, stats.by_name_calls
        )],
    ));

    let mut out = format!("root {:?}\n", program.root);
    for (title, lines) in sections {
        let _ = writeln!(out, "{title} ({})", lines.len());
        for line in lines {
            let _ = writeln!(out, "  {line}");
        }
    }
    out
}
