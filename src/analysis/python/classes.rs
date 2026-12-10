//! Class hierarchies: bases, method resolution order and overrides.

use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn link_classes(&mut self) {
        for c in 0..self.classes.len() {
            let file = self.classes[c].file;
            let enclosing = self.classes[c].enclosing;
            let outer = self.classes[c].outer;
            for base in self.classes[c].base_nodes.clone() {
                let base = if base.kind() == "subscript" {
                    field(base, "value").unwrap_or(base)
                } else {
                    base
                };
                let text = self.text(file, base);
                if matches!(last_segment(text), "Protocol" | "ABC") {
                    self.classes[c].protocol = true;
                }
                for ty in self.static_eval(file, enclosing, outer, base).tys {
                    if let Ty::Class(b) = ty
                        && b != c
                    {
                        self.classes[c].bases.push(b);
                    }
                }
            }
        }
        for c in 0..self.classes.len() {
            let mro = self.linearize(c);
            self.classes[c].mro = mro;
        }
        // Subclasses, transitively.
        for c in 0..self.classes.len() {
            for &base in &self.classes[c].mro[1..] {
                self.subclasses.entry(base).or_default().push(c);
            }
        }
        // Overrides: the next definition in the MRO.
        let mut direct: BTreeMap<FnId, BTreeSet<FnId>> = BTreeMap::new();
        for c in 0..self.classes.len() {
            let mut names: Vec<(&String, &FnId)> = self.classes[c].methods.iter().collect();
            names.sort();
            for (name, &f) in names {
                if name == "__init__" || name == "__new__" {
                    continue;
                }
                for &b in &self.classes[c].mro[1..] {
                    if let Some(&g) = self.classes[b].methods.get(name) {
                        direct.entry(g).or_default().insert(f);
                        self.facts
                            .overrides
                            .push((self.funcs[f].key.clone(), self.funcs[g].key.clone()));
                        self.funcs[f].is_virtual = true;
                        self.funcs[g].is_virtual = true;
                        break;
                    }
                }
            }
        }
        for &base in direct.keys() {
            let mut all = BTreeSet::new();
            let mut stack: Vec<FnId> = direct[&base].iter().copied().collect();
            while let Some(next) = stack.pop() {
                if all.insert(next) {
                    stack.extend(direct.get(&next).into_iter().flatten().copied());
                }
            }
            self.overriders.insert(base, all.into_iter().collect());
        }
        for f in 0..self.funcs.len() {
            let protocol = self.funcs[f]
                .class
                .is_some_and(|c| self.classes[c].protocol);
            let func = &mut self.funcs[f];
            func.is_abstract |= func.stub == Stub::NotImplemented
                || (protocol && func.stub == Stub::Empty && func.class.is_some());
            if func.is_abstract && func.class.is_some() {
                func.is_virtual = true;
            }
        }
    }

    /// The class and its project bases, depth first, each once.
    pub(super) fn linearize(&self, c: ClassId) -> Vec<ClassId> {
        let mut out = Vec::new();
        let mut stack = vec![c];
        while let Some(next) = stack.pop() {
            if !out.contains(&next) {
                out.push(next);
                stack.extend(self.classes[next].bases.iter().rev());
            }
        }
        out
    }

    pub(super) fn find_method(&self, c: ClassId, name: &str) -> Option<FnId> {
        self.classes[c]
            .mro
            .iter()
            .find_map(|&k| self.classes[k].methods.get(name).copied())
    }

    /// The class whose attribute `name` objects of class `c` use.
    pub(super) fn attr_owner(&self, c: ClassId, name: &str) -> Option<ClassId> {
        self.classes[c].mro.iter().copied().find(|&k| {
            self.classes[k].attrs.contains_key(name)
                || self.extra_attrs.contains(&(k, name.to_string()))
        })
    }

    pub(super) fn field_key(&self, c: ClassId, name: &str) -> String {
        format!("F|py:{}.{name}", self.classes[c].qualified)
    }

    pub(super) fn global_key(&self, file: FileId, name: &str) -> String {
        format!("V|py:{}.{name}", self.files[file].dotted)
    }
}
