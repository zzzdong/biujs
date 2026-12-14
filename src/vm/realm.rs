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

use crate::RuntimeError;
use crate::vm::convert::error_message_descriptor;
use crate::vm::gc::{Gc, Heap, Object, Trace, Worklist};
use crate::vm::object::{JSObject, OrdinaryObject};
use crate::vm::property::PropertyKey;
use crate::vm::value::Value;

#[derive(Debug, Default)]
pub(crate) struct Realm {
    prototypes: HashMap<&'static str, Gc<Object>>,
    intrinsics: HashMap<&'static str, Gc<Object>>,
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

    pub(crate) fn register_intrinsic(&mut self, name: &'static str, object: Gc<Object>) {
        self.intrinsics.insert(name, object);
    }

    pub(crate) fn intrinsic(&self, name: &str) -> Option<Gc<Object>> {
        self.intrinsics.get(name).copied()
    }
}

impl Trace for Realm {
    fn trace(&self, out: &mut Worklist) {
        for prototype in self.prototypes.values() {
            out.push(*prototype);
        }
        for intrinsic in self.intrinsics.values() {
            out.push(*intrinsic);
        }
    }
}

/// Create an Error object with the given message and prototype.
///
/// Only `message` is an own property: `name` and `toString` are inherited from
/// the error prototype (ES 20.5.3.1 only defines it on the prototype), and an
/// error constructed without a message has no own `message` at all.
pub(crate) fn create_error_object(
    heap: &mut Heap,
    message: Option<String>,
    name: &str,
) -> Value {
    let prototype = heap
        .realm()
        .prototype(name)
        .or_else(|| heap.realm().prototype("Error"));
    // Every error instance reports `[[Class]]` "Error", whatever the concrete
    // constructor: `Object.prototype.toString.call(new TypeError())` is
    // "[object Error]" (ES 19.1.3.6).
    let mut obj = OrdinaryObject::with_class_name("Error");
    if let Some(prototype) = prototype {
        obj.set_prototype(Some(prototype));
    }
    if let Some(msg) = message {
        obj.define_property(heap, PropertyKey::well_known("message").expect("well-known name"),
            error_message_descriptor(Value::string(&msg)),
        )
        .ok();
    }
    Value::Object(heap.alloc(Object::Ordinary(obj)))
}

// ─────────────────────────────────────────────────────────
// RuntimeError to JS Error conversion
// ─────────────────────────────────────────────────────────

/// Convert a RuntimeError to a JS Error object Value
pub(crate) fn runtime_error_to_js_error(heap: &mut Heap, err: &RuntimeError) -> Value {
    match err {
        RuntimeError::TypeError(msg) => create_error_object(heap, Some(msg.clone()), "TypeError"),
        RuntimeError::ReferenceError(msg) => create_error_object(heap, Some(msg.clone()), "ReferenceError"),
        RuntimeError::RangeError(msg) => create_error_object(heap, Some(msg.clone()), "RangeError"),
        // `SyntaxError` must be a *SyntaxError*: JSON.parse and the compiler's
        // diagnostics are matched by `e instanceof SyntaxError` / `e.name`.
        RuntimeError::SyntaxError(msg) => create_error_object(heap, Some(msg.clone()), "SyntaxError"),
        RuntimeError::InternalError(msg) => create_error_object(heap, Some(msg.clone()), "Error"),
        RuntimeError::NotImplemented(msg) => create_error_object(heap, Some(format!("Not implemented: {}", msg)), "Error"),
        RuntimeError::Thrown(val) => val.clone(),
    }
}
