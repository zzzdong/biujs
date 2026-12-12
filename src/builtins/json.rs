//! `JSON` (ES 25.5).
//!
//! The namespace object, the `JSON.parse` text parser and the string quoting
//! helpers live here. The *serializer* is split in two:
//!
//! * [`json_stringify`] works on plain data only (no `toJSON`, no `replacer`,
//!   no accessors). It is used when `JSON.stringify` is reached through the
//!   builtin dispatch table, which has no access to the VM.
//! * `VM::json_stringify` is the full algorithm: it reads through `[[Get]]`
//!   (so accessors run), honours `toJSON` and `replacer`, and detects cycles.
//!   That is the path a JS `JSON.stringify(...)` call takes.
//!
//! Both share [`quote_json_string`] / [`number_to_string`] for leaves.

pub use crate::vm::algorithms::json::{json_number, json_parse};

use crate::RuntimeError;
pub use crate::vm::convert::{quote_json_string};
use crate::vm::gc::{Heap, Object};
use crate::vm::object::{JSObject, OrdinaryObject};
use crate::vm::ObjectKind;
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

/// Create the `JSON` namespace object (ES 25.5.1).
///
/// `JSON` is a plain object with two own methods and
/// `JSON[Symbol.toStringTag] === "JSON"`; it is neither callable nor a
/// constructor.
pub fn register_json(heap: &mut Heap) -> Value {
    let mut json = OrdinaryObject::new();
    if let Some(proto) = crate::builtins::wrapper_prototype(heap, "Object") {
        json.set_prototype(Some(proto));
    }

    // `toJSON` / `replacer` / `reviver` 都是用户代码，实现在 VM。
    let parse = Value::Object(heap.alloc(Object::NativeFunction(
        crate::vm::object::NativeFunctionObject::new("JSON.parse", crate::vm::native::VmSlot::JsonParse.entry(), 2, "parse"),
    )));
    let stringify = Value::Object(heap.alloc(Object::NativeFunction(
        crate::vm::object::NativeFunctionObject::new("JSON.stringify", crate::vm::native::VmSlot::JsonStringify.entry(), 3, "stringify"),
    )));
    let _ = json.define_property(heap, PropertyKey::well_known("parse").expect("well-known name"), super::method_descriptor(parse));
    let _ = json.define_property(heap, PropertyKey::well_known("stringify").expect("well-known name"),
        super::method_descriptor(stringify),
    );
    let _ = json.define_property(heap, crate::builtins::to_string_tag_symbol_key(),
        PropertyDescriptor {
            value: Value::string("JSON"),
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );

    Value::Object(heap.alloc(Object::Ordinary(json)))
}

// ─────────────────────────────────────────────────────────
// Quoting / numbers (shared with the VM serializer)
// ─────────────────────────────────────────────────────────

/// Append `value` as a JSON string literal (`QuoteJSONString`).


// ─────────────────────────────────────────────────────────
// Data-only serializer (builtin dispatch path)
// ─────────────────────────────────────────────────────────

/// `JSON.stringify(value)` for plain data: no `toJSON`, no `replacer`, no
/// accessors. `None` means "the value is not serializable" (`undefined`, a
/// function or a symbol), which callers turn into `undefined` or `null`
/// depending on where the value sits.
pub fn json_stringify(heap: &mut Heap, value: &Value) -> Result<Option<String>, RuntimeError> {
    let mut stack = Vec::new();
    serialize(heap, value, &mut stack)
}

fn serialize(
    heap: &mut Heap,
    value: &Value,
    stack: &mut Vec<Value>,
) -> Result<Option<String>, RuntimeError> {
    match value {
        Value::Undefined | Value::Symbol(_) => Ok(None),
        Value::Null => Ok(Some("null".to_string())),
        Value::Bool(b) => Ok(Some(if *b { "true" } else { "false" }.to_string())),
        Value::Number(n) => Ok(Some(json_number(*n))),
        Value::String(s) => {
            let mut out = String::new();
            crate::vm::convert::quote_json_wtf8(&s, &mut out);
            Ok(Some(out))
        }
        Value::Object(obj_ref) => {
            let kind = obj_ref.borrow().kind();
            match kind {
                // Wrapper objects serialize as their primitive.
                ObjectKind::Number => Ok(Some(json_number(value.to_number_primitive()))),
                // The wrapped primitive, not `to_boolean` (always true for an
                // object).
                ObjectKind::Boolean => Ok(Some(
                    if value.to_number_primitive() != 0.0 {
                        "true"
                    } else {
                        "false"
                    }
                    .to_string(),
                )),
                ObjectKind::Function => Ok(None),
                ObjectKind::String => {
                    let mut out = String::new();
                    quote_json_string(&value.to_js_string_primitive(), &mut out);
                    Ok(Some(out))
                }
                _ => {
                    if stack.iter().any(|v| v.strict_eq(value)) {
                        return Err(RuntimeError::TypeError(
                            "Converting circular structure to JSON".to_string(),
                        ));
                    }
                    stack.push(value.clone());
                    let result = if kind == ObjectKind::Array {
                        serialize_array(heap, value, stack)
                    } else {
                        serialize_object(heap, value, stack)
                    };
                    stack.pop();
                    result
                }
            }
        }
    }
}

/// `EnumerableOwnPropertyNames(value, key)`, in ordinary order (integer indices
/// ascending, then the remaining strings in insertion order).
pub fn own_enumerable_string_keys(
    heap: &mut Heap,
    value: &Value,
) -> Vec<(PropertyKey, String)> {
    let Value::Object(obj_ref) = value else {
        return Vec::new();
    };
    let borrowed = obj_ref.borrow();
    borrowed
        .own_keys()
        .into_iter()
        .filter_map(|key| {
            let name = match &key {
                PropertyKey::Str(atom) => heap.resolve(*atom).to_string(),
                // 索引键（`Index`）也要输出 —— 它们是普通（非 Symbol）键。
                PropertyKey::Index(index) => index.to_string(),
                PropertyKey::Symbol(_) => return None,
            };
            if borrowed.property_get(&key).is_some_and(|d| d.enumerable) {
                // 键本身一起带出去：调用方直接用它查值，不必把名字重新驻留一遍。
                Some((key, name))
            } else {
                None
            }
        })
        .collect()
}

fn serialize_array(
    heap: &mut Heap,
    value: &Value,
    stack: &mut Vec<Value>,
) -> Result<Option<String>, RuntimeError> {
    let len = match value {
        Value::Object(obj_ref) => obj_ref
            .borrow()
            .property_get(&PropertyKey::well_known("length").expect("well-known name"))
            .map(|d| d.value.to_number_primitive())
            .unwrap_or(0.0),
        _ => 0.0,
    };
    let mut partial = Vec::new();
    for index in 0..(len.max(0.0) as u64) {
        let element = match value {
            Value::Object(obj_ref) => obj_ref
                .borrow()
                .property_get(&PropertyKey::element(heap, index))
                .map(|d| d.value)
                .unwrap_or(Value::Undefined),
            _ => Value::Undefined,
        };
        partial.push(serialize(heap, &element, stack)?.unwrap_or_else(|| "null".to_string()));
    }
    Ok(Some(format!("[{}]", partial.join(","))))
}

fn serialize_object(
    heap: &mut Heap,
    value: &Value,
    stack: &mut Vec<Value>,
) -> Result<Option<String>, RuntimeError> {
    let mut partial = Vec::new();
    for (key, name) in own_enumerable_string_keys(heap, value) {
        let entry = match value {
            Value::Object(obj_ref) => obj_ref
                .borrow()
                .property_get(&key)
                .map(|d| d.value)
                .unwrap_or(Value::Undefined),
            _ => Value::Undefined,
        };
        if let Some(serialized) = serialize(heap, &entry, stack)? {
            let mut quoted = String::new();
            quote_json_string(&name, &mut quoted);
            partial.push(format!("{quoted}:{serialized}"));
        }
    }
    Ok(Some(format!("{{{}}}", partial.join(","))))
}
