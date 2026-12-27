//! Leaves the functions named with `--exclude-function` out of an assembled
//! program, together with the lambdas written inside them.
//!
//! A pattern matches a function's short name (`to_json`) or its qualified
//! name (`app::to_json`, `kiln::Oven::fire`). `*` stands for any run of
//! characters, `::` and `.` included, so `*::detail::*` matches everything in
//! a `detail` namespace. Every other character matches itself.
//!
//! The calls to and from an excluded function go with it, and so do the
//! function values it hands out or takes in: its address flowing somewhere,
//! the indirect calls it makes and the slots it owns (its parameters, locals
//! and return value). Other functions keep their calls to one another.

use crate::model::{FlowSource, FunctionId, Program};

/// Removes the functions matching `patterns` from `program`. Returns how
/// many each pattern matched (lambdas taken along not counted), in the order
/// of `patterns`.
pub fn apply(program: &mut Program, patterns: &[String]) -> Vec<usize> {
    let mut matched = vec![0; patterns.len()];
    if patterns.is_empty() {
        return matched;
    }
    let mut excluded: Vec<bool> = program
        .functions
        .iter()
        .map(|f| {
            let mut hit = false;
            for (count, pattern) in matched.iter_mut().zip(patterns) {
                if glob(pattern, &f.name) || glob(pattern, &f.qualified) {
                    *count += 1;
                    hit = true;
                }
            }
            hit
        })
        .collect();
    // Lambdas follow the function they are written in, however deeply nested.
    loop {
        let mut grew = false;
        for (f, function) in program.functions.iter().enumerate() {
            if !excluded[f] && function.enclosing.is_some_and(|e| excluded[e]) {
                excluded[f] = true;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    if excluded.iter().any(|&x| x) {
        remove(program, &excluded);
    }
    matched
}

/// Removes the functions marked in `excluded` and renumbers the rest.
fn remove(program: &mut Program, excluded: &[bool]) {
    let mut next = 0;
    let new_id: Vec<Option<FunctionId>> = excluded
        .iter()
        .map(|&gone| {
            (!gone).then(|| {
                next += 1;
                next - 1
            })
        })
        .collect();
    let keep = |f: FunctionId| new_id[f];
    let keep_all = |list: &mut Vec<FunctionId>| {
        *list = list.iter().filter_map(|&f| keep(f)).collect();
    };

    let functions = std::mem::take(&mut program.functions);
    program.functions = functions
        .into_iter()
        .enumerate()
        .filter(|&(f, _)| !excluded[f])
        .map(|(_, mut function)| {
            // A kept lambda's enclosing function is kept too.
            function.enclosing = function.enclosing.and_then(keep);
            keep_all(&mut function.overridden_by);
            function
        })
        .collect();

    program
        .calls
        .retain(|c| !excluded[c.caller] && !excluded[c.callee]);
    for call in &mut program.calls {
        call.caller = new_id[call.caller].expect("kept");
        call.callee = new_id[call.callee].expect("kept");
    }
    program.library_calls.retain(|c| !excluded[c.caller]);
    for call in &mut program.library_calls {
        call.caller = new_id[call.caller].expect("kept");
    }

    // Slots of an excluded function stay, so slot ids stay valid, but hold
    // nothing and receive nothing.
    let dead: Vec<bool> = program
        .slots
        .iter()
        .map(|s| s.owner.is_some_and(|o| excluded[o]))
        .collect();
    for (slot, gone) in program.slots.iter_mut().zip(&dead) {
        if *gone {
            slot.owner = None;
            slot.targets.clear();
        } else {
            slot.owner = slot.owner.and_then(keep);
            keep_all(&mut slot.targets);
        }
    }
    program.flows.retain(|flow| {
        let source_kept = match flow.from {
            FlowSource::Function(f) => !excluded[f],
            FlowSource::Slot(s) => !dead[s],
        };
        source_kept && !dead[flow.to]
    });
    for flow in &mut program.flows {
        if let FlowSource::Function(f) = flow.from {
            flow.from = FlowSource::Function(new_id[f].expect("kept"));
        }
    }
    program.indirect_sites.retain(|s| !excluded[s.caller]);
    for site in &mut program.indirect_sites {
        site.caller = new_id[site.caller].expect("kept");
        keep_all(&mut site.targets);
    }
}

/// Whether `text` matches `pattern`, where `*` matches any run of
/// characters (none included) and everything else matches itself.
fn glob(pattern: &str, text: &str) -> bool {
    let Some((first, tail)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let (middle, last) = tail.rsplit_once('*').unwrap_or(("", tail));
    let Some(rest) = text.strip_prefix(first) else {
        return false;
    };
    let Some(mut rest) = rest.strip_suffix(last) else {
        return false;
    };
    for part in middle.split('*').filter(|p| !p.is_empty()) {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Call, CallKind, Flow, Function, FunctionKind, IndirectSite, Location, Module, Slot,
        SlotKind, Visibility,
    };

    #[test]
    fn globs() {
        assert!(glob("to_json", "to_json"));
        assert!(!glob("to_json", "to_json2"));
        assert!(!glob("to_json", "my_to_json"));
        assert!(glob("*_json", "from_json"));
        assert!(glob("to_*", "to_json"));
        assert!(glob("*", ""));
        assert!(glob("*::detail::*", "app::detail::parse"));
        assert!(!glob("*::detail::*", "app::details::parse"));
        assert!(glob("a*b*c", "abc"));
        assert!(glob("a*b*c", "aXbYbZc"));
        assert!(!glob("a*b*c", "aXcYb"));
        // The prefix and the suffix may not overlap.
        assert!(!glob("ab*ba", "aba"));
    }

    fn function(name: &str, enclosing: Option<FunctionId>) -> Function {
        Function {
            key: format!("k:{name}"),
            name: name.to_string(),
            qualified: format!("app::{name}"),
            signature: format!("{name}()"),
            kind: if enclosing.is_some() {
                FunctionKind::Lambda
            } else {
                FunctionKind::Free
            },
            module: 0,
            location: Location::default(),
            visibility: Visibility::Public,
            is_virtual: false,
            has_body: true,
            enclosing,
            overridden_by: Vec::new(),
        }
    }

    fn call(caller: FunctionId, callee: FunctionId) -> Call {
        Call {
            caller,
            callee,
            kind: CallKind::Direct,
            site: Location::default(),
            via: None,
        }
    }

    fn slot(
        name: &str,
        kind: SlotKind,
        owner: Option<FunctionId>,
        targets: Vec<FunctionId>,
    ) -> Slot {
        Slot {
            key: format!("s:{name}"),
            name: name.to_string(),
            kind,
            location: None,
            owner,
            targets,
        }
    }

    /// main → save → to_json (with a lambda inside), handler → load; main
    /// stores &to_json and &load in a global and calls through it.
    fn program() -> Program {
        Program {
            modules: vec![Module {
                path: String::new(),
                files: Vec::new(),
            }],
            functions: vec![
                function("main", None),    // 0
                function("save", None),    // 1
                function("to_json", None), // 2
                function("λ", Some(2)),    // 3
                function("load", None),    // 4
            ],
            calls: vec![call(0, 1), call(1, 2), call(2, 3), call(0, 4)],
            slots: vec![
                slot("table", SlotKind::Global, None, vec![2, 4]),
                slot("table()", SlotKind::CallSite, Some(0), vec![2, 4]),
                slot("j", SlotKind::Parameter, Some(2), vec![4]),
            ],
            flows: vec![
                Flow {
                    from: FlowSource::Function(2),
                    to: 0,
                    site: None,
                },
                Flow {
                    from: FlowSource::Function(4),
                    to: 0,
                    site: None,
                },
                Flow {
                    from: FlowSource::Slot(0),
                    to: 1,
                    site: None,
                },
                Flow {
                    from: FlowSource::Slot(0),
                    to: 2,
                    site: None,
                },
            ],
            indirect_sites: vec![IndirectSite {
                caller: 0,
                slot: 1,
                kind: CallKind::FunctionPointer,
                site: Location::default(),
                text: "table()".into(),
                targets: vec![2, 4],
            }],
            ..Program::default()
        }
    }

    fn names(program: &Program) -> Vec<&str> {
        program.functions.iter().map(|f| f.name.as_str()).collect()
    }

    #[test]
    fn no_patterns_change_nothing() {
        let mut p = program();
        assert!(apply(&mut p, &[]).is_empty());
        assert_eq!(p.functions.len(), 5);
        assert_eq!(p.calls.len(), 4);
    }

    #[test]
    fn excluded_functions_leave_with_their_lambdas_calls_and_values() {
        let mut p = program();
        let matched = apply(&mut p, &["to_json".into(), "nothing_*".into()]);
        assert_eq!(matched, vec![1, 0]);
        assert_eq!(names(&p), vec!["main", "save", "load"]);
        let calls: Vec<(&str, &str)> = p
            .calls
            .iter()
            .map(|c| {
                (
                    p.functions[c.caller].name.as_str(),
                    p.functions[c.callee].name.as_str(),
                )
            })
            .collect();
        assert_eq!(calls, vec![("main", "save"), ("main", "load")]);
        // load (now 2) still flows into the table; to_json does not.
        assert_eq!(p.slots[0].targets, vec![2]);
        assert_eq!(p.slots[1].targets, vec![2]);
        assert_eq!(p.slots[1].owner, Some(0));
        // to_json's parameter holds nothing and belongs to no one.
        assert_eq!(p.slots[2].owner, None);
        assert!(p.slots[2].targets.is_empty());
        let flows: Vec<(FlowSource, usize)> = p.flows.iter().map(|f| (f.from, f.to)).collect();
        assert_eq!(
            flows,
            vec![(FlowSource::Function(2), 0), (FlowSource::Slot(0), 1)]
        );
        assert_eq!(p.indirect_sites[0].targets, vec![2]);
    }

    #[test]
    fn qualified_names_and_wildcards_match() {
        let mut p = program();
        assert_eq!(apply(&mut p, &["app::*o*".into()]), vec![2]);
        assert_eq!(names(&p), vec!["main", "save"]);
        assert!(p.indirect_sites[0].targets.is_empty());
    }

    #[test]
    fn excluding_a_caller_removes_its_indirect_calls() {
        let mut p = program();
        apply(&mut p, &["main".into()]);
        assert_eq!(names(&p), vec!["save", "to_json", "λ", "load"]);
        assert!(p.indirect_sites.is_empty());
        assert_eq!(p.functions[2].enclosing, Some(1));
        assert_eq!(p.calls.len(), 2);
    }
}
