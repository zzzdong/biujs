//! Compile-time binding identity (P2 §2.4).
//!
//! Bindings used to be carried through the bytecode as `Constant::String`
//! indices, and the VM looked environments up by name. A binding is now an
//! integer allocated once per compilation; the module keeps the id → name
//! table only for the places that genuinely need a string (global object
//! properties, diagnostics). Environment lookup uses the id alone.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BindingId(u32);

impl BindingId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Default, Clone)]
pub struct BindingTable {
    ids: HashMap<String, BindingId>,
    names: Vec<String>,
}

impl BindingTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the id of `name`, allocating a fresh one on first sight.
    pub fn intern(&mut self, name: &str) -> BindingId {
        if let Some(id) = self.ids.get(name) {
            return *id;
        }
        let id = BindingId(self.names.len() as u32);
        self.names.push(name.to_string());
        self.ids.insert(name.to_string(), id);
        id
    }

    pub fn name(&self, id: BindingId) -> &str {
        &self.names[id.index()]
    }

    pub fn into_names(self) -> Vec<String> {
        self.names
    }
}
