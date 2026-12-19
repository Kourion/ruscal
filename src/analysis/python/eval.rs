//! Expressions: what types and function values they may have. Type
//! annotations are expressions evaluated without recording anything.

use super::record::fn_fact;
use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn eval(&mut self, node: Node<'t>) -> Eval {
        match node.kind() {
            "identifier" => {
                let name = self.text(self.file, node);
                self.lookup(name)
            }
            "attribute" => {
                let Some(object) = field(node, "object") else {
                    return Eval::default();
                };
                let receiver = self.eval(object);
                let Some(attribute) = field(node, "attribute") else {
                    return Eval::default();
                };
                let name = self.text(self.file, attribute);
                self.attribute_of(&receiver, name, Some(attribute))
            }
            "call" => self.call(node),
            "subscript" => {
                let container = match field(node, "value") {
                    Some(value) => self.eval(value),
                    None => Eval::default(),
                };
                for index in fields(node, "subscript") {
                    self.eval(index);
                }
                // A container stands for what it holds.
                container
            }
            "parenthesized_expression"
            | "await"
            | "list_splat"
            | "dictionary_splat"
            | "parenthesized_list_splat"
            | "keyword_argument"
            | "expression_statement"
            | "list"
            | "tuple"
            | "set"
            | "expression_list"
            | "pattern_list"
            | "boolean_operator" => {
                let mut e = Eval::default();
                for child in named(node) {
                    if node.kind() == "keyword_argument" && Some(child) == field(node, "name") {
                        continue;
                    }
                    e.add(self.eval(child));
                }
                e
            }
            "dictionary" => {
                let mut items = Eval::default();
                for child in named(node) {
                    match child.kind() {
                        "pair" => {
                            if let Some(key) = field(child, "key") {
                                self.eval(key);
                            }
                            if let Some(value) = field(child, "value") {
                                items.add(self.eval(value));
                            }
                        }
                        _ => items.add(self.eval(child)),
                    }
                }
                items
            }
            "list_comprehension"
            | "set_comprehension"
            | "generator_expression"
            | "dictionary_comprehension" => self.comprehension(node),
            "lambda" => self.lambda(node),
            "conditional_expression" => {
                let children = named(node);
                let mut e = Eval::default();
                for (i, child) in children.into_iter().enumerate() {
                    let value = self.eval(child);
                    if i != 1 {
                        e.add(value);
                    }
                }
                e
            }
            "binary_operator" => {
                let left = field(node, "left")
                    .map(|l| self.eval(l))
                    .unwrap_or_default();
                let right = field(node, "right")
                    .map(|r| self.eval(r))
                    .unwrap_or_default();
                if field(node, "operator").is_some_and(|o| o.kind() == "+") {
                    let mut e = left;
                    e.add(right);
                    e
                } else {
                    Eval::default()
                }
            }
            "named_expression" => {
                let e = match field(node, "value") {
                    Some(v) => self.eval(v),
                    None => Eval::default(),
                };
                if let Some(name) = field(node, "name") {
                    self.assign(name, &e);
                }
                e
            }
            "string" | "concatenated_string" => {
                self.interpolations(node);
                Eval::default()
            }
            "yield" => {
                let mut e = Eval::default();
                for child in named(node) {
                    e.add(self.eval(child));
                }
                self.returned(e, node);
                Eval::default()
            }
            "true" | "false" | "none" | "ellipsis" | "comment" | "escape_sequence" => {
                Eval::default()
            }
            "function_definition" | "class_definition" | "decorated_definition" => {
                // Inside a syntax error.
                self.walk(node);
                Eval::default()
            }
            _ => {
                for child in named(node) {
                    self.walk(child);
                }
                Eval::default()
            }
        }
    }

    pub(super) fn interpolations(&mut self, node: Node<'t>) {
        for child in named(node) {
            match child.kind() {
                "interpolation" => {
                    if let Some(expression) = field(child, "expression") {
                        self.eval(expression);
                    }
                }
                "string" => self.interpolations(child),
                _ => {}
            }
        }
    }

    pub(super) fn comprehension(&mut self, node: Node<'t>) -> Eval {
        for child in named(node) {
            match child.kind() {
                "for_in_clause" => {
                    let mut items = Eval::default();
                    for right in fields(child, "right") {
                        let e = self.eval(right);
                        items.add(e);
                    }
                    if let Some(left) = field(child, "left") {
                        self.assign(left, &items);
                    }
                }
                "if_clause" => {
                    for condition in named(child) {
                        self.eval(condition);
                    }
                }
                _ => {}
            }
        }
        match field(node, "body") {
            Some(body) if body.kind() == "pair" => {
                if let Some(key) = field(body, "key") {
                    self.eval(key);
                }
                field(body, "value")
                    .map(|v| self.eval(v))
                    .unwrap_or_default()
            }
            Some(body) => self.eval(body),
            None => Eval::default(),
        }
    }

    pub(super) fn lambda_params(&self, node: Node<'t>) -> Vec<(String, Option<Node<'t>>, Loc)> {
        let Some(parameters) = field(node, "parameters") else {
            return Vec::new();
        };
        named(parameters)
            .into_iter()
            .filter_map(|p| {
                let param = self.param(self.file, p)?;
                Some((param.name, param.default, param.loc))
            })
            .collect()
    }

    pub(super) fn lambda(&mut self, node: Node<'t>) -> Eval {
        let Some(owner) = self.owners.last() else {
            return Eval::default();
        };
        let loc = self.loc(node);
        let key = format!(
            "{}@λ{}:{}",
            owner.key,
            i64::from(loc.line) - i64::from(owner.line),
            loc.column
        );
        let enclosing = owner.key.clone();
        let params = self.lambda_params(node);
        if self.record && self.lambdas.insert(key.clone()) {
            let file_name = loc.file.rsplit('/').next().unwrap_or(&loc.file).to_string();
            let signature = field(node, "parameters")
                .map(|p| collapse(self.text(self.file, p)))
                .unwrap_or_default();
            let signature = format!("lambda {signature}").trim_end().to_string();
            let qualified = format!("λ@{file_name}:{}", loc.line);
            self.facts.functions.push(FnFact {
                enclosing: Some(enclosing),
                ..fn_fact(&key, "λ", &qualified, &signature, FnKind::Lambda, &loc)
            });
            for (i, (name, _, param_loc)) in params.iter().enumerate() {
                self.declare_slot(SlotFact {
                    key: format!("P|{key}|{i}"),
                    name: name.clone(),
                    kind: SlotKindFact::Parameter,
                    loc: param_loc.clone(),
                    owner: Some(key.clone()),
                });
            }
        }
        for (i, (_, default, _)) in params.iter().enumerate() {
            if let Some(default) = default {
                let e = self.eval(*default);
                let slot = format!("P|{key}|{i}");
                self.flow(&slot, e.vals, &loc);
            }
        }
        self.frames.push(Frame::Lambda {
            key: key.clone(),
            params: params.into_iter().map(|(n, ..)| n).collect(),
        });
        self.owners.push(Owner {
            key: key.clone(),
            line: loc.line,
        });
        if let Some(body) = field(node, "body") {
            let e = self.eval(body);
            let result = format!("R|{key}");
            self.add_slot_tys(&result, e.tys);
            self.flow(&result, e.vals, &loc);
        }
        self.owners.pop();
        self.frames.pop();
        Eval {
            tys: Vec::new(),
            vals: vec![Val::Func(key)],
        }
    }

    /// A lambda handed to a library: its body runs as part of the current
    /// function.
    pub(super) fn folded(&mut self, node: Node<'t>) -> Eval {
        let params = self.lambda_params(node);
        for (_, default, _) in &params {
            if let Some(default) = default {
                self.eval(*default);
            }
        }
        self.frames.push(Frame::Folded {
            params: params.into_iter().map(|(n, ..)| n).collect(),
        });
        let e = field(node, "body")
            .map(|b| self.eval(b))
            .unwrap_or_default();
        self.frames.pop();
        e
    }

    /// The attribute `name` of a value.
    pub(super) fn attribute_of(
        &mut self,
        receiver: &Eval,
        name: &str,
        site: Option<Node<'t>>,
    ) -> Eval {
        let mut e = Eval::default();
        for ty in receiver.tys.clone() {
            e.add(self.member(&ty, name, site));
        }
        e
    }

    pub(super) fn member(&mut self, ty: &Ty, name: &str, site: Option<Node<'t>>) -> Eval {
        let one = |ty: Ty| Eval {
            tys: vec![ty],
            vals: Vec::new(),
        };
        match ty {
            Ty::Module(m) => self.module_member(*m, name, 0),
            Ty::Package(p) => {
                let dotted = format!("{p}.{name}");
                match self.by_dotted.get(&dotted) {
                    Some(&m) => one(Ty::Module(m)),
                    None if self.packages.contains(&dotted) => one(Ty::Package(dotted)),
                    None => Eval::default(),
                }
            }
            &Ty::Class(c) | &Ty::Instance(c) => {
                let instance = matches!(ty, Ty::Instance(_));
                let Some(f) = self.find_method(c, name) else {
                    return match self.attr_owner(c, name) {
                        Some(owner) => {
                            let key = self.declare_field(owner, name);
                            self.slot_eval(&key)
                        }
                        None => Eval::default(),
                    };
                };
                let func = &self.funcs[f];
                let key = func.key.clone();
                if func.is_property {
                    // Reading a property calls it.
                    if let (true, Some(site)) = (instance, site) {
                        let loc = self.loc(site);
                        let callee = Callee::Direct {
                            key: key.clone(),
                            dynamic: true,
                        };
                        self.record_call(callee, Vec::new(), loc, String::new());
                    }
                    return if instance {
                        self.slot_eval(&format!("R|{key}"))
                    } else {
                        Eval::default()
                    };
                }
                let ty = if func.is_static {
                    Ty::Function(f)
                } else if func.is_classmethod {
                    Ty::Method(f, false)
                } else if instance {
                    Ty::Method(f, true)
                } else {
                    Ty::Unbound(f)
                };
                let mut vals = vec![Val::Func(key)];
                if instance {
                    // Overrides in subclasses of the object's class.
                    for &o in self.overriders.get(&f).into_iter().flatten() {
                        let class = self.funcs[o].class.unwrap_or(c);
                        if self.classes[class].mro.contains(&c) {
                            vals.push(Val::Func(self.funcs[o].key.clone()));
                        }
                    }
                }
                Eval {
                    tys: vec![ty],
                    vals,
                }
            }
            Ty::Super(c, instance) => {
                let mro = self.classes[*c].mro.clone();
                let Some(f) = mro[1..]
                    .iter()
                    .find_map(|&k| self.classes[k].methods.get(name).copied())
                else {
                    return Eval::default();
                };
                let func = &self.funcs[f];
                let ty = if func.is_static || !*instance && !func.is_classmethod {
                    Ty::Function(f)
                } else {
                    Ty::Method(f, false)
                };
                Eval {
                    tys: vec![ty],
                    vals: vec![Val::Func(func.key.clone())],
                }
            }
            Ty::Lib(library, path) => one(Ty::Lib(library.clone(), format!("{path}.{name}"))),
            Ty::LibValue(library, path) => {
                one(Ty::LibValue(library.clone(), format!("{path}.{name}")))
            }
            Ty::Function(_) | Ty::Unbound(_) | Ty::Method(..) | Ty::Builtin(_) | Ty::Callable => {
                Eval::default()
            }
        }
    }

    pub(super) fn assign(&mut self, target: Node<'t>, e: &Eval) {
        let loc = self.loc(target);
        match target.kind() {
            "identifier" => {
                let name = self.text(self.file, target);
                if let Some(slot) = self.name_slot(name, &loc) {
                    self.add_slot_tys(&slot, e.tys.clone());
                    self.flow(&slot, e.vals.clone(), &loc);
                }
            }
            "attribute" => {
                let Some(object) = field(target, "object") else {
                    return;
                };
                let Some(attribute) = field(target, "attribute") else {
                    return;
                };
                let receiver = self.eval(object);
                let name = self.text(self.file, attribute);
                for slot in self.attribute_slots(&receiver, name, &loc) {
                    self.add_slot_tys(&slot, e.tys.clone());
                    self.flow(&slot, e.vals.clone(), &loc);
                }
            }
            "subscript" => {
                let container = match field(target, "value") {
                    Some(value) => self.eval(value),
                    None => Eval::default(),
                };
                for index in fields(target, "subscript") {
                    self.eval(index);
                }
                for slot in container.slots() {
                    self.mark_out_parameter(&slot);
                    self.flow(&slot, e.vals.clone(), &loc);
                }
            }
            "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "tuple"
            | "list"
            | "expression_list"
            | "parenthesized_expression" => {
                for child in named(target) {
                    self.assign(child, e);
                }
            }
            "list_splat_pattern" | "list_splat" | "as_pattern_target" => {
                for child in named(target) {
                    self.assign(child, e);
                }
            }
            _ => {
                self.eval(target);
            }
        }
    }

    /// The slots assigning `receiver.name` stores into.
    pub(super) fn attribute_slots(
        &mut self,
        receiver: &Eval,
        name: &str,
        site: &Loc,
    ) -> Vec<String> {
        let mut out = Vec::new();
        for ty in &receiver.tys {
            match ty {
                Ty::Instance(c) | Ty::Class(c) => {
                    let owner = match self.attr_owner(*c, name) {
                        Some(owner) => owner,
                        None => {
                            self.extra_attrs.insert((*c, name.to_string()));
                            *c
                        }
                    };
                    out.push(self.declare_field(owner, name));
                }
                Ty::Module(m) => out.push(self.declare_global(*m, name, site)),
                _ => {}
            }
        }
        out.dedup();
        out
    }

    /// The types an annotation names: the classes named, and for a generic
    /// container (`list[Stove]`, `Optional["Oven"]`) those of its parameters.
    pub(super) fn annotation(
        &mut self,
        file: FileId,
        enclosing: Option<FnId>,
        node: Node<'t>,
    ) -> Vec<Ty> {
        let mut out = Vec::new();
        match node.kind() {
            "string" => {
                // A forward reference: every dotted name in it.
                let text = self
                    .text(file, node)
                    .trim_matches(|c| c == '"' || c == '\'');
                for name in text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')) {
                    if !name.is_empty() {
                        add_tys(&mut out, self.dotted_instance(file, enclosing, name));
                    }
                }
            }
            "identifier" | "attribute" => {
                if last_segment(self.text(file, node)) == "Callable" {
                    return vec![Ty::Callable];
                }
                out = instances(self.static_eval(file, enclosing, None, node).tys);
            }
            "generic_type" | "subscript" => {
                let children = named(node);
                let (base, params) = if node.kind() == "subscript" {
                    (field(node, "value"), fields(node, "subscript"))
                } else {
                    let params = children.iter().find(|c| c.kind() == "type_parameter");
                    (
                        children.first().copied(),
                        params.map(|p| named(*p)).unwrap_or_default(),
                    )
                };
                let Some(base) = base else { return out };
                let name = last_segment(self.text(file, base));
                if matches!(name, "Callable" | "Literal") {
                    return if name == "Callable" {
                        vec![Ty::Callable]
                    } else {
                        out
                    };
                }
                out = instances(self.static_eval(file, enclosing, None, base).tys);
                if !out.is_empty() {
                    return out;
                }
                for param in params {
                    add_tys(&mut out, self.annotation(file, enclosing, param));
                }
                if matches!(name, "type" | "Type") {
                    out = out
                        .into_iter()
                        .filter_map(|t| match t {
                            Ty::Instance(c) => Some(Ty::Class(c)),
                            _ => None,
                        })
                        .collect();
                }
            }
            _ => {
                for child in named(node) {
                    add_tys(&mut out, self.annotation(file, enclosing, child));
                }
            }
        }
        out
    }

    pub(super) fn dotted_instance(
        &mut self,
        file: FileId,
        enclosing: Option<FnId>,
        dotted: &str,
    ) -> Vec<Ty> {
        let mut parts = dotted.split('.');
        let Some(first) = parts.next() else {
            return Vec::new();
        };
        let saved = self.enter(file, enclosing, None);
        let mut current = self.lookup(first.trim());
        for part in parts {
            current = self.attribute_of(&current, part.trim(), None);
        }
        self.leave(saved);
        instances(current.tys)
    }

    /// Evaluates `node` with nothing recorded, in the scope of `file`, the
    /// function `enclosing` and the class `class`.
    pub(super) fn static_eval(
        &mut self,
        file: FileId,
        enclosing: Option<FnId>,
        class: Option<ClassId>,
        node: Node<'t>,
    ) -> Eval {
        let saved = self.enter(file, enclosing, class);
        let record = std::mem::replace(&mut self.record, false);
        let out = self.eval(node);
        self.record = record;
        self.leave(saved);
        out
    }
}

/// Objects of the classes in `tys`.
fn instances(tys: Vec<Ty>) -> Vec<Ty> {
    tys.into_iter()
        .filter_map(|t| match t {
            Ty::Class(c) => Some(Ty::Instance(c)),
            Ty::Lib(library, path) => Some(Ty::LibValue(library, path)),
            _ => None,
        })
        .collect()
}
