//! Calls of project functions, function values, libraries and built-ins.

use super::builtins::{GETTERS, INSERTS, VALUE_METHODS, WRAPPERS, listed};
use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn call(&mut self, node: Node<'t>) -> Eval {
        let Some(function) = field(node, "function") else {
            return Eval::default();
        };
        let arguments = field(node, "arguments");
        let site_node = match function.kind() {
            "attribute" => field(function, "attribute").unwrap_or(function),
            "identifier" => function,
            _ => arguments.unwrap_or(function),
        };
        let site = self.loc(site_node);
        let mut positional = Vec::new();
        let mut keywords = Vec::new();
        if let Some(arguments) = arguments {
            if arguments.kind() == "generator_expression" {
                positional.push(arguments);
            } else {
                for argument in named(arguments) {
                    match argument.kind() {
                        "keyword_argument" => {
                            if let (Some(name), Some(value)) =
                                (field(argument, "name"), field(argument, "value"))
                            {
                                keywords.push((self.text(self.file, name).to_string(), value));
                            }
                        }
                        "dictionary_splat" => keywords.push(("**".to_string(), argument)),
                        _ => positional.push(argument),
                    }
                }
            }
        }
        let args = Args {
            positional,
            keywords,
        };
        if function.kind() == "identifier" && self.text(self.file, function) == "super" {
            let builtin = self.lookup("super");
            if builtin.tys == [Ty::Builtin("super".to_string())] {
                return self.super_call(&args);
            }
        }
        if function.kind() == "attribute"
            && let (Some(object), Some(attribute)) =
                (field(function, "object"), field(function, "attribute"))
        {
            let receiver = self.eval(object);
            let name = self.text(self.file, attribute);
            if receiver.tys.is_empty() {
                return self.unknown_method_call(&receiver, name, &args, site);
            }
            let callee = self.attribute_of(&receiver, name, Some(attribute));
            return self.call_value(node, callee, Some(&receiver), &args, site);
        }
        let callee = self.eval(function);
        self.call_value(node, callee, None, &args, site)
    }

    /// `super()`: the bases of the class of the method around.
    pub(super) fn super_call(&mut self, args: &Args<'t>) -> Eval {
        for &a in &args.positional {
            self.eval(a);
        }
        let mut owner = self.current_function();
        while let Some(f) = owner {
            if let Some(c) = self.funcs[f].class {
                let ty = Ty::Super(c, !self.funcs[f].is_classmethod);
                return Eval {
                    tys: vec![ty],
                    vals: Vec::new(),
                };
            }
            owner = self.funcs[f].enclosing;
        }
        Eval::default()
    }

    /// `x.name(…)` with nothing known about `x`.
    pub(super) fn unknown_method_call(
        &mut self,
        receiver: &Eval,
        name: &str,
        args: &Args<'t>,
        site: Loc,
    ) -> Eval {
        let (positional, keywords) = self.eval_args(args);
        let mut result = Eval::default();
        let candidates: Vec<FnId> = match self.methods_by_name.get(name) {
            // A name many classes define (`get`, `close`) says nothing.
            Some(methods)
                if methods.len() <= 8 && !listed(VALUE_METHODS, name) && !is_dunder(name) =>
            {
                methods.clone()
            }
            _ => Vec::new(),
        };
        if !candidates.is_empty() {
            let keys: Vec<String> = candidates
                .iter()
                .map(|&f| self.funcs[f].key.clone())
                .collect();
            for key in &keys {
                result.add(self.slot_eval(&format!("R|{key}")));
            }
            let args = flat_args(&positional, &keywords);
            self.record_call(Callee::Candidates { keys }, args, site, String::new());
        } else if result.is_empty() {
            if listed(INSERTS, name) {
                // Most likely a container: what goes in comes out of it.
                let mut values = Vec::new();
                for e in positional.iter().chain(keywords.iter().map(|(_, e)| e)) {
                    values.extend(e.vals.clone());
                }
                for slot in receiver.slots() {
                    self.mark_out_parameter(&slot);
                    self.flow(&slot, values.clone(), &site);
                }
            } else if listed(GETTERS, name) {
                result.vals.extend(receiver.vals.clone());
            }
            if self.record && !listed(VALUE_METHODS, name) {
                self.facts.unresolved_calls += 1;
            }
        }
        result
    }

    pub(super) fn eval_args(&mut self, args: &Args<'t>) -> (Vec<Eval>, Vec<(String, Eval)>) {
        let positional = args.positional.iter().map(|&a| self.eval(a)).collect();
        let keywords = args
            .keywords
            .iter()
            .map(|(name, a)| (name.clone(), self.eval(*a)))
            .collect();
        (positional, keywords)
    }

    pub(super) fn call_value(
        &mut self,
        node: Node<'t>,
        callee: Eval,
        receiver: Option<&Eval>,
        args: &Args<'t>,
        site: Loc,
    ) -> Eval {
        let holder = callee.vals.iter().any(|v| matches!(v, Val::Slot(_)));
        let project = callee.tys.iter().any(|t| {
            matches!(
                t,
                Ty::Function(_) | Ty::Unbound(_) | Ty::Method(..) | Ty::Class(_) | Ty::Instance(_)
            )
        });
        let library: Vec<Ty> = callee
            .tys
            .iter()
            .filter(|t| matches!(t, Ty::Lib(..) | Ty::LibValue(..) | Ty::Builtin(_)))
            .cloned()
            .collect();
        if !library.is_empty() && !project && !holder {
            return self.library_call_value(&library, receiver, args, &site);
        }
        let (positional, keywords) = self.eval_args(args);
        let mut result = Eval::default();
        for ty in &library {
            let (library, function) = library_function(ty);
            self.library_call(&library, &function, &site);
        }
        if holder {
            result.add(self.indirect(node, callee.vals.clone(), &positional, &keywords, site));
            for ty in &callee.tys {
                match ty {
                    Ty::Class(c) => add_tys(&mut result.tys, vec![Ty::Instance(*c)]),
                    Ty::Function(f) | Ty::Method(f, _) | Ty::Unbound(f) => {
                        let tys = self.returns(*f);
                        add_tys(&mut result.tys, tys);
                    }
                    _ => {}
                }
            }
            return result;
        }
        if callee.tys.is_empty() {
            if self.record {
                self.facts.unresolved_calls += 1;
            }
            return result;
        }
        for ty in &callee.tys {
            match ty {
                Ty::Function(f) => {
                    result.add(self.direct(*f, false, &positional, &keywords, false, &site))
                }
                Ty::Unbound(f) => {
                    result.add(self.direct(*f, false, &positional, &keywords, true, &site))
                }
                Ty::Method(f, dynamic) => {
                    result.add(self.direct(*f, *dynamic, &positional, &keywords, false, &site))
                }
                Ty::Class(c) => result.add(self.construct(*c, &positional, &keywords, &site)),
                Ty::Instance(c) => {
                    if let Some(f) = self.find_method(*c, "__call__") {
                        result.add(self.direct(f, true, &positional, &keywords, false, &site));
                    }
                }
                _ => {}
            }
        }
        result
    }

    pub(super) fn returns(&self, f: FnId) -> Vec<Ty> {
        self.slot_tys
            .get(&format!("R|{}", self.funcs[f].key))
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn direct(
        &mut self,
        f: FnId,
        dynamic: bool,
        positional: &[Eval],
        keywords: &[(String, Eval)],
        drop_first: bool,
        site: &Loc,
    ) -> Eval {
        let args = self.map_args(f, positional, keywords, drop_first);
        let key = self.funcs[f].key.clone();
        self.record_call(
            Callee::Direct {
                key: key.clone(),
                dynamic,
            },
            args,
            site.clone(),
            String::new(),
        );
        self.slot_eval(&format!("R|{key}"))
    }

    pub(super) fn construct(
        &mut self,
        c: ClassId,
        positional: &[Eval],
        keywords: &[(String, Eval)],
        site: &Loc,
    ) -> Eval {
        if let Some(init) = self.find_method(c, "__init__") {
            self.direct(init, false, positional, keywords, false, site);
        }
        Eval {
            tys: vec![Ty::Instance(c)],
            vals: self
                .find_method(c, "__call__")
                .map(|f| Val::Func(self.funcs[f].key.clone()))
                .into_iter()
                .collect(),
        }
    }

    /// Argument values per parameter of `f`.
    pub(super) fn map_args(
        &self,
        f: FnId,
        positional: &[Eval],
        keywords: &[(String, Eval)],
        drop_first: bool,
    ) -> Vec<Vec<Val>> {
        let params = &self.funcs[f].params;
        let mut out = vec![Vec::new(); params.len()];
        let args = params.iter().position(|p| p.kind == ParamKind::Args);
        let kwargs = params.iter().position(|p| p.kind == ParamKind::Kwargs);
        for (i, e) in positional.iter().skip(usize::from(drop_first)).enumerate() {
            let index = match args {
                Some(a) if i >= a => a,
                _ => i,
            };
            if let Some(slot) = out.get_mut(index) {
                slot.extend(e.vals.iter().cloned());
            }
        }
        for (name, e) in keywords {
            let index = params
                .iter()
                .position(|p| p.kind == ParamKind::Plain && p.name == *name)
                .or(kwargs);
            if let Some(slot) = index.and_then(|i| out.get_mut(i)) {
                slot.extend(e.vals.iter().cloned());
            }
        }
        out
    }

    pub(super) fn indirect(
        &mut self,
        node: Node<'t>,
        through: Vec<Val>,
        positional: &[Eval],
        keywords: &[(String, Eval)],
        site: Loc,
    ) -> Eval {
        let result = Eval {
            tys: Vec::new(),
            vals: vec![Val::Slot(format!("X|{}", site.key()))],
        };
        let text = elide(&collapse(self.text(self.file, node)), 80);
        self.record_call(
            Callee::Indirect {
                through,
                kind: IndirectKind::Callable,
            },
            flat_args(positional, keywords),
            site,
            text,
        );
        result
    }

    /// A call of library functions or built-ins.
    pub(super) fn library_call_value(
        &mut self,
        callees: &[Ty],
        receiver: Option<&Eval>,
        args: &Args<'t>,
        site: &Loc,
    ) -> Eval {
        let (mut wrapper, mut calling, mut insert, mut getter) = (false, false, false, false);
        for ty in callees {
            let (library, function) = library_function(ty);
            self.library_call(&library, &function, site);
            let name = last_segment(&function);
            wrapper |= listed(WRAPPERS, name);
            match ty {
                Ty::Lib(..) => calling |= !listed(WRAPPERS, name),
                Ty::LibValue(..) => {
                    insert |= library == "std" && listed(INSERTS, name);
                    getter |= library == "std" && listed(GETTERS, name);
                    calling |= !(insert || getter || listed(WRAPPERS, name));
                }
                Ty::Builtin(builtin) => calling |= matches!(builtin.as_str(), "map" | "filter"),
                _ => {}
            }
        }
        let mut result = Eval::default();
        let mut handed = Vec::new();
        let arguments = args.positional.iter().map(|&a| (None, a));
        let keywords = args.keywords.iter().map(|(n, a)| (Some(n.as_str()), *a));
        for (keyword, argument) in arguments.chain(keywords).collect::<Vec<_>>() {
            let calls_it = keyword == Some("key") || (calling && !wrapper);
            if calls_it && argument.kind() == "lambda" {
                let e = self.folded(argument);
                result.vals.extend(e.vals);
                continue;
            }
            let e = self.eval(argument);
            if calls_it {
                self.handed_to_library(argument, &e);
            } else if wrapper {
                result.add(e);
            } else {
                handed.extend(e.vals.clone());
                if getter {
                    result.vals.extend(e.vals);
                }
            }
        }
        if let Some(receiver) = receiver {
            if insert {
                for slot in receiver.slots() {
                    self.mark_out_parameter(&slot);
                    self.flow(&slot, handed.clone(), site);
                }
            }
            if getter {
                result.vals.extend(receiver.vals.clone());
            }
        }
        for ty in callees {
            match ty {
                // Calling a library class makes an object of it.
                Ty::Lib(library, path) => {
                    let class = last_segment(path).starts_with(|c: char| c.is_ascii_uppercase());
                    let path = if class {
                        path.clone()
                    } else {
                        format!("{path}()")
                    };
                    add_tys(&mut result.tys, vec![Ty::LibValue(library.clone(), path)]);
                }
                Ty::LibValue(library, path) if !getter && !insert => {
                    let value = Ty::LibValue(library.clone(), format!("{path}()"));
                    add_tys(&mut result.tys, vec![value]);
                }
                _ => {}
            }
        }
        result
    }

    /// A value handed to a library that may call it: a project function is
    /// called on the current function's behalf; function values held in a
    /// variable make an indirect call.
    pub(super) fn handed_to_library(&mut self, argument: Node<'t>, e: &Eval) {
        let site = self.loc(argument);
        if e.vals.iter().any(|v| matches!(v, Val::Slot(_))) {
            // Only what may be a function: a value passed along is mostly data.
            let callable = e.vals.iter().any(|v| matches!(v, Val::Func(_)))
                || e.tys.iter().any(|t| {
                    matches!(
                        t,
                        Ty::Function(_) | Ty::Unbound(_) | Ty::Method(..) | Ty::Callable
                    )
                });
            if callable {
                let text = elide(&collapse(self.text(self.file, argument)), 80);
                let kind = IndirectKind::Callable;
                let callee = Callee::Indirect {
                    through: e.vals.clone(),
                    kind,
                };
                self.record_call(callee, Vec::new(), site, text);
            }
            return;
        }
        let mut called: Vec<(String, bool)> = Vec::new();
        for ty in &e.tys {
            let (f, dynamic) = match ty {
                Ty::Function(f) | Ty::Unbound(f) => (*f, false),
                Ty::Method(f, dynamic) => (*f, *dynamic),
                Ty::Class(c) => match self.find_method(*c, "__init__") {
                    Some(f) => (f, false),
                    None => continue,
                },
                _ => continue,
            };
            called.push((self.funcs[f].key.clone(), dynamic));
        }
        for v in &e.vals {
            if let Val::Func(key) = v
                && key.contains("@λ")
            {
                called.push((key.clone(), false));
            }
        }
        for (key, dynamic) in called {
            let callee = Callee::Direct { key, dynamic };
            self.record_call(callee, Vec::new(), site.clone(), String::new());
        }
    }
}

pub(super) struct Args<'t> {
    pub(super) positional: Vec<Node<'t>>,
    pub(super) keywords: Vec<(String, Node<'t>)>,
}

/// Argument values by position, keywords after.
pub(super) fn flat_args(positional: &[Eval], keywords: &[(String, Eval)]) -> Vec<Vec<Val>> {
    positional
        .iter()
        .chain(keywords.iter().map(|(_, e)| e))
        .map(|e| e.vals.clone())
        .collect()
}

/// The library and library function a callee type names.
pub(super) fn library_function(ty: &Ty) -> (String, String) {
    match ty {
        Ty::Lib(library, path) | Ty::LibValue(library, path) => (library.clone(), path.clone()),
        Ty::Builtin(name) => ("std".to_string(), name.clone()),
        _ => ("std".to_string(), String::new()),
    }
}

pub(super) fn elide(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max - 1).collect::<String>())
    }
}
