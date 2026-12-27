//! Walking statements: assignments, returns, loops, definitions and decorators.

use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn walk_all(&mut self) {
        for file in 0..self.files.len() {
            let saved = self.enter(file, None, None);
            let root = self.files[file].root;
            self.walk(root);
            self.leave(saved);
        }
        for f in 0..self.funcs.len() {
            let file = self.funcs[f].file;
            let saved = self.enter(file, Some(f), None);
            if self.record {
                let key = self.funcs[f].key.clone();
                for (i, param) in self.funcs[f].params.iter().enumerate() {
                    let slot = SlotFact {
                        key: format!("P|{key}|{i}"),
                        name: param.name.clone(),
                        kind: SlotKindFact::Parameter,
                        loc: param.loc.clone(),
                        owner: Some(key.clone()),
                    };
                    if self.slots.insert(slot.key.clone()) {
                        self.facts.slots.push(slot);
                    }
                }
            }
            if let Some(body) = field(self.funcs[f].node, "body") {
                self.walk(body);
            }
            self.leave(saved);
        }
    }

    /// The function the code being walked belongs to (not a lambda).
    pub(super) fn current_function(&self) -> Option<FnId> {
        self.frames.iter().rev().find_map(|f| match f {
            Frame::Function(f) => Some(*f),
            _ => None,
        })
    }

    pub(super) fn walk(&mut self, node: Node<'t>) {
        match node.kind() {
            "expression_statement" => {
                for child in named(node) {
                    self.statement_expression(child);
                }
            }
            "assignment" | "augmented_assignment" => self.statement_expression(node),
            "return_statement" => {
                if let Some(value) = named(node).into_iter().next() {
                    let e = self.eval(value);
                    self.returned(e, node);
                }
            }
            "for_statement" => {
                let items = match field(node, "right") {
                    Some(right) => self.eval(right),
                    None => Eval::default(),
                };
                if let Some(left) = field(node, "left") {
                    self.assign(left, &items);
                }
                if let Some(body) = field(node, "body") {
                    self.walk(body);
                }
                if let Some(alternative) = field(node, "alternative") {
                    self.walk(alternative);
                }
            }
            "with_statement" => {
                for child in named(node) {
                    match child.kind() {
                        "with_clause" => {
                            for item in named(child) {
                                self.with_item(item);
                            }
                        }
                        "block" => self.walk(child),
                        _ => {}
                    }
                }
            }
            "function_definition" => self.define_function(node, Vec::new()),
            "class_definition" => self.define_class(node, Vec::new()),
            "decorated_definition" => {
                let decorators: Vec<Node<'t>> = named(node)
                    .into_iter()
                    .filter(|c| c.kind() == "decorator")
                    .collect();
                if let Some(definition) = field(node, "definition") {
                    match definition.kind() {
                        "function_definition" => self.define_function(definition, decorators),
                        "class_definition" => self.define_class(definition, decorators),
                        _ => {}
                    }
                }
            }
            "import_statement"
            | "import_from_statement"
            | "future_import_statement"
            | "global_statement"
            | "nonlocal_statement"
            | "pass_statement"
            | "break_statement"
            | "continue_statement"
            | "type_alias_statement"
            | "comment" => {}
            _ => {
                self.eval(node);
            }
        }
    }

    pub(super) fn with_item(&mut self, item: Node<'t>) {
        let Some(value) = field(item, "value").or_else(|| named(item).into_iter().next()) else {
            return;
        };
        if value.kind() == "as_pattern" {
            let children = named(value);
            let e = match children.first() {
                Some(expression) => self.eval(*expression),
                None => Eval::default(),
            };
            if let Some(alias) = field(value, "alias") {
                self.assign(alias, &e);
            }
        } else {
            self.eval(value);
        }
    }

    pub(super) fn statement_expression(&mut self, node: Node<'t>) {
        match node.kind() {
            "assignment" => {
                let mut targets = Vec::new();
                let mut current = node;
                let mut annotation = None;
                loop {
                    if let Some(left) = field(current, "left") {
                        targets.push(left);
                    }
                    if annotation.is_none() {
                        annotation = field(current, "type");
                    }
                    match field(current, "right") {
                        Some(right) if right.kind() == "assignment" => current = right,
                        _ => break,
                    }
                }
                let right = field(current, "right");
                let mut e = match right {
                    Some(right) => self.eval(right),
                    None => Eval::default(),
                };
                if let Some(annotation) = annotation {
                    let enclosing = self.current_function();
                    let file = self.file;
                    let tys = self.annotation(file, enclosing, annotation);
                    add_tys(&mut e.tys, tys);
                }
                for target in targets {
                    self.assign(target, &e);
                }
            }
            "augmented_assignment" => {
                let e = match field(node, "right") {
                    Some(right) => self.eval(right),
                    None => Eval::default(),
                };
                if let Some(left) = field(node, "left") {
                    self.assign(left, &e);
                }
            }
            _ => {
                self.eval(node);
            }
        }
    }

    pub(super) fn returned(&mut self, e: Eval, site: Node<'t>) {
        let Some(owner) = self.owners.last() else {
            return;
        };
        if self.files[self.file].init_key == owner.key {
            return;
        }
        let key = format!("R|{}", owner.key);
        let loc = self.loc(site);
        self.add_slot_tys(&key, e.tys);
        self.flow(&key, e.vals, &loc);
    }

    /// Evaluates decorators: a project function used as one is called with
    /// what it decorates (`function`, a key), a library one is a library call.
    pub(super) fn decorate(&mut self, decorators: Vec<Node<'t>>, function: Option<&str>) {
        for decorator in decorators {
            let Some(expression) = named(decorator).into_iter().next() else {
                continue;
            };
            let e = self.eval(expression);
            let site = self.loc(expression);
            for ty in e.tys {
                match ty {
                    Ty::Function(g) | Ty::Method(g, _) => {
                        let mut args = vec![Vec::new(); self.funcs[g].params.len().max(1)];
                        args[0].extend(function.map(|key| Val::Func(key.to_string())));
                        let key = self.funcs[g].key.clone();
                        let callee = Callee::Direct {
                            key,
                            dynamic: false,
                        };
                        self.record_call(callee, args, site.clone(), String::new());
                    }
                    Ty::Lib(library, path) if expression.kind() != "call" => {
                        self.library_call(&library, &path, &site);
                    }
                    Ty::Builtin(name)
                        if !matches!(
                            name.as_str(),
                            "staticmethod" | "classmethod" | "property"
                        ) =>
                    {
                        self.library_call("std", &name, &site);
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn define_function(&mut self, node: Node<'t>, decorators: Vec<Node<'t>>) {
        let Some(&f) = self.fn_of_node.get(&(self.file, node.id())) else {
            // An `@overload`: its decorators still run.
            return self.decorate(decorators, None);
        };
        let key = self.funcs[f].key.clone();
        self.decorate(decorators, Some(&key));
        let defaults: Vec<(usize, Node<'t>)> = self.funcs[f]
            .params
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some((i, p.default?)))
            .collect();
        for (i, default) in defaults {
            let e = self.eval(default);
            let slot = format!("P|{key}|{i}");
            let loc = self.loc(default);
            self.add_slot_tys(&slot, e.tys);
            self.flow(&slot, e.vals, &loc);
        }
    }

    pub(super) fn define_class(&mut self, node: Node<'t>, decorators: Vec<Node<'t>>) {
        self.decorate(decorators, None);
        if let Some(superclasses) = field(node, "superclasses") {
            for base in named(superclasses) {
                self.eval(base);
            }
        }
        if let (Some(&c), Some(body)) = (
            self.class_of_node.get(&(self.file, node.id())),
            field(node, "body"),
        ) {
            self.frames.push(Frame::Class(c));
            self.walk(body);
            self.frames.pop();
        }
    }

    pub(super) fn enter(
        &mut self,
        file: FileId,
        enclosing: Option<FnId>,
        class: Option<ClassId>,
    ) -> (FileId, Vec<Frame>, Vec<Owner>) {
        let mut frames = vec![Frame::Module(file)];
        let mut chain = Vec::new();
        let mut e = enclosing;
        while let Some(f) = e {
            chain.push(f);
            e = self.funcs[f].enclosing;
        }
        frames.extend(chain.into_iter().rev().map(Frame::Function));
        frames.extend(class.map(Frame::Class));
        let owner = match enclosing {
            Some(f) => Owner {
                key: self.funcs[f].key.clone(),
                line: self.funcs[f].loc.line,
            },
            None => Owner {
                key: self.files[file].init_key.clone(),
                line: 1,
            },
        };
        (
            std::mem::replace(&mut self.file, file),
            std::mem::replace(&mut self.frames, frames),
            std::mem::replace(&mut self.owners, vec![owner]),
        )
    }

    pub(super) fn leave(&mut self, saved: (FileId, Vec<Frame>, Vec<Owner>)) {
        (self.file, self.frames, self.owners) = saved;
    }
}
