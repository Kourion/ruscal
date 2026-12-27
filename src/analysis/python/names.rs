//! What a name means where the walk is, and the slots that store values.

use super::builtins::is_builtin;
use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn slot_eval(&self, key: &str) -> Eval {
        Eval {
            tys: self.slot_tys.get(key).cloned().unwrap_or_default(),
            vals: vec![Val::Slot(key.to_string())],
        }
    }

    pub(super) fn add_slot_tys(&mut self, key: &str, tys: Vec<Ty>) {
        add_tys(self.slot_tys.entry(key.to_string()).or_default(), tys);
    }

    /// The value of a name where the walk is.
    pub(super) fn lookup(&mut self, name: &str) -> Eval {
        let innermost = self.frames.len().saturating_sub(1);
        for i in (0..self.frames.len()).rev() {
            match self.frames[i].clone() {
                Frame::Folded { params } => {
                    if params.iter().any(|p| p == name) {
                        return Eval::default();
                    }
                }
                Frame::Lambda { key, params } => {
                    if let Some(index) = params.iter().position(|p| p == name) {
                        return self.slot_eval(&format!("P|{key}|{index}"));
                    }
                }
                Frame::Class(c) => {
                    if i != innermost {
                        continue;
                    }
                    let class = &self.classes[c];
                    if let Some(&f) = class.methods.get(name) {
                        return self.function_value(f);
                    }
                    if class.attrs.contains_key(name) {
                        let key = self.field_key(c, name);
                        return self.slot_eval(&key);
                    }
                }
                Frame::Function(f) => {
                    let func = &self.funcs[f];
                    if func.globals.contains(name) {
                        let file = func.file;
                        return self.module_name(file, name);
                    }
                    if func.nonlocals.contains(name) {
                        continue;
                    }
                    if let Some(local) = func.locals.get(name).cloned() {
                        return self.local_value(f, name, &local);
                    }
                }
                Frame::Module(file) => return self.module_name(file, name),
            }
        }
        Eval::default()
    }

    pub(super) fn local_value(&mut self, f: FnId, name: &str, local: &Local) -> Eval {
        if local.is_self {
            let Some(c) = self.funcs[f].class else {
                return Eval::default();
            };
            let ty = if self.funcs[f].is_classmethod {
                Ty::Class(c)
            } else {
                Ty::Instance(c)
            };
            return Eval {
                tys: vec![ty],
                vals: Vec::new(),
            };
        }
        let key = self.funcs[f].key.clone();
        let mut e = Eval::default();
        if let Some(i) = local.param {
            e.add(self.slot_eval(&format!("P|{key}|{i}")));
        }
        if local.var {
            e.add(self.slot_eval(&format!("V|{key}|{name}")));
        }
        if let Some(binding) = &local.binding {
            e.add(self.binding_value(binding, 0));
        }
        e
    }

    pub(super) fn module_name(&mut self, file: FileId, name: &str) -> Eval {
        let e = self.module_member(file, name, 0);
        if !e.is_empty() {
            return e;
        }
        if is_builtin(name) {
            return Eval {
                tys: vec![Ty::Builtin(name.to_string())],
                vals: Vec::new(),
            };
        }
        // A name from `from library import *`.
        let libraries: Vec<(String, String)> = self.files[file]
            .stars
            .iter()
            .filter_map(|s| match s {
                Star::Lib(library, path) => Some((library.clone(), path.clone())),
                Star::Project(_) => None,
            })
            .collect();
        if let [(library, path)] = libraries.as_slice() {
            return Eval {
                tys: vec![Ty::Lib(library.clone(), format!("{path}.{name}"))],
                vals: Vec::new(),
            };
        }
        Eval::default()
    }

    /// `name` in the namespace of the module `file`.
    pub(super) fn module_member(&mut self, file: FileId, name: &str, depth: usize) -> Eval {
        if depth > 8 {
            return Eval::default();
        }
        let mut e = Eval::default();
        if let Some(binding) = self.files[file].bindings.get(name).cloned() {
            e.add(self.binding_value(&binding, depth + 1));
        }
        if self.files[file].assigned.contains(name) {
            let key = self.global_key(file, name);
            e.add(self.slot_eval(&key));
        }
        if !e.is_empty() {
            return e;
        }
        if self.files[file].is_init {
            let dotted = format!("{}.{name}", self.files[file].dotted);
            if let Some(&m) = self.by_dotted.get(&dotted) {
                return Eval {
                    tys: vec![Ty::Module(m)],
                    vals: Vec::new(),
                };
            }
        }
        for star in self.files[file].stars.clone() {
            if let Star::Project(s) = star
                && self.exported.get(s).is_some_and(|e| e.contains(name))
            {
                return self.module_member(s, name, depth + 1);
            }
        }
        Eval::default()
    }

    pub(super) fn binding_value(&mut self, binding: &Binding, depth: usize) -> Eval {
        match binding {
            Binding::Function(f) => self.function_value(*f),
            Binding::Class(c) => self.class_value(*c),
            Binding::Module(m) => Eval {
                tys: vec![Ty::Module(*m)],
                vals: Vec::new(),
            },
            Binding::Package(p) => Eval {
                tys: vec![Ty::Package(p.clone())],
                vals: Vec::new(),
            },
            Binding::Lib(library, path) => Eval {
                tys: vec![Ty::Lib(library.clone(), path.clone())],
                vals: Vec::new(),
            },
            Binding::From(m, name) => self.module_member(*m, name, depth + 1),
        }
    }

    pub(super) fn function_value(&self, f: FnId) -> Eval {
        Eval {
            tys: vec![Ty::Function(f)],
            vals: vec![Val::Func(self.funcs[f].key.clone())],
        }
    }

    /// A class as a value: calling it calls its `__init__`.
    pub(super) fn class_value(&self, c: ClassId) -> Eval {
        Eval {
            tys: vec![Ty::Class(c)],
            vals: self
                .find_method(c, "__init__")
                .map(|f| Val::Func(self.funcs[f].key.clone()))
                .into_iter()
                .collect(),
        }
    }

    /// Where assigning `name` stores the value, declaring the slot.
    pub(super) fn name_slot(&mut self, name: &str, site: &Loc) -> Option<String> {
        let innermost = self.frames.len().checked_sub(1)?;
        match self.frames[innermost].clone() {
            Frame::Folded { .. } => None,
            Frame::Lambda { key, params } => params
                .iter()
                .position(|p| p == name)
                .map(|i| format!("P|{key}|{i}")),
            Frame::Class(c) => {
                let key = self.field_key(c, name);
                self.declare_field(c, name);
                Some(key)
            }
            Frame::Module(file) => Some(self.declare_global(file, name, site)),
            Frame::Function(f) => {
                let func = &self.funcs[f];
                if func.globals.contains(name) {
                    let file = func.file;
                    return Some(self.declare_global(file, name, site));
                }
                let mut target = f;
                if func.nonlocals.contains(name) {
                    let mut e = func.enclosing;
                    while let Some(outer) = e {
                        if self.funcs[outer]
                            .locals
                            .get(name)
                            .is_some_and(|l| l.var || l.param.is_some())
                            && !self.funcs[outer].nonlocals.contains(name)
                        {
                            break;
                        }
                        e = self.funcs[outer].enclosing;
                    }
                    target = e?;
                }
                let func = &self.funcs[target];
                let key = func.key.clone();
                let local = func.locals.get(name)?;
                if let Some(i) = local.param {
                    return Some(format!("P|{key}|{i}"));
                }
                if local.is_self {
                    return None;
                }
                let slot = format!("V|{key}|{name}");
                self.declare_slot(SlotFact {
                    key: slot.clone(),
                    name: name.to_string(),
                    kind: SlotKindFact::Local,
                    loc: site.clone(),
                    owner: Some(key),
                });
                Some(slot)
            }
        }
    }

    pub(super) fn declare_slot(&mut self, slot: SlotFact) {
        if self.record && self.slots.insert(slot.key.clone()) {
            self.facts.slots.push(slot);
        }
    }

    pub(super) fn declare_global(&mut self, file: FileId, name: &str, site: &Loc) -> String {
        let key = self.global_key(file, name);
        self.declare_slot(SlotFact {
            key: key.clone(),
            name: format!("{}.{name}", self.files[file].dotted),
            kind: SlotKindFact::Global,
            loc: site.clone(),
            owner: None,
        });
        key
    }

    pub(super) fn declare_field(&mut self, c: ClassId, name: &str) -> String {
        let key = self.field_key(c, name);
        let loc = self.classes[c]
            .attrs
            .get(name)
            .cloned()
            .unwrap_or_else(|| self.classes[c].loc.clone());
        self.declare_slot(SlotFact {
            key: key.clone(),
            name: format!("{}.{name}", self.classes[c].name),
            kind: SlotKindFact::Field,
            loc,
            owner: None,
        });
        key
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
}
