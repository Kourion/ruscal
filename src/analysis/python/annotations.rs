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
}
