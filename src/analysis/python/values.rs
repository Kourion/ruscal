//! What an expression's value may be: the types it can have and the values
//! that flow from it.

use super::*;

/// At most this many types are kept per expression or slot.
const MAX_TYPES: usize = 16;

/// What an expression's value may be.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Ty {
    Module(FileId),
    Package(String),
    Class(ClassId),
    Instance(ClassId),
    Function(FnId),
    /// An instance method read from its class: the call passes the object.
    Unbound(FnId),
    /// A method bound to an object; `true` when the object may be of a
    /// subclass.
    Method(FnId, bool),
    /// `super()` in this class; `true` for an instance.
    Super(ClassId, bool),
    /// A library module, function or class: library, dotted path.
    Lib(String, String),
    /// An object from a library: library, what it came from.
    LibValue(String, String),
    /// A built-in function or type.
    Builtin(String),
    /// Something callable (`Callable[…]` annotations).
    Callable,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Eval {
    pub(super) tys: Vec<Ty>,
    pub(super) vals: Vec<Val>,
}

impl Eval {
    pub(super) fn add(&mut self, other: Eval) {
        add_tys(&mut self.tys, other.tys);
        for v in other.vals {
            if !self.vals.contains(&v) {
                self.vals.push(v);
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tys.is_empty() && self.vals.is_empty()
    }

    pub(super) fn slots(&self) -> Vec<String> {
        self.vals
            .iter()
            .filter_map(|v| match v {
                Val::Slot(s) => Some(s.clone()),
                Val::Func(_) => None,
            })
            .collect()
    }
}

pub(super) fn add_tys(into: &mut Vec<Ty>, tys: Vec<Ty>) {
    for ty in tys {
        if into.len() >= MAX_TYPES {
            return;
        }
        if !into.contains(&ty) {
            into.push(ty);
        }
    }
}
