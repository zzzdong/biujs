//! Per-heap realm identity: the built-in prototypes that give constructed
//! objects their `[[Prototype]]`.
//!
//! This table used to be a thread-local in `builtins`, keyed by constructor
//! name. Two VMs alive on one thread therefore shared it: creating VM B
//! overwrote VM A's entries, and a later wrapper/array/function created by A
//! inherited a `Gc` pointing into B's heap. `Drop for VM` had to clear the
//! table by hand to keep the last handle from dangling.
//!
//! The table now lives inside the heap it allocates those prototypes into —
//! the same ownership rule as `interner` and `root_shape`. Every constructor
//! already receives `&mut Heap`, so no re-entrant "find the current realm"
//! lookup is needed; `Trace for VM` registers the handles as roots.

use std::collections::HashMap;

use crate::vm::gc::{Gc, Object, Trace, Worklist};

#[derive(Debug, Default)]
pub(crate) struct Realm {
    prototypes: HashMap<&'static str, Gc<Object>>,
}

impl Realm {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn register(&mut self, name: &'static str, prototype: Gc<Object>) {
        self.prototypes.insert(name, prototype);
    }

    pub(crate) fn prototype(&self, name: &str) -> Option<Gc<Object>> {
        self.prototypes.get(name).copied()
    }
}

impl Trace for Realm {
    fn trace(&self, out: &mut Worklist) {
        for prototype in self.prototypes.values() {
            out.push(*prototype);
        }
    }
}
