//! `Reflect` (ES 28.1) — the internal methods as functions.
//!
//! `Object.*` does the same operations with a *coercing* receiver and an
//! "answer the object" convention; `Reflect.*` insists on a real object, does no
//! coercion of the target, and answers a boolean where the operation can fail.
//! That is exactly what makes it the right basis for `Proxy` handlers, which is
//! why it goes in first.
//!
//! The methods that run user code (`get` / `set` / `apply` / `construct` /
//! `defineProperty`, whose descriptor may be an accessor) are dispatched by the
//! VM; the rest are here.

use std::rc::Rc;

use crate::vm::object::{ArrayObject, JSObject, NativeFunctionObject, OrdinaryObject};
use crate::vm::native::NativeEntry;
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::{SymbolData, Value};
use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};

/// The methods the VM has to run, so both halves agree on the spelling.
pub const VM_METHODS: [(&str, usize); 5] = [("get", 2), ("set", 3), ("apply", 3), ("construct", 2), ("defineProperty", 3)];

/// The builtin-only methods, in the order `Reflect` lists them.
pub const BUILTIN_METHODS: [(&str, usize, fn(&mut Heap, &[Value]) -> Result<Value, RuntimeError>); 8] = [
    ("has", 2, reflect_has),
    ("deleteProperty", 2, reflect_delete_property),
    ("ownKeys", 1, reflect_own_keys),
    ("getOwnPropertyDescriptor", 2, reflect_get_own_property_descriptor),
    ("getPrototypeOf", 1, reflect_get_prototype_of),
    ("setPrototypeOf", 2, reflect_set_prototype_of),
    ("isExtensible", 1, reflect_is_extensible),
    ("preventExtensions", 1, reflect_prevent_extensions),
];

/// `Reflect.*` addresses its target by index, and every method starts with "If
/// Type(target) is not Object, throw a TypeError" — no coercion, unlike
/// `Object.keys(1)` (ES 28.1.1).
pub fn target_of(args: &[Value], method: &str) -> Result<Gc<Object>, RuntimeError> {
    match args.first() {
        Some(Value::Object(obj_ref)) => Ok(*obj_ref),
        Some(other) => Err(RuntimeError::TypeError(format!(
            "Reflect.{method} called on {}",
            other.type_of()
        ))),
        None => Err(RuntimeError::TypeError(format!(
            "Reflect.{method} requires an object"
        ))),
    }
}

/// `ToPropertyKey`: a symbol stays a symbol, everything else becomes a string.
fn key_from_value(heap: &mut Heap, value: &Value) -> PropertyKey {
    match value {
        Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
        other => PropertyKey::intern(heap, &other.to_js_string()),
    }
}

/// `Reflect.has(target, key)` (ES 28.1.10) — the `in` operator.
pub fn reflect_has(heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    let target = target_of(args, "has")?;
    let key = key_from_value(heap, args.get(1).unwrap_or(&Value::Undefined));
    let has = crate::vm::prototype::internal_has_property(target, &key)
        .map_err(RuntimeError::TypeError)?;
    Ok(Value::Bool(has))
}

/// `Reflect.deleteProperty(target, key)` (ES 28.1.3) — `delete`, but it answers
/// `false` instead of throwing in strict mode.
pub fn reflect_delete_property(heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    let target = target_of(args, "deleteProperty")?;
    let key = key_from_value(heap, args.get(1).unwrap_or(&Value::Undefined));
    // `[[Delete]]` answers `true` for an absent property — the rule lives in
    // `internal_delete`, shared with the `delete` operator, which had answered
    // `false` there too.
    let deleted = crate::vm::prototype::internal_delete(heap, target, &key)
        .map_err(RuntimeError::TypeError)?;
    Ok(Value::Bool(deleted))
}

/// `Reflect.ownKeys(target)` (ES 28.1.11): every own key — non-enumerable and
/// symbol ones included — as strings first, then symbols.
pub fn reflect_own_keys(heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    let target = target_of(args, "ownKeys")?;
    let keys = target.borrow().own_keys();
    let mut strings: Vec<Value> = Vec::new();
    let mut symbols: Vec<Value> = Vec::new();
    for key in keys {
        match key {
            PropertyKey::Symbol(id) => {
                // A key carries only the id; the value is rebuilt from it. Two
                // symbols are equal exactly when their ids are, so the rebuilt
                // value is `===` the one used to create the property.
                symbols.push(Value::Symbol(Rc::new(SymbolData::new(None, id))));
            }
            PropertyKey::Index(index) => strings.push(Value::string(&index.to_string())),
            PropertyKey::Str(atom) => strings.push(Value::string(heap.resolve(atom))),
        }
    }
    strings.extend(symbols);
    Ok(Value::Object(heap.alloc(Object::Array(
        ArrayObject::from_vec(strings),
    ))))
}

/// `Reflect.getOwnPropertyDescriptor(target, key)` (ES 28.1.5) — the same answer
/// as `Object.getOwnPropertyDescriptor`, without the `ToObject` on the target.
pub fn reflect_get_own_property_descriptor(heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    let target = target_of(args, "getOwnPropertyDescriptor")?;
    let key = key_from_value(heap, args.get(1).unwrap_or(&Value::Undefined));
    let descriptor = target.borrow().property_get(&key);
    Ok(super::object::descriptor_to_value(heap, descriptor))
}

/// `Reflect.getPrototypeOf(target)` (ES 28.1.6).
pub fn reflect_get_prototype_of(_heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    let target = target_of(args, "getPrototypeOf")?;
    let proto = target.borrow().get_prototype();
    Ok(match proto {
        Some(proto) => Value::Object(proto),
        None => Value::Null,
    })
}

/// `Reflect.setPrototypeOf(target, proto)` (ES 28.1.13) — a boolean, whereas
/// `Object.setPrototypeOf` throws.
pub fn reflect_set_prototype_of(_heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    let target = target_of(args, "setPrototypeOf")?;
    let proto = args.get(1).cloned().unwrap_or(Value::Undefined);
    let new_proto = match &proto {
        Value::Null => None,
        Value::Object(obj_ref) => Some(*obj_ref),
        other => {
            return Err(RuntimeError::TypeError(format!(
                "Object prototype may only be an Object or null: {}",
                other.to_js_string()
            )))
        }
    };
    // A prototype chain that reaches the object itself would loop forever on
    // every later lookup. `[[SetPrototypeOf]]` *refuses* it (ES 10.1.2.1 step 6),
    // which `Reflect` reports as `false` and `Object.setPrototypeOf` throws.
    // 两个入口共用同一份判定（`Object.setPrototypeOf` 那边是同一行）。
    if new_proto.is_some_and(|proto| {
        crate::vm::prototype::prototype_chain_contains(proto, target)
    }) {
        return Ok(Value::Bool(false));
    }
    // "相同 ⇒ true / 不可扩展 ⇒ false" 只在 `ObjectHeader` 里实现一次。
    Ok(Value::Bool(target.borrow_mut().set_prototype(new_proto)))
}

/// `Reflect.isExtensible(target)` (ES 28.1.7).
pub fn reflect_is_extensible(_heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    let target = target_of(args, "isExtensible")?;
    let extensible = target.borrow().is_extensible();
    Ok(Value::Bool(extensible))
}

/// `Reflect.preventExtensions(target)` (ES 28.1.12).
pub fn reflect_prevent_extensions(_heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    let target = target_of(args, "preventExtensions")?;
    target.borrow_mut().prevent_extensions();
    Ok(Value::Bool(true))
}

/// The `Reflect` namespace object (ES 28.1): an ordinary object with thirteen
/// methods, none of them enumerable, and `[Symbol.toStringTag] === "Reflect"`.
///
/// 这四个方法要跑 `ToPropertyKey` / Proxy trap，实现挂在函数对象上；
/// 其余仍由 `call_static_method` 按名找纯实现（`get`/`set`/`apply`/`construct`
/// 这类需要 VM 的还没迁完）。
fn vm_entry_for(name: &str) -> Option<crate::vm::native::NativeEntry> {
    use crate::vm::native::{DescKind, VmSlot};
    Some(match name {
        "has" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.has", coerce: true, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.has").expect("pure static") }))).entry(),
        "deleteProperty" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.deleteProperty", coerce: true, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.deleteProperty").expect("pure static") }))).entry(),
        "getOwnPropertyDescriptor" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.getOwnPropertyDescriptor", coerce: true, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.getOwnPropertyDescriptor").expect("pure static") }))).entry(),
        "defineProperty" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.defineProperty", coerce: true, desc: DescKind::DefineProperty, pure: crate::builtins::dispatch::static_pure_entry("Reflect.defineProperty").expect("pure static") }))).entry(),
        "get" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.get", coerce: true, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.get").expect("pure static") }))).entry(),
        "set" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.set", coerce: true, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.set").expect("pure static") }))).entry(),
        "apply" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.apply", coerce: false, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.apply").expect("pure static") }))).entry(),
        "construct" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.construct", coerce: false, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.construct").expect("pure static") }))).entry(),
        "ownKeys" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.ownKeys", coerce: false, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.ownKeys").expect("pure static") }))).entry(),
        "getPrototypeOf" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.getPrototypeOf", coerce: false, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.getPrototypeOf").expect("pure static") }))).entry(),
        "setPrototypeOf" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.setPrototypeOf", coerce: false, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.setPrototypeOf").expect("pure static") }))).entry(),
        "isExtensible" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.isExtensible", coerce: false, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.isExtensible").expect("pure static") }))).entry(),
        "preventExtensions" => VmSlot::ObjectStatic(Box::leak(Box::new(crate::vm::native::ObjectStaticData { name: "Reflect.preventExtensions", coerce: false, desc: DescKind::None, pure: crate::builtins::dispatch::static_pure_entry("Reflect.preventExtensions").expect("pure static") }))).entry(),
        _ => return None,
    })
}

pub fn create_reflect_object(heap: &mut Heap) -> Value {
    let mut obj = OrdinaryObject::with_class_name("Reflect");
    // `Reflect` is a namespace object, not a constructor: it has no `prototype`
    // property of its own, but it *inherits* from `Object.prototype`
    // (`Object.getPrototypeOf(Reflect) === Object.prototype`).
    obj.set_prototype(crate::builtins::wrapper_prototype(heap, "Object"));
    let names: Vec<(&str, usize)> = BUILTIN_METHODS
        .iter()
        .map(|(name, length, _)| (*name, *length))
        .chain(VM_METHODS.iter().copied())
        .collect();
    for (name, length) in names {
        let key = PropertyKey::intern(heap, name);

        let entry = vm_entry_for(name).unwrap_or_else(|| {
            NativeEntry::Vm(crate::builtins::dispatch::reflect_entry(name).expect("reflect static op"))
        });
        let method = NativeFunctionObject::new(&format!("Reflect.{name}"), entry, length, name.to_string());
        let value = super::method_descriptor(Value::Object(heap.alloc(
            Object::NativeFunction(method),
        )));
        let _ = obj.define_property(heap, key, value);
    }
    let _ = obj.define_property(heap, PropertyKey::Symbol(super::symbol::TO_STRING_TAG_SYMBOL_ID),
        PropertyDescriptor {
            value: Value::string("Reflect"),
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
    Value::Object(heap.alloc(Object::Ordinary(obj)))
}
