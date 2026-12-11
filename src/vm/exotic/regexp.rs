//! RegExp exotic 对象的构造（无用户代码）。

use std::cell::RefMut;

use crate::RuntimeError;
use crate::vm::convert::wrapper_prototype;
use crate::vm::gc::{Heap, Object};
use crate::vm::object::{ArrayObject, JSObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

/// Normalise flags: drop duplicates, keep the source order, reject anything
/// outside the ES set (ES 22.2.1.1 step 6 would throw; we throw too).
fn normalise_flags(flags: &str) -> Result<String, RuntimeError> {
    let mut out = String::new();
    for c in flags.chars() {
        if !matches!(c, 'd' | 'g' | 'i' | 'm' | 's' | 'u' | 'v' | 'y') {
            return Err(RuntimeError::SyntaxError(format!(
                "Invalid regular expression flags: {flags}"
            )));
        }
        if !out.contains(c) {
            out.push(c);
        }
    }
    Ok(out)
}

/// `new RegExp(pattern[, flags])`, and `RegExp(...)` without `new`.
///
/// A `RegExp` argument is copied (with the flags defaulting to the argument's),
/// which is the ES behaviour and what makes `new RegExp(re, 'g')` work.
pub fn regexp_construct_value(heap: &mut Heap, args: &[Value], proto: Option<Value>) -> Result<Value, RuntimeError> {
    let (source, flags) = match args.first() {
        // `new RegExp(undefined)` / `RegExpCreate(undefined)` is the empty
        // pattern (`/(?:)/`), not the literal text "undefined".
        None | Some(Value::Undefined) => (
            String::new(),
            match args.get(1) {
                Some(f) if !f.is_undefined() => normalise_flags(&f.to_js_string())?,
                _ => String::new(),
            },
        ),
        Some(Value::Object(obj))
            if obj.borrow().kind() == crate::vm::property::ObjectKind::RegExp =>
        {
            let (source, own_flags) = {
                let borrowed = obj.borrow();
                let re = borrowed.as_regexp()
                    .expect("ObjectKind::RegExp implies RegExpObject");
                (re.source.clone(), re.flags.clone())
            };
            // ES 22.2.1.1: with a RegExp argument, `flags` must be undefined.
            let flags = match args.get(1) {
                Some(v) if !v.is_undefined() => normalise_flags(&v.to_js_string())?,
                _ => own_flags,
            };
            (source, flags)
        }
        Some(v) => (
            v.to_js_string(),
            match args.get(1) {
                Some(f) if !f.is_undefined() => normalise_flags(&f.to_js_string())?,
                _ => String::new(),
            },
        ),
    };
    // `RegExpCreate` uses `%RegExp.prototype%` when no explicit prototype is
    // given (ES 22.2.1.1 step 4 / `OrdinaryCreateFromConstructor` default). A
    // regexp with a null `[[Prototype]]` has no `test` / `exec` / `@@match` at
    // all — `"abc".match("b")` builds one through this path and then dispatches
    // `@@match` on it, which found nothing.
    let proto = match proto {
        Some(Value::Object(p)) => Some(p),
        _ => wrapper_prototype(heap, "RegExp"),
    };
    Ok(Value::Object(heap.alloc(Object::RegExp(
        crate::vm::object::RegExpObject::new(source, flags, proto),
    ))))
}

/// ES 22.2.5：`source` / `flags` / `global` / … 是 `RegExp.prototype` 上的
/// accessor，`get` 读取接收者的 [[OriginalSource]] / [[OriginalFlags]]。
/// `RegExp.prototype` 自身是空正则（source `"(?:)"`、flags `""`）。
pub fn regexp_prototype_getter(this: &Value, prop: &str) -> Result<Value, RuntimeError> {
    let (source, flags) = match this {
        Value::Object(obj_ref) => {
            let borrowed = obj_ref.borrow();
            match borrowed.as_regexp() {
                Some(re) => (re.source.clone(), re.flags.clone()),
                None => ("(?:)".to_string(), String::new()),
            }
        }
        _ => ("(?:)".to_string(), String::new()),
    };
    let has_flag = |c: char| Value::Bool(flags.contains(c));
    Ok(match prop {
        "source" => Value::string(&source),
        "flags" => Value::string(&flags),
        "global" => has_flag('g'),
        "ignoreCase" => has_flag('i'),
        "multiline" => has_flag('m'),
        "sticky" => has_flag('y'),
        "unicode" => has_flag('u'),
        "dotAll" => has_flag('s'),
        _ => {
            return Err(RuntimeError::InternalError(format!(
                "unknown RegExp prototype getter: {prop}"
            )))
        }
    })
}

/// True when `this` is a `RegExp` instance.
pub fn is_regexp_receiver(this: &Value) -> bool {
    matches!(this, Value::Object(obj)
        if obj.borrow().kind() == crate::vm::property::ObjectKind::RegExp)
}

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

/// The match array for one set of captures: the groups, plus `index` / `input`.
pub(crate) fn match_array(heap: &mut Heap, captures: &regex::Captures, text: &str) -> Value {
    let mut elements: Vec<Value> = Vec::new();
    for i in 0..captures.len() {
        elements.push(match captures.get(i) {
            Some(m) => Value::string(m.as_str()),
            None => Value::Undefined,
        });
    }
    let mut array = ArrayObject::from_vec(elements);
    let index = captures.get(0).map(|m| m.start()).unwrap_or(0) as f64;
    // Same shape `exec` produces, including `groups` being present and
    // `undefined` when the pattern has no named groups.
    for (key, value) in [
        ("index", Value::Number(index)),
        ("input", Value::string(text)),
        ("groups", Value::Undefined),
    ] {
        let prop_key = PropertyKey::intern(heap, key);
        let _ = array.define_property(heap, prop_key,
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

/// Every match of a global pattern over `text`, as match arrays (ES 22.2.5.8).
///
/// Serves both entry points, which are the same algorithm with the arguments
/// swapped: `String.prototype.matchAll(re)` (receiver is the string) and
/// `RegExp.prototype[Symbol.matchAll](s)` (receiver is the regexp).
///
/// The matches are collected eagerly and the VM turns them into an iterator. The
/// spec's iterator is lazy and advances a *clone* of the regexp, so a snapshot
/// is observationally equivalent for every use except mutating the pattern
/// mid-iteration.
pub fn match_all_matches(
    heap: &mut Heap,
    this: &Value,
    args: &[Value],
    regexp_proto: Option<Value>,
) -> Result<Vec<Value>, RuntimeError> {
    let (regexp_val, text) = if is_regexp_receiver(this) {
        (
            this.clone(),
            args.first().map(|v| v.to_js_string()).unwrap_or_default(),
        )
    } else {
        let text = this.to_js_string();
        let pattern = args.first().cloned().unwrap_or(Value::Undefined);
        // A non-RegExp argument is coerced with a fresh `g` (step 2): the whole
        // point of `matchAll` is *all* matches, so the flag is added for the
        // caller instead of rejecting the argument.
        let re = if is_regexp_receiver(&pattern) {
            pattern
        } else {
            regexp_construct_value(heap, &[pattern, Value::string("g")], regexp_proto)?
        };
        (re, text)
    };
    let re = as_regexp(&regexp_val, "matchAll")?;
    if !re.is_global() {
        return Err(RuntimeError::TypeError(
            "String.prototype.matchAll called with a non-global RegExp argument".to_string(),
        ));
    }
    let matcher = match re.compiled.clone() {
        Some(m) => m,
        None => {
            return Err(RuntimeError::TypeError(format!(
                "RegExp.prototype.matchAll: pattern {:?} is not supported by this engine",
                re.source
            )))
        }
    };
    // The iteration runs on a *clone* (step 3), so the receiver's own
    // `lastIndex` is left where it was.
    let mut from = re.last_index.max(0.0) as usize;
    let mut out: Vec<Value> = Vec::new();
    while from <= text.len() {
        let Some(captures) = matcher.captures_at(text.as_str(), from) else {
            break;
        };
        let whole = captures.get(0).expect("a match implies group 0");
        out.push(match_array(heap, &captures, &text));
        // An empty match would never advance, so the spec steps `lastIndex` by
        // one code unit in that case (step 6.a.ii).
        from = if whole.end() == whole.start() {
            whole.end() + 1
        } else {
            whole.end()
        };
    }
    Ok(out)
}
