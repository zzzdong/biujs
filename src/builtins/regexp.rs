//! `RegExp` (ES 22.2) and the regex-aware `String.prototype` methods.
//!
//! The engine has no pattern compiler of its own: `RegExpObject` holds a
//! `regex::Regex`. That covers the everyday shapes — character classes,
//! quantifiers, alternation, groups — but not the constructs JS has and the
//! crate cannot express (lookaround, backreferences); those are reported as
//! unsupported rather than silently mismatching.
//!
//! `lastIndex` is a real slot on the object (it drives `g`/`y` matching), so it
//! is intercepted in `property_get` / `property_set` instead of being an own
//! property — otherwise `re.lastIndex = 3` would never reach the matcher.

pub use crate::vm::exotic::regexp::match_all_matches;
pub(crate) use crate::vm::exotic::regexp::as_regexp;

pub use crate::vm::exotic::regexp::{is_regexp_receiver, regexp_prototype_getter};

use std::cell::{RefCell, RefMut};
use std::rc::Rc;

use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::{ArrayObject, JSObject, NativeFunctionObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

/// `RegExp.prototype` 只读访问器的内建函数名前缀；后缀是属性名，
/// `call_native_by_name` 按前缀分派到 [`regexp_prototype_getter`]。
pub const REGEXP_GETTER_PREFIX: &str = "__regexp_get__";





pub use crate::vm::exotic::regexp::regexp_construct_value;



/// The matcher, or a TypeError for a pattern the crate cannot compile
/// (lookaround, backreferences, …).
fn compiled<'a>(
    this: &'a Value,
    method: &str,
) -> Result<RefMut<'a, crate::vm::object::RegExpObject>, RuntimeError> {
    let re = as_regexp(this, method)?;
    if re.compiled.is_none() {
        return Err(RuntimeError::TypeError(format!(
            "RegExp.prototype.{method}: pattern {:?} is not supported by this engine",
            re.source
        )));
    }
    Ok(re)
}

pub fn regexp_test(this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let text = args.first().map(|v| v.to_js_string_primitive()).unwrap_or_default();
    let mut re = compiled(this, "test")?;
    let matcher = re.compiled.clone().expect("checked above");
    let from = if re.is_global() || re.is_sticky() {
        re.last_index.max(0.0) as usize
    } else {
        0
    };
    let found = matcher.find_at(text.as_str(), from).map(|m| m.end());
    // A `y` match has to start exactly at `lastIndex`; `g` merely resumes there.
    let hit = match found {
        Some(_) if re.is_sticky() => {
            matcher.find_at(text.as_str(), from).map(|m| m.start()) == Some(from)
        }
        Some(_) => true,
        None => false,
    };
    if hit {
        if let Some(end) = found {
            if re.is_global() || re.is_sticky() {
                re.last_index = end as f64;
            }
        }
        Ok(Value::Bool(true))
    } else {
        // No match resets `lastIndex` (ES 22.2.5.2 step 11).
        if re.is_global() || re.is_sticky() {
            re.last_index = 0.0;
        }
        Ok(Value::Bool(false))
    }
}

/// `exec` answers the match array (`0`, `1`… plus `index` and `input`) or null.
pub fn regexp_exec(
    heap: &mut Heap,
    this: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let text = args.first().map(|v| v.to_js_string_primitive()).unwrap_or_default();
    let mut re = compiled(this, "exec")?;
    let matcher = re.compiled.clone().expect("checked above");
    let from = if re.is_global() || re.is_sticky() {
        re.last_index.max(0.0) as usize
    } else {
        0
    };
    let captures = matcher.captures_at(text.as_str(), from);
    let Some(captures) = captures else {
        if re.is_global() || re.is_sticky() {
            re.last_index = 0.0;
        }
        return Ok(Value::Null);
    };
    // A `y` match must start exactly at `lastIndex`.
    if re.is_sticky() && captures.get(0).map(|m| m.start()) != Some(from) {
        re.last_index = 0.0;
        return Ok(Value::Null);
    }
    let whole = captures.get(0).expect("a match implies group 0");
    let mut elements: Vec<Value> = Vec::new();
    for i in 0..captures.len() {
        elements.push(match captures.get(i) {
            Some(m) => Value::string(m.as_str()),
            None => Value::Undefined,
        });
    }
    let mut array = ArrayObject::from_vec(elements);
    let _ = array.define_property(heap, PropertyKey::well_known("index").expect("well-known name"),
        PropertyDescriptor {
            value: Value::Number(whole.start() as f64),
            writable: true,
            enumerable: true,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
    let _ = array.define_property(heap, PropertyKey::well_known("input").expect("well-known name"),
        PropertyDescriptor {
            value: Value::string(&text),
            writable: true,
            enumerable: true,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
    if re.is_global() || re.is_sticky() {
        re.last_index = whole.end() as f64;
    }
    Ok(Value::Object(heap.alloc(Object::Array(array))))
}





/// `Symbol.matchAll` — the id the well-known symbol table in `builtins::mod`
/// registers for it.
const MATCH_ALL_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0009;

/// `toString`: `/source/flags` (ES 22.2.5.14).
pub fn regexp_to_string(this: &Value) -> Result<Value, RuntimeError> {
    let re = as_regexp(this, "toString")?;
    Ok(Value::string(&format!("/{}/{}", re.source, re.flags)))
}

pub fn register_regexp_prototype(proto: &Gc<Object>, heap: &mut Heap) {
    super::set_prototype_method_impl(proto, heap, "test", crate::vm::native::NativeEntry::Vm(crate::builtins::dispatch::legacy_proto_entry("test").expect("legacy proto op")), 0, "test");
    super::set_prototype_method_impl(proto, heap, "exec", crate::vm::native::NativeEntry::Vm(crate::builtins::dispatch::legacy_proto_entry("exec").expect("legacy proto op")), 0, "exec");
    super::set_prototype_method_impl(proto, heap, "toString", crate::vm::native::NativeEntry::Vm(crate::builtins::dispatch::legacy_proto_entry("toString").expect("legacy proto op")), 0, "toString");
    // `RegExp.prototype[Symbol.matchAll]` is the other entry point of the same
    // algorithm (`String.prototype.matchAll` delegates to it). Handled by the
    // VM for the same reason: the result is an iterator.
    //
    // It has to be defined under the *symbol key*: registering it as the method
    // name "Symbol.matchAll" put it on the wrong key, and `re[Symbol.matchAll]`
    // then found nothing.
    let match_all = super::method_descriptor(Value::Object(heap.alloc(Object::NativeFunction(
        NativeFunctionObject::new(&format!(
            "{}{}",
            super::PROTO_METHOD_PREFIX,
            "matchAll"
        ), crate::vm::native::VmSlot::MatchAll.entry(), 1, "matchAll"),
    ))));
    let _ = proto
        .borrow_mut()
        .define_property(heap, PropertyKey::Symbol(MATCH_ALL_SYMBOL_ID), match_all);

    // `RegExp.prototype[Symbol.match]` / `[Symbol.replace]` / `[Symbol.search]` /
    // `[Symbol.split]` (ES 22.2.5.x). These are what the four `String.prototype`
    // methods dispatch through, so a **user** object carrying e.g.
    // `[Symbol.replace]` takes over the operation instead of being coerced to a
    // string. The implementations live in the VM (`call_native_by_name`): a
    // function replacer has to call back into JS, which a builtin cannot do.
    //
    // The native name is the symbol's own name (`"Symbol.replace"`), not the
    // property name: `RegExp.prototype.replace` does not exist, and dispatch is
    // by native name.
    use crate::vm::native::SpecialOp;
    for (key, native, length, display, op) in [
        (super::match_symbol_key(), "Symbol.match", 1, "match", SpecialOp::RegExpMatch),
        (super::replace_symbol_key(), "Symbol.replace", 1, "replace", SpecialOp::RegExpReplace),
        (super::search_symbol_key(), "Symbol.search", 1, "search", SpecialOp::RegExpSearch),
        (super::split_symbol_key(), "Symbol.split", 1, "split", SpecialOp::RegExpSplit),
    ] {
        let desc = super::method_descriptor(Value::Object(
            heap.alloc(Object::NativeFunction(
                NativeFunctionObject::new(native, crate::vm::native::NativeEntry::VmSpecial(op), length, display),
            )),
        ));
        let _ = proto.borrow_mut().define_property(heap, key, desc);
    }

    // ES 22.2.5：`source` / `flags` / `global` / … 是 `RegExp.prototype` 上的
    // 只读 accessor。以前一个都没注册，`RegExp.prototype.source` 是 undefined，
    // `Object.getOwnPropertyDescriptor` 也查不到（15.2.3.3-4-212..215）。
    use crate::vm::native::RegExpProp;
    for prop in [
        RegExpProp::Source,
        RegExpProp::Flags,
        RegExpProp::Global,
        RegExpProp::IgnoreCase,
        RegExpProp::Multiline,
        RegExpProp::Sticky,
        RegExpProp::Unicode,
        RegExpProp::DotAll,
    ] {
        let name = prop.as_str();
        let getter = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new(&format!("{REGEXP_GETTER_PREFIX}{name}"), crate::vm::native::NativeEntry::State(
                    crate::vm::native::NativeState::RegExpGetter(prop),
                ), 0, format!("{REGEXP_GETTER_PREFIX}{name}")),
        )));
        let desc = PropertyDescriptor {
            value: Value::Undefined,
            writable: false,
            enumerable: false,
            configurable: true,
            getter: Some(getter),
            setter: None,
        };
        let key = PropertyKey::intern(heap, name);
        let _ = proto.borrow_mut().define_property(heap, key, desc);
    }
}

pub fn register_regexp_statics(ctor: &Value, _heap: &mut Heap) {
    // `RegExp` has no own static methods in ES6; nothing to do. The hook exists
    // so the registration site reads like the other constructors'.
    let _ = ctor;
}

// ── 正则感知的 String.prototype 方法 ───────────────────────────────────────
//
// ES routes these through `Symbol.match` / `Symbol.search` / `Symbol.replace` /
// `Symbol.split` on the RegExp; the engine has no symbol-method dispatch for
// them yet, so the four are recognised here by the *shape of the argument*.

pub use crate::vm::exotic::regexp::{regexp_match, regexp_replace, regexp_search, regexp_split};


