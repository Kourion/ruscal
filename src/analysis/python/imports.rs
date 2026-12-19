//! Import statements: what they bind, and which libraries a file imports.

use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn include(&mut self, file: FileId, node: Node<'t>, library: &str, header: &str) {
        if self.includes.insert((file, library.to_string())) {
            let site = self.loc_in(file, node);
            self.facts.library_includes.push(LibraryIncludeFact {
                site,
                library: library.to_string(),
                header: header.to_string(),
                found: true,
            });
        }
    }

    pub(super) fn outline_import(&mut self, file: FileId, node: Node<'t>, scope: Scope) {
        // A library module: bound to `name`, imported in `file`.
        let library = |this: &mut Self, dotted: &str, path: String| {
            let library = this.library_of(dotted);
            this.include(file, node, &library, dotted);
            Binding::Lib(library, path)
        };
        if node.kind() == "import_statement" {
            for name in fields(node, "name") {
                let (dotted, alias) = match name.kind() {
                    "aliased_import" => (field(name, "name"), field(name, "alias")),
                    _ => (Some(name), None),
                };
                let Some(dotted) = dotted.map(|d| self.text(file, d)) else {
                    continue;
                };
                let top = dotted.split('.').next().unwrap_or(dotted);
                // `import a.b` binds `a`; `import a.b as c` binds `a.b`.
                let (bound, path) = match alias {
                    Some(alias) => (self.text(file, alias), dotted),
                    None => (top, top),
                };
                let binding = match self.resolve_module(file, dotted) {
                    Some(found) => {
                        if let Binding::Module(target) = found {
                            self.project_import(file, node, target);
                        }
                        self.resolve_module(file, path)
                    }
                    None => Some(library(self, dotted, path.to_string())),
                };
                if let Some(binding) = binding {
                    self.bind(file, scope, bound.to_string(), binding);
                }
            }
            return;
        }
        // from … import …
        let Some(module_node) = field(node, "module_name") else {
            return;
        };
        let text = self.text(file, module_node);
        let level = text.chars().take_while(|c| *c == '.').count();
        let dotted = if level > 0 {
            let Some(package) = self.files[file].package.clone() else {
                return;
            };
            let mut parts: Vec<&str> = package.split('.').filter(|p| !p.is_empty()).collect();
            parts.truncate(parts.len() + 1 - level.min(parts.len() + 1));
            parts.extend(Some(text[level..].trim()).filter(|r| !r.is_empty()));
            parts.join(".")
        } else {
            text.to_string()
        };
        let names: Vec<(String, String)> = fields(node, "name")
            .into_iter()
            .filter_map(|name| {
                let (name, alias) = match name.kind() {
                    "aliased_import" => (field(name, "name")?, field(name, "alias")?),
                    _ => (name, name),
                };
                Some((
                    self.text(file, name).to_string(),
                    self.text(file, alias).to_string(),
                ))
            })
            .collect();
        let star = named(node).iter().any(|c| c.kind() == "wildcard_import");
        match self.resolve_module(file, &dotted) {
            Some(Binding::Module(m)) => {
                let mut whole = names.is_empty();
                for (name, _) in &names {
                    match self.resolve_module(file, &format!("{dotted}.{name}")) {
                        Some(Binding::Module(sub)) => self.project_import(file, node, sub),
                        _ => whole = true,
                    }
                }
                if whole {
                    self.project_import(file, node, m);
                }
                for (name, alias) in names {
                    self.bind(file, scope, alias, Binding::From(m, name));
                }
                if star {
                    self.files[file].stars.push(Star::Project(m));
                }
            }
            Some(Binding::Package(package)) => {
                for (name, alias) in names {
                    if let Some(binding) = self.resolve_module(file, &format!("{package}.{name}")) {
                        if let Binding::Module(target) = binding {
                            self.project_import(file, node, target);
                        }
                        self.bind(file, scope, alias, binding);
                    }
                }
            }
            Some(_) => {}
            None if level > 0 || dotted.is_empty() || dotted == "__future__" => {}
            None => {
                for (name, alias) in names {
                    let binding = library(self, &dotted, format!("{dotted}.{name}"));
                    self.bind(file, scope, alias, binding);
                }
                if star {
                    let library = self.library_of(&dotted);
                    self.include(file, node, &library, &dotted);
                    self.files[file].stars.push(Star::Lib(library, dotted));
                }
            }
        }
    }

    /// Notes that `file` imports the project module `target`, and whether
    /// the import runs when `file` loads, when a function runs, or only
    /// for type checkers.
    fn project_import(&mut self, file: FileId, node: Node<'t>, target: FileId) {
        if target == file {
            return;
        }
        let site = self.loc_in(file, node);
        let kind = import_kind(self.files[file].src, node);
        self.facts.uses.push(UseFact {
            site,
            target: UseTarget::File(self.files[target].relative.clone()),
            kind,
        });
    }

    /// The project module (or directory of modules) `dotted` names, seen
    /// from `file`.
    pub(super) fn resolve_module(&self, file: FileId, dotted: &str) -> Option<Binding> {
        if dotted.is_empty() {
            return None;
        }
        if let Some(dir) = &self.files[file].script_dir {
            let path = dotted.replace('.', "/");
            let path = if dir.is_empty() {
                path
            } else {
                format!("{dir}/{path}")
            };
            for candidate in [format!("{path}.py"), format!("{path}/__init__.py")] {
                if let Some(&id) = self.by_relative.get(&candidate) {
                    return Some(Binding::Module(id));
                }
            }
        }
        if let Some(&id) = self.by_dotted.get(dotted) {
            return Some(Binding::Module(id));
        }
        if self.packages.contains(dotted) {
            return Some(Binding::Package(dotted.to_string()));
        }
        None
    }
}

/// When an import statement runs: inside a function or lambda it waits for
/// a call; in the body of `if TYPE_CHECKING:` (or `typing.TYPE_CHECKING`)
/// it never runs at all; anywhere else it runs as the module loads.
fn import_kind(src: &str, node: Node) -> UseKind {
    let mut child = node;
    let mut kind = UseKind::Import;
    while let Some(parent) = child.parent() {
        match parent.kind() {
            "function_definition" | "lambda" => return UseKind::DeferredImport,
            "if_statement"
                if field(parent, "consequence").is_some_and(|c| c.id() == child.id())
                    && field(parent, "condition").is_some_and(|c| {
                        let text = c.utf8_text(src.as_bytes()).unwrap_or_default().trim();
                        text == "TYPE_CHECKING" || text.ends_with(".TYPE_CHECKING")
                    }) =>
            {
                kind = UseKind::TypeCheckingImport;
            }
            _ => {}
        }
        child = parent;
    }
    kind
}
