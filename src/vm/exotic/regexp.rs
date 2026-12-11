//! RegExp exotic 对象的构造（无用户代码）。

use crate::RuntimeError;
use crate::vm::convert::wrapper_prototype;
use crate::vm::gc::{Heap, Object};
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
