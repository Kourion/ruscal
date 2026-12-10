//! Type annotations: the classes they name.

use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn annotations(&mut self) {
        for f in 0..self.funcs.len() {
            let file = self.funcs[f].file;
            let enclosing = self.funcs[f].enclosing;
            let key = self.funcs[f].key.clone();
            let annotated: Vec<(usize, Node<'t>)> = self.funcs[f]
                .params
                .iter()
                .enumerate()
                .filter_map(|(i, p)| Some((i, p.annotation?)))
                .collect();
            for (i, annotation) in annotated {
                let tys = self.annotation(file, enclosing, annotation);
                self.add_slot_tys(&format!("P|{key}|{i}"), tys);
            }
            if let Some(returns) = self.funcs[f].returns {
                let tys = self.annotation(file, enclosing, returns);
                self.add_slot_tys(&format!("R|{key}"), tys);
            }
        }
        for c in 0..self.classes.len() {
            let file = self.classes[c].file;
            let enclosing = self.classes[c].enclosing;
            for (name, annotation) in self.classes[c].annotations.clone() {
                let tys = self.annotation(file, enclosing, annotation);
                let key = self.field_key(c, &name);
                self.add_slot_tys(&key, tys);
            }
        }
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
