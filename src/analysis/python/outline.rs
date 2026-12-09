//! The first look at every file: functions, classes, parameters, assigned names and `__all__`.

use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn outline(&mut self) {
        for file in 0..self.files.len() {
            let root = self.files[file].root;
            let prefix = self.files[file].dotted.clone();
            self.outline_children(file, root, Scope::Module, &prefix, None);
            if root.has_error()
                && let Some((node, missing)) = first_error(root)
            {
                let message = if missing {
                    format!("syntax error: missing {}", node.kind())
                } else {
                    "syntax error".to_string()
                };
                let loc = self.loc_in(file, node);
                self.facts.diagnostics.push((Some(loc), message));
            }
        }
        for (f, func) in self.funcs.iter().enumerate() {
            if func.class.is_some() && !is_dunder(&func.name_only()) {
                self.methods_by_name
                    .entry(func.name_only())
                    .or_default()
                    .push(f);
            }
        }
        self.exported = (0..self.files.len()).map(|f| self.exports(f, 0)).collect();
    }

    pub(super) fn outline_children(
        &mut self,
        file: FileId,
        node: Node<'t>,
        scope: Scope,
        prefix: &str,
        enclosing: Option<FnId>,
    ) {
        for child in named(node) {
            self.outline_node(file, child, scope, prefix, enclosing);
        }
    }

    pub(super) fn outline_node(
        &mut self,
        file: FileId,
        node: Node<'t>,
        scope: Scope,
        prefix: &str,
        enclosing: Option<FnId>,
    ) {
        match node.kind() {
            "function_definition" => {
                self.outline_function(file, node, Vec::new(), scope, prefix, enclosing)
            }
            "class_definition" => {
                self.outline_class(file, node, Vec::new(), scope, prefix, enclosing)
            }
            "decorated_definition" => {
                let decorators: Vec<Node<'t>> = named(node)
                    .into_iter()
                    .filter(|c| c.kind() == "decorator")
                    .collect();
                if let Some(definition) = field(node, "definition") {
                    for decorator in &decorators {
                        self.outline_children(file, *decorator, scope, prefix, enclosing);
                    }
                    match definition.kind() {
                        "function_definition" => self.outline_function(
                            file, definition, decorators, scope, prefix, enclosing,
                        ),
                        "class_definition" => self
                            .outline_class(file, definition, decorators, scope, prefix, enclosing),
                        _ => {}
                    }
                }
            }
            "lambda" => {}
            "import_statement" | "import_from_statement" => self.outline_import(file, node, scope),
            "global_statement" | "nonlocal_statement" => {
                if let Scope::Function(f) = scope {
                    let global = node.kind() == "global_statement";
                    for name in named(node) {
                        let name = self.text(file, name).to_string();
                        if global {
                            self.funcs[f].globals.insert(name.clone());
                            self.files[file].assigned.insert(name);
                        } else {
                            self.funcs[f].nonlocals.insert(name);
                        }
                    }
                }
            }
            "assignment" => {
                let mut targets = Vec::new();
                let mut current = node;
                loop {
                    if let Some(left) = field(current, "left") {
                        targets.push(left);
                    }
                    match field(current, "right") {
                        Some(right) if right.kind() == "assignment" => current = right,
                        Some(right) => {
                            self.outline_node(file, right, scope, prefix, enclosing);
                            break;
                        }
                        None => break,
                    }
                }
                for target in &targets {
                    self.declare(file, *target, scope);
                }
                let annotation = field(node, "type");
                if let (Scope::Class(c), Some(annotation), [target]) =
                    (scope, annotation, targets.as_slice())
                    && target.kind() == "identifier"
                {
                    let name = self.text(file, *target).to_string();
                    self.classes[c].annotations.push((name, annotation));
                }
                if matches!(scope, Scope::Module)
                    && let [target] = targets.as_slice()
                    && self.text(file, *target) == "__all__"
                    && let Some(right) = field(current, "right")
                {
                    let parts = self.all_parts(file, right);
                    self.files[file].all = Some(parts);
                }
            }
            "augmented_assignment" => {
                if let Some(left) = field(node, "left") {
                    self.declare(file, left, scope);
                    if matches!(scope, Scope::Module)
                        && self.text(file, left) == "__all__"
                        && let Some(right) = field(node, "right")
                    {
                        let parts = self.all_parts(file, right);
                        self.files[file]
                            .all
                            .get_or_insert_with(Vec::new)
                            .extend(parts);
                    }
                }
                if let Some(right) = field(node, "right") {
                    self.outline_node(file, right, scope, prefix, enclosing);
                }
            }
            "for_statement" | "for_in_clause" => {
                if let Some(left) = field(node, "left") {
                    self.declare(file, left, scope);
                }
                self.outline_children(file, node, scope, prefix, enclosing);
            }
            "as_pattern" => {
                if let Some(alias) = field(node, "alias") {
                    self.declare(file, alias, scope);
                }
                self.outline_children(file, node, scope, prefix, enclosing);
            }
            "named_expression" => {
                if let Some(name) = field(node, "name") {
                    self.declare(file, name, scope);
                }
                self.outline_children(file, node, scope, prefix, enclosing);
            }
            _ => self.outline_children(file, node, scope, prefix, enclosing),
        }
    }

    /// Records that a target is assigned in `scope`.
    pub(super) fn declare(&mut self, file: FileId, target: Node<'t>, scope: Scope) {
        match target.kind() {
            "identifier" => {
                let name = self.text(file, target).to_string();
                match scope {
                    Scope::Module => {
                        self.files[file].assigned.insert(name);
                    }
                    Scope::Class(c) => {
                        let loc = self.loc_in(file, target);
                        self.classes[c].attrs.entry(name).or_insert(loc);
                    }
                    Scope::Function(f) => {
                        if self.funcs[f].globals.contains(&name) {
                            self.files[file].assigned.insert(name);
                        } else {
                            self.funcs[f].locals.entry(name).or_default().var = true;
                        }
                    }
                }
            }
            "attribute" => {
                // `self.x = …` declares an attribute of the class.
                if let Scope::Function(f) = scope
                    && let Some(c) = self.funcs[f].class
                    && let Some(object) = field(target, "object")
                    && object.kind() == "identifier"
                    && let Some(attribute) = field(target, "attribute")
                {
                    let object = self.text(file, object);
                    let is_self = self.funcs[f].locals.get(object).is_some_and(|l| l.is_self);
                    if is_self {
                        let name = self.text(file, attribute).to_string();
                        let loc = self.loc_in(file, attribute);
                        self.classes[c].attrs.entry(name).or_insert(loc);
                    }
                }
            }
            "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "tuple"
            | "list"
            | "expression_list"
            | "parenthesized_expression"
            | "list_splat_pattern"
            | "list_splat"
            | "as_pattern_target" => {
                for child in named(target) {
                    self.declare(file, child, scope);
                }
            }
            _ => {}
        }
    }

    pub(super) fn all_parts(&self, file: FileId, node: Node<'t>) -> Vec<AllPart> {
        match node.kind() {
            "list" | "tuple" | "set" | "parenthesized_expression" | "expression_list" => {
                named(node)
                    .into_iter()
                    .flat_map(|c| self.all_parts(file, c))
                    .collect()
            }
            "string" => {
                let content: String = named(node)
                    .into_iter()
                    .filter(|c| c.kind() == "string_content")
                    .map(|c| self.text(file, c))
                    .collect();
                vec![AllPart::Name(content)]
            }
            "binary_operator" => named(node)
                .into_iter()
                .flat_map(|c| self.all_parts(file, c))
                .collect(),
            "attribute"
                if field(node, "attribute").is_some_and(|a| self.text(file, a) == "__all__") =>
            {
                field(node, "object")
                    .map(|o| vec![AllPart::Of(self.text(file, o).to_string())])
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn bind(&mut self, file: FileId, scope: Scope, name: String, binding: Binding) {
        match scope {
            Scope::Module => {
                self.files[file].bindings.insert(name, binding);
            }
            Scope::Class(_) => {}
            Scope::Function(f) => {
                self.funcs[f].locals.entry(name).or_default().binding = Some(binding);
            }
        }
    }

    pub(super) fn unique_key(&mut self, qualified: &str, line: u32) -> String {
        let mut key = format!("py:{qualified}");
        if self.keys.contains(&key) {
            key = format!("py:{qualified}~{line}");
        }
        self.keys.insert(key.clone());
        key
    }

    pub(super) fn decorator_names(&self, file: FileId, decorators: &[Node<'t>]) -> Vec<String> {
        decorators
            .iter()
            .filter_map(|d| named(*d).into_iter().next())
            .map(|expression| {
                let expression = if expression.kind() == "call" {
                    field(expression, "function").unwrap_or(expression)
                } else {
                    expression
                };
                self.text(file, expression).to_string()
            })
            .collect()
    }

    pub(super) fn outline_function(
        &mut self,
        file: FileId,
        node: Node<'t>,
        decorators: Vec<Node<'t>>,
        scope: Scope,
        prefix: &str,
        enclosing: Option<FnId>,
    ) {
        let Some(name_node) = field(node, "name") else {
            return;
        };
        let name = self.text(file, name_node).to_string();
        let decorator_names = self.decorator_names(file, &decorators);
        let has = |wanted: &[&str]| {
            decorator_names
                .iter()
                .any(|d| wanted.contains(&last_segment(d)))
        };
        if has(&["overload"]) {
            // A signature for type checkers; the definition follows.
            return;
        }
        let is_static = has(&["staticmethod"]);
        let is_classmethod = has(&["classmethod"]);
        let is_property = has(&["property", "cached_property", "abstractproperty"]);
        let is_accessor = decorator_names
            .iter()
            .any(|d| d.ends_with(".setter") || d.ends_with(".deleter"));
        let class = match scope {
            Scope::Class(c) => Some(c),
            _ => None,
        };
        let kind = match class {
            Some(_) if name == "__init__" => FnKind::Constructor,
            Some(_) if name == "__del__" => FnKind::Destructor,
            Some(_) if is_static || is_classmethod => FnKind::StaticMethod,
            Some(_) => FnKind::Method,
            None => FnKind::Free,
        };
        let qualified = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        let loc = self.loc_in(file, name_node);
        let key = self.unique_key(&qualified, loc.line);
        let mut params = Vec::new();
        let mut self_name = None;
        if let Some(parameters) = field(node, "parameters") {
            for (index, p) in named(parameters).into_iter().enumerate() {
                let Some(param) = self.param(file, p) else {
                    continue;
                };
                if index == 0 && class.is_some() && !is_static && param.kind == ParamKind::Plain {
                    self_name = Some(param.name);
                    continue;
                }
                params.push(param);
            }
        }
        let mut locals: HashMap<String, Local> = HashMap::new();
        for (i, p) in params.iter().enumerate() {
            locals.entry(p.name.clone()).or_default().param = Some(i);
        }
        if let Some(s) = &self_name {
            locals.entry(s.clone()).or_default().is_self = true;
        }
        let body = field(node, "body");
        let header_end = body.map_or(node.end_byte(), |b| b.start_byte());
        let src = self.files[file].src;
        let signature = collapse(src.get(node.start_byte()..header_end).unwrap_or(""))
            .trim_end_matches(':')
            .trim_end()
            .to_string();
        let stub = body.map_or(Stub::Empty, |b| self.stub(file, b));
        let id = self.funcs.len();
        self.funcs.push(Func {
            key,
            name: String::new(),
            qualified: qualified.clone(),
            signature,
            kind,
            file,
            node,
            loc,
            params,
            class,
            enclosing,
            locals,
            globals: HashSet::new(),
            nonlocals: HashSet::new(),
            is_static,
            is_classmethod,
            is_property,
            is_abstract: has(&["abstractmethod", "abstractproperty"]),
            stub,
            returns: field(node, "return_type"),
            public: false,
            is_virtual: false,
        });
        self.funcs[id].name = short_name(&qualified);
        self.fn_of_node.insert((file, node.id()), id);
        let previous = match scope {
            Scope::Module => self.files[file].bindings.get(&name).cloned(),
            Scope::Class(c) => self.classes[c]
                .methods
                .get(&name)
                .map(|&f| Binding::Function(f)),
            Scope::Function(f) => self.funcs[f]
                .locals
                .get(&name)
                .and_then(|l| l.binding.clone()),
        };
        if !(is_accessor && matches!(previous, Some(Binding::Function(_)))) {
            match scope {
                Scope::Class(c) => {
                    self.classes[c].methods.insert(name, id);
                }
                _ => self.bind(file, scope, name, Binding::Function(id)),
            }
        }
        if let Some(body) = body {
            self.outline_children(file, body, Scope::Function(id), &qualified, Some(id));
        }
    }

    pub(super) fn param(&self, file: FileId, node: Node<'t>) -> Option<Param<'t>> {
        let loc = self.loc_in(file, node);
        let identifier = |n: Node<'t>| -> Option<(String, ParamKind)> {
            match n.kind() {
                "identifier" => Some((self.text(file, n).to_string(), ParamKind::Plain)),
                "list_splat_pattern" => named(n)
                    .into_iter()
                    .next()
                    .map(|i| (self.text(file, i).to_string(), ParamKind::Args)),
                "dictionary_splat_pattern" => named(n)
                    .into_iter()
                    .next()
                    .map(|i| (self.text(file, i).to_string(), ParamKind::Kwargs)),
                _ => None,
            }
        };
        let (name, kind, annotation, default) = match node.kind() {
            "identifier" | "list_splat_pattern" | "dictionary_splat_pattern" => {
                let (name, kind) = identifier(node)?;
                (name, kind, None, None)
            }
            "typed_parameter" => {
                let (name, kind) = named(node).into_iter().find_map(identifier)?;
                (name, kind, field(node, "type"), None)
            }
            "default_parameter" | "typed_default_parameter" => {
                let (name, kind) = identifier(field(node, "name")?)?;
                (name, kind, field(node, "type"), field(node, "value"))
            }
            _ => return None,
        };
        Some(Param {
            name,
            kind,
            annotation,
            default,
            loc,
        })
    }

    pub(super) fn stub(&self, file: FileId, body: Node<'t>) -> Stub {
        let mut statements = named(body);
        if let Some(first) = statements.first()
            && first.kind() == "expression_statement"
            && named(*first).iter().all(|c| c.kind() == "string")
        {
            statements.remove(0);
        }
        let mut stub = Stub::Empty;
        for statement in statements {
            match statement.kind() {
                "pass_statement" => {}
                "expression_statement"
                    if named(statement).iter().all(|c| c.kind() == "ellipsis") => {}
                "raise_statement" if self.text(file, statement).contains("NotImplementedError") => {
                    stub = Stub::NotImplemented;
                }
                _ => return Stub::No,
            }
        }
        stub
    }

    pub(super) fn outline_class(
        &mut self,
        file: FileId,
        node: Node<'t>,
        _decorators: Vec<Node<'t>>,
        scope: Scope,
        prefix: &str,
        enclosing: Option<FnId>,
    ) {
        let Some(name_node) = field(node, "name") else {
            return;
        };
        let name = self.text(file, name_node).to_string();
        let qualified = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        let mut base_nodes = Vec::new();
        if let Some(superclasses) = field(node, "superclasses") {
            base_nodes.extend(
                named(superclasses)
                    .into_iter()
                    .filter(|b| b.kind() != "keyword_argument"),
            );
        }
        let outer = match scope {
            Scope::Class(c) => Some(c),
            _ => None,
        };
        let id = self.classes.len();
        self.classes.push(Class {
            name: name.clone(),
            qualified: qualified.clone(),
            file,
            loc: self.loc_in(file, name_node),
            base_nodes,
            outer,
            enclosing,
            methods: HashMap::new(),
            attrs: BTreeMap::new(),
            annotations: Vec::new(),
            bases: Vec::new(),
            mro: Vec::new(),
            protocol: false,
            public: false,
        });
        self.class_of_node.insert((file, node.id()), id);
        if !matches!(scope, Scope::Class(_)) {
            self.bind(file, scope, name, Binding::Class(id));
        }
        if let Some(body) = field(node, "body") {
            self.outline_children(file, body, Scope::Class(id), &qualified, enclosing);
        }
    }
}

/// `pantry.kitchen.Stove.heat` → `Stove.heat`.
fn short_name(qualified: &str) -> String {
    let parts: Vec<&str> = qualified.split('.').collect();
    match parts.as_slice() {
        [.., a, b] => format!("{a}.{b}"),
        _ => qualified.to_string(),
    }
}

/// The first syntax error in a tree, and whether it is a missing token.
fn first_error(root: Node) -> Option<(Node, bool)> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_missing() {
            return Some((node, true));
        }
        if node.is_error() {
            return Some((node, false));
        }
        if node.has_error() {
            let mut cursor = node.walk();
            let children: Vec<Node> = node.children(&mut cursor).collect();
            stack.extend(children.into_iter().rev());
        }
    }
    None
}
