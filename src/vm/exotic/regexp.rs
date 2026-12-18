//! RegExp exotic object state and matcher access.
//!
//! The observable algorithms live in [`protocol`].  This module owns the
//! object-level facts (is this receiver a RegExp? what matcher is installed?)
//! and the later `matchAll` helper retained by the String prototype.

pub(crate) mod protocol;

use std::cell::RefMut;

use crate::RuntimeError;
use crate::vm::convert::wrapper_prototype;
use crate::vm::gc::{Heap, Object};
use crate::vm::object::{ArrayObject, JSObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::regex_translate::Captures;
use crate::vm::regexp_flags::RegExpFlags;
use crate::vm::value::Value;

/// True when `this` has the RegExp internal slots.
pub fn is_regexp_receiver(this: &Value) -> bool {
    matches!(this, Value::Object(obj)
        if obj.borrow().kind() == crate::vm::property::ObjectKind::RegExp)
}

/// Borrow the RegExp matcher state after a brand check.
pub(crate) fn as_regexp<'a>(
    this: &'a Value,
    method: &str,
) -> Result<RefMut<'a, crate::vm::object::RegExpObject>, RuntimeError> {
    let Value::Object(obj_ref) = this else {
        return Err(RuntimeError::TypeError(format!(
            "RegExp.prototype.{method} called on a non-object"
        )));
    };
    let borrowed = obj_ref.borrow_mut();
    if borrowed.kind() != crate::vm::property::ObjectKind::RegExp {
        return Err(RuntimeError::TypeError(format!(
            "RegExp.prototype.{method} called on an incompatible receiver"
        )));
    }
    Ok(RefMut::map(borrowed, |obj| {
        obj.as_regexp_mut()
            .expect("ObjectKind::RegExp implies RegExpObject")
    }))
}

/// Allocate a RegExp from already validated primitive source and flags.
///
/// This is the literal/`RegExpCreate` fast path.  The public constructor uses
/// the VM protocol because pattern and flags conversions are observable.
pub(crate) fn regexp_alloc(
    heap: &mut Heap,
    source: String,
    flags: RegExpFlags,
    prototype: Option<crate::vm::gc::Gc<Object>>,
) -> Result<Value, RuntimeError> {
    let regexp = crate::vm::object::RegExpObject::new(source, flags, prototype)
        .map_err(RuntimeError::SyntaxError)?;
    Ok(Value::Object(heap.alloc(Object::RegExp(regexp))))
}

/// The match array for one set of captures: the groups, plus `index` / `input`.
pub(crate) fn match_array(heap: &mut Heap, captures: &Captures<'_>, text: &str) -> Value {
    let mut elements: Vec<Value> = Vec::new();
    for index in 0..captures.len() {
        elements.push(match captures.get(index) {
            Some(part) => Value::string(part.as_str()),
            None => Value::Undefined,
        });
    }
    let mut array = ArrayObject::from_vec(elements);
    let index = captures
        .get(0)
        .map(|part| text[..part.start()].encode_utf16().count())
        .unwrap_or(0) as f64;
    for (key, value) in [
        ("index", Value::Number(index)),
        ("input", Value::string(text)),
    ] {
        let property_key = PropertyKey::intern(heap, key);
        let _ = array.define_property(
            heap,
            property_key,
            PropertyDescriptor {
                value,
                writable: true,
                enumerable: true,
                configurable: true,
                getter: None,
                setter: None,
            },
        );
    }
    Value::Object(heap.alloc(Object::Array(array)))
}

/// Every match of a global pattern over `text`.
///
/// `String.prototype.matchAll` is later than the ES2015 target, but the
/// intrinsic is already part of the realm and the helper is kept small and
/// independent from the ES2015 protocol implementation.
pub fn match_all_matches(
    heap: &mut Heap,
    this: &Value,
    args: &[Value],
    regexp_proto: Option<Value>,
) -> Result<Vec<Value>, RuntimeError> {
    let (regexp, text) = if is_regexp_receiver(this) {
        (
            this.clone(),
            args.first()
                .map(|value| value.to_js_string_primitive())
                .unwrap_or_default(),
        )
    } else {
        let text = this.to_js_string_primitive();
        let pattern = args.first().cloned().unwrap_or(Value::Undefined);
        let regexp = if is_regexp_receiver(&pattern) {
            pattern
        } else {
            let source = pattern.to_js_string_primitive();
            let flags = RegExpFlags::parse("g").expect("the global flag is valid");
            let prototype = match regexp_proto {
                Some(Value::Object(object)) => Some(object),
                _ => wrapper_prototype(heap, "RegExp"),
            };
            regexp_alloc(heap, source, flags, prototype)?
        };
        (regexp, text)
    };
    let regexp = as_regexp(&regexp, "matchAll")?;
    if !regexp.is_global() {
        return Err(RuntimeError::TypeError(
            "String.prototype.matchAll called with a non-global RegExp argument".to_string(),
        ));
    }
    let matcher = regexp.compiled.clone();
    let last_index_key = PropertyKey::well_known("lastIndex").expect("lastIndex is well-known");
    let last_index = regexp
        .property_get(&last_index_key)
        .map(|descriptor| descriptor.value)
        .unwrap_or(Value::Number(0.0))
        .to_number_primitive()
        .max(0.0) as usize;
    let mut from = last_index;
    let mut output = Vec::new();
    while from <= text.len() {
        let Some(captures) = matcher.captures_at(text.as_str(), from) else {
            break;
        };
        let whole = captures.get(0).expect("a match implies group 0");
        output.push(match_array(heap, &captures, &text));
        from = if whole.end() == whole.start() {
            whole.end() + 1
        } else {
            whole.end()
        };
    }
    Ok(output)
}
