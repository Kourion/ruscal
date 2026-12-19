//! Recording calls and flows, and the facts of the whole project.

use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn record_call(
        &mut self,
        callee: Callee,
        args: Vec<Vec<Val>>,
        site: Loc,
        text: String,
    ) {
        if !self.record {
            return;
        }
        let caller = self.owner_key();
        self.note_owner(&caller);
        self.facts.calls.push(CallFact {
            caller,
            callee,
            site,
            args,
            text,
        });
    }

    pub(super) fn library_call(&mut self, library: &str, function: &str, site: &Loc) {
        if !self.record {
            return;
        }
        let caller = self.owner_key();
        self.note_owner(&caller);
        self.facts.library_calls.push(LibraryCallFact {
            caller,
            library: library.to_string(),
            function: function.to_string(),
            site: site.clone(),
            scope: None,
            key: None,
        });
    }

    pub(super) fn note_owner(&mut self, key: &str) {
        if key == self.files[self.file].init_key {
            self.used_inits.insert(self.file);
        }
    }

    pub(super) fn flow(&mut self, dst: &str, values: Vec<Val>, site: &Loc) {
        if !self.record {
            return;
        }
        for src in values {
            if src != Val::Slot(dst.to_string()) {
                self.facts.flows.push(FlowFact {
                    dst: dst.to_string(),
                    src,
                    site: site.clone(),
                });
            }
        }
    }

    /// Storing into a parameter's contents (`handlers.append(f)`) reaches
    /// the caller's argument.
    pub(super) fn mark_out_parameter(&mut self, slot: &str) {
        if !self.record || !slot.starts_with("P|") {
            return;
        }
        let own = self
            .owners
            .iter()
            .any(|o| slot.starts_with(&format!("P|{}|", o.key)))
            || self.frames.iter().any(|f| match f {
                Frame::Function(f) => slot.starts_with(&format!("P|{}|", self.funcs[*f].key)),
                _ => false,
            });
        if own && !self.facts.out_parameters.iter().any(|p| p == slot) {
            self.facts.out_parameters.push(slot.to_string());
        }
    }

    pub(super) fn finish(mut self) -> TuFacts {
        let mut functions = Vec::new();
        for func in &self.funcs {
            functions.push(FnFact {
                is_definition: !func.is_abstract,
                in_interface: func.public,
                external_linkage: true,
                is_virtual: func.is_virtual,
                enclosing: func.enclosing.map(|e| self.funcs[e].key.clone()),
                ..fn_fact(
                    &func.key,
                    &func.name,
                    &func.qualified,
                    &func.signature,
                    func.kind,
                    &func.loc,
                )
            });
        }
        let lambdas_in: HashSet<String> = self
            .facts
            .functions
            .iter()
            .filter_map(|f| f.enclosing.clone())
            .collect();
        for (id, file) in self.files.iter().enumerate() {
            if !self.used_inits.contains(&id) && !lambdas_in.contains(&file.init_key) {
                continue;
            }
            let loc = Loc {
                file: file.relative.clone(),
                line: 1,
                column: 1,
            };
            functions.push(fn_fact(
                &file.init_key,
                "[module code]",
                &format!("[module code] {}", file.dotted),
                &format!("[module code] {}", file.relative),
                FnKind::StaticInit,
                &loc,
            ));
        }
        functions.append(&mut self.facts.functions);
        self.facts.functions = functions;
        self.facts.files = self.files.iter().map(|f| f.relative.clone()).collect();
        self.facts.module_of_file = self
            .files
            .iter()
            .map(|f| (f.relative.clone(), f.module.clone()))
            .collect();
        self.facts
    }

    pub(super) fn owner_key(&self) -> String {
        self.owners
            .last()
            .map(|o| o.key.clone())
            .unwrap_or_default()
    }
}

/// A function fact with the defaults of a Python definition.
pub(super) fn fn_fact(
    key: &str,
    name: &str,
    qualified: &str,
    signature: &str,
    kind: FnKind,
    loc: &Loc,
) -> FnFact {
    FnFact {
        key: key.to_string(),
        name: name.to_string(),
        qualified: qualified.to_string(),
        signature: signature.to_string(),
        kind,
        loc: loc.clone(),
        is_definition: true,
        in_interface: false,
        external_linkage: false,
        access: Access::None,
        in_detail_namespace: false,
        is_virtual: false,
        enclosing: None,
        body: None,
        recovered: false,
    }
}
