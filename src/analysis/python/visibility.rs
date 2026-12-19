//! What a package exports, and so which functions are public.

use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn visibility(&mut self) {
        for c in 0..self.classes.len() {
            let public = self.class_public(c);
            self.classes[c].public = public;
        }
        for f in 0..self.funcs.len() {
            let func = &self.funcs[f];
            let public = if func.enclosing.is_some() {
                false
            } else if let Some(c) = func.class {
                self.classes[c].public && !is_private(&func.name_only())
            } else {
                self.item_public(func.file, &func.name_only(), &Binding::Function(f))
            };
            self.funcs[f].public = public;
        }
    }

    pub(super) fn exports(&self, file: FileId, depth: usize) -> BTreeSet<String> {
        let f = &self.files[file];
        match &f.all {
            Some(parts) if depth < 8 => {
                let mut out = BTreeSet::new();
                for part in parts {
                    match part {
                        AllPart::Name(name) => {
                            out.insert(name.clone());
                        }
                        AllPart::Of(name) => {
                            // A module imported, or a submodule of the
                            // package (`from .shapes import *` binds `shapes`).
                            let module =
                                match self.resolve_binding(f.bindings.get(name).cloned(), 0) {
                                    Some(Binding::Module(m)) => Some(m),
                                    _ if f.is_init => {
                                        self.by_dotted.get(&format!("{}.{name}", f.dotted)).copied()
                                    }
                                    _ => None,
                                };
                            if let Some(m) = module {
                                out.extend(self.exports(m, depth + 1));
                            }
                        }
                    }
                }
                out
            }
            _ => f
                .bindings
                .keys()
                .chain(&f.assigned)
                .filter(|n| !n.starts_with('_'))
                .cloned()
                .collect(),
        }
    }

    /// Follows `from … import …` to what it binds.
    pub(super) fn resolve_binding(
        &self,
        binding: Option<Binding>,
        depth: usize,
    ) -> Option<Binding> {
        match binding? {
            Binding::From(m, name) if depth < 8 => {
                let file = &self.files[m];
                match file.bindings.get(&name) {
                    Some(b) => self.resolve_binding(Some(b.clone()), depth + 1),
                    None => {
                        let dotted = format!("{}.{name}", file.dotted);
                        if file.is_init
                            && let Some(&id) = self.by_dotted.get(&dotted)
                        {
                            return Some(Binding::Module(id));
                        }
                        for star in &file.stars {
                            if let Star::Project(s) = star
                                && self.files[*s].bindings.contains_key(&name)
                            {
                                return self
                                    .resolve_binding(Some(Binding::From(*s, name)), depth + 1);
                            }
                        }
                        None
                    }
                }
            }
            Binding::From(..) => None,
            other => Some(other),
        }
    }

    /// Whether the item `name` of `file`, bound to `item`, is visible
    /// outside its module.
    pub(super) fn item_public(&self, file: FileId, name: &str, item: &Binding) -> bool {
        let f = &self.files[file];
        let own = self.exported[file].contains(name);
        if f.package.is_none() || f.is_init {
            return own;
        }
        let Some(&init) = f.init.as_ref().and_then(|i| self.by_relative.get(i)) else {
            return own && !f.submodule.starts_with('_');
        };
        let init_file = &self.files[init];
        let re_exported = init_file
            .bindings
            .get(name)
            .is_some_and(|b| self.resolve_binding(Some(b.clone()), 0).as_ref() == Some(item))
            || init_file.stars.iter().any(|star| match star {
                Star::Project(s) => {
                    self.exported[*s].contains(name)
                        && self
                            .resolve_binding(Some(Binding::From(*s, name.to_string())), 0)
                            .as_ref()
                            == Some(item)
                }
                Star::Lib(..) => false,
            });
        match &init_file.all {
            Some(_) => {
                let listed = &self.exported[init];
                (listed.contains(name) && re_exported) || (listed.contains(&f.submodule) && own)
            }
            None => {
                (re_exported && !name.starts_with('_')) || (own && !f.submodule.starts_with('_'))
            }
        }
    }

    pub(super) fn class_public(&self, c: ClassId) -> bool {
        let class = &self.classes[c];
        if class.enclosing.is_some() {
            return false;
        }
        match class.outer {
            Some(outer) => self.class_public(outer) && !class.name.starts_with('_'),
            None => self.item_public(class.file, &class.name, &Binding::Class(c)),
        }
    }
}

fn is_private(name: &str) -> bool {
    name.starts_with('_') && !is_dunder(name)
}
