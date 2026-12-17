//! 对象模型的纯辅助：属性描述符、原型访问器与集合接收者校验。

use crate::RuntimeError;
use crate::vm::convert::{descriptor_to_value, to_object};
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::{JSObject, MapObject, SetObject};
use crate::vm::property::{ObjectKind, PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

/// Apply a property descriptor object (as consumed by `Object.defineProperty`
/// and the `properties` argument of `Object.create`) to any object kind.
///
/// Only the attributes the descriptor actually mentions are changed; the
/// others keep the value the existing property already has, and default to
/// `false` for a brand-new property — the ES `[[DefineOwnProperty]]` rule for
/// a partial descriptor.
pub fn apply_property_descriptor(
    heap: &mut Heap,
    obj: &mut Object,
    key: &PropertyKey,
    desc: &Value,
) -> Result<bool, RuntimeError> {
    let desc_ref = match desc {
        Value::Object(o) => o,
        _ => {
            return Err(RuntimeError::TypeError(
                "Property description must be an object".to_string(),
            ));
        }
    };
    let read = |heap: &mut Heap, name: &str| -> Option<Value> {
        desc_ref
            .borrow()
            .property_get(&PropertyKey::intern(heap, name))
            .map(|d| d.value)
    };
    let has = |heap: &mut Heap, name: &str| -> bool {
        desc_ref
            .borrow()
            .property_get(&PropertyKey::intern(heap, name))
            .is_some()
    };

    // Attributes the descriptor does not mention keep the value they already
    // have; for a brand-new property they default to `false` (ES `[[DefineOwnProperty]]`
    // with a partial descriptor).
    let existing = obj.property_get(key);
    let current = |pick: fn(&PropertyDescriptor) -> bool| -> bool {
        existing.as_ref().is_some_and(pick)
    };

    let getter = read(heap, "get");
    let setter = read(heap, "set");
    for (field, value) in [("get", &getter), ("set", &setter)] {
        if let Some(v) = value {
            // ES 6.2.4.6 (ToPropertyDescriptor): the field may only hold a
            // callable or `undefined`; anything else is a TypeError. The VM's
            // own conversion checks this too, but this entry point is also
            // reached directly (class static getters, `Object.create`).
            if !v.is_undefined() && !v.is_callable() {
                return Err(RuntimeError::TypeError(format!(
                    "Object.defineProperty: {field} must be callable or undefined"
                )));
            }
        }
    }

    let mentions_data = has(heap, "value") || has(heap, "writable");
    // ES 6.2.4.6 step 10: mixing accessor fields with `value`/`writable` is an
    // invalid descriptor regardless of the target object.
    if (has(heap, "get") || has(heap, "set")) && mentions_data {
        return Err(RuntimeError::TypeError(
            "Invalid property descriptor: cannot both specify accessors and a value or writable attribute"
                .to_string(),
        ));
    }

    // A descriptor that mentions nothing at all is a no-op on an existing
    // property (`validate_and_apply` step 3), and its *kind* must not be
    // guessed: `defineProperty(o, k, {})` over an accessor property has to
    // keep the accessor instead of replacing it with a data one.
    let existing_is_accessor = existing
        .as_ref()
        .is_some_and(|d| d.getter.is_some() || d.setter.is_some());
    let mentions_nothing = !(has(heap, "get")
        || has(heap, "set")
        || mentions_data
        || has(heap, "enumerable")
        || has(heap, "configurable"));
    if mentions_nothing && existing.is_some() {
        return Ok(true);
    }

    if getter.is_some() || setter.is_some() || (existing_is_accessor && !mentions_data) {
        // Accessor descriptor. Omitting `get`/`set` preserves the half that is
        // already installed, so `defineProperty(o, k, {set})` keeps an existing
        // getter instead of dropping it. A descriptor that only touches
        // `enumerable`/`configurable` is a *generic* one and must not turn an
        // accessor into a data property either.
        let mut current_get = if existing_is_accessor {
            existing.as_ref().and_then(|d| d.getter.clone())
        } else {
            None
        };
        let mut current_set = if existing_is_accessor {
            existing.as_ref().and_then(|d| d.setter.clone())
        } else {
            None
        };
        if let Some(v) = getter {
            current_get = Some(v);
        }
        if let Some(v) = setter {
            current_set = Some(v);
        }

        let mut descriptor = PropertyDescriptor::accessor_descriptor(current_get, current_set);
        descriptor.enumerable = read(heap, "enumerable")
            .map(|v| v.to_boolean())
            .unwrap_or_else(|| current(|d| d.enumerable));
        descriptor.configurable = read(heap, "configurable")
            .map(|v| v.to_boolean())
            .unwrap_or_else(|| current(|d| d.configurable));
        return obj
            .define_property(heap, key.clone(), descriptor)
            .map_err(RuntimeError::from);
    }

    let value = match read(heap, "value") {
        Some(v) => v,
        None => existing.as_ref().map(|d| d.value.clone()).unwrap_or(Value::Undefined),
    };
    let mut descriptor = PropertyDescriptor::data_descriptor(value);
    descriptor.writable = read(heap, "writable")
        .map(|v| v.to_boolean())
        .unwrap_or_else(|| current(|d| d.writable));
    descriptor.enumerable = read(heap, "enumerable")
        .map(|v| v.to_boolean())
        .unwrap_or_else(|| current(|d| d.enumerable));
    descriptor.configurable = read(heap, "configurable")
        .map(|v| v.to_boolean())
        .unwrap_or_else(|| current(|d| d.configurable));
    obj.define_property(heap, key.clone(), descriptor)
        .map_err(RuntimeError::from)
}

pub fn object_define_property(
    heap: &mut Heap,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    if args.len() < 3 {
        return Err(RuntimeError::TypeError(
            "Object.defineProperty requires at least 3 arguments".to_string(),
        ));
    }
    let obj = match &args[0] {
        Value::Object(obj_ref) => obj_ref,
        _ => {
            return Err(RuntimeError::TypeError(
                "Object.defineProperty: first argument must be an object".to_string(),
            ));
        }
    };
    // `ToPropertyKey`: strings pass through, symbols stay symbols, anything
    // else is stringified. Computed class members routinely use symbols.
    let key = match &args[1] {
        Value::String(s) => PropertyKey::intern(heap, &s.to_string_lossy()),
        Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
        other => PropertyKey::intern(heap, &other.to_js_string_primitive()),
    };
    let desc = &args[2];

    // Honour the full descriptor (value/writable/enumerable/configurable and
    // get/set) instead of only copying the value. An *empty* descriptor is
    // valid: it creates the property with every attribute `false`.
    if let Value::Object(_) = desc {
        let desc_val = desc.clone();
        // Every object kind keeps its own property table, so the descriptor
        // survives on arrays, functions and prototype objects too — a class
        // constructor is a `FunctionObject`, and `static get x()` is defined
        // through exactly this path.
        let mut obj_mut = obj.borrow_mut();
        apply_property_descriptor(heap, &mut *obj_mut, &key, &desc_val)?;
    } else {
        return Err(RuntimeError::TypeError(
            "Property description must be an object".to_string(),
        ));
    }

    Ok(Value::Object(*obj))
}

pub fn object_get_own_property_descriptor(
    heap: &mut Heap,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    if args.len() < 2 {
        return Err(RuntimeError::TypeError(
            "Object.getOwnPropertyDescriptor requires at least 2 arguments".to_string(),
        ));
    }
    // ES 19.1.2.6: ToObject(O) — string primitives expose their index keys
    // and `length`; only undefined/null raise TypeError.
    let obj_val = to_object(heap, &args[0])?;
    let Value::Object(obj) = &obj_val else {
        return Err(RuntimeError::TypeError(
            "Object.getOwnPropertyDescriptor: first argument must be an object".to_string(),
        ));
    };
    let key = match &args[1] {
        Value::String(s) => PropertyKey::intern(heap, &s.to_string_lossy()),
        Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
        other => PropertyKey::intern(heap, &other.to_js_string_primitive()),
    };

    // ES 9.4.5.1 `[[GetOwnProperty]]`（整数索引 exotic 对象）：键是**数值
    // 索引**时，自有属性的判定用数值索引（`"1.0"` → 1）—— 对象层的
    // `property_get` 只认规范数组索引，所以这里补上这一段。
    {
        let borrowed = obj.borrow();
        if borrowed.is_integer_indexed()
            && let Some(numeric) = key.canonical_numeric_index(heap)
        {
            let is_element = numeric.fract() == 0.0
                && !(numeric == 0.0 && numeric.is_sign_negative())
                && numeric >= 0.0
                && numeric < borrowed.as_typed_array().map(|ta| ta.length).unwrap_or(0) as f64;
            if !is_element {
                return Ok(Value::Undefined);
            }
            let Some(ta) = borrowed.as_typed_array() else {
                return Ok(Value::Undefined);
            };
            let descriptor = PropertyDescriptor {
                value: ta.get_element(numeric as usize),
                writable: true,
                enumerable: true,
                configurable: true,
                getter: None,
                setter: None,
            };
            return Ok(descriptor_to_value(heap, Some(descriptor)));
        }
    }
    let borrowed = obj.borrow();
    Ok(descriptor_to_value(heap, borrowed.property_get(&key)))
}

pub fn object_get_prototype_of(
    heap: &mut Heap,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Err(RuntimeError::TypeError(
            "Object.getPrototypeOf requires at least 1 argument".to_string(),
        ));
    }
    // ES 20.1.2.9: `ToObject(O)` first — `null`/`undefined` raise a TypeError
    // and every other primitive answers the prototype of its wrapper
    // (`Number.prototype`, `String.prototype`, …).
    let obj_val = to_object(heap, &args[0])?;
    let Value::Object(obj_ref) = &obj_val else {
        return Err(RuntimeError::TypeError(
            "Object.getPrototypeOf called on non-object".to_string(),
        ));
    };
    let borrowed = obj_ref.borrow();
    if let Some(proto) = borrowed.get_prototype() {
        Ok(Value::Object(proto))
    } else {
        Ok(Value::Null)
    }
}

pub fn object_set_prototype_of(args: &[Value]) -> Result<Value, RuntimeError> {
    if args.len() < 2 {
        return Err(RuntimeError::TypeError(
            "Object.setPrototypeOf requires at least 2 arguments".to_string(),
        ));
    }
    let obj = match &args[0] {
        Value::Object(obj_ref) => obj_ref,
        _ => {
            return Err(RuntimeError::TypeError(
                "Object.setPrototypeOf: first argument must be an object".to_string(),
            ));
        }
    };
    let proto = match &args[1] {
        Value::Object(proto_ref) => Some(*proto_ref),
        Value::Null => None,
        _ => {
            return Err(RuntimeError::TypeError(
                "Object.setPrototypeOf: prototype must be an object or null".to_string(),
            ));
        }
    };
    // A prototype chain that reaches the object itself would loop forever on
    // every subsequent lookup, so it is rejected up front (ES 20.1.2.10 step 6).
    // 判定与 `Reflect.setPrototypeOf` 共用 `prototype_chain_contains`。
    if proto.is_some_and(|new_proto| {
        crate::vm::prototype::prototype_chain_contains(new_proto, *obj)
    }) {
        return Err(RuntimeError::TypeError("Cyclic __proto__ value".to_string()));
    }
    // 一条规则：`ObjectHeader::set_prototype` 负责"相同 ⇒ 成功 / 不可扩展 ⇒
    // 失败"（ES 20.1.2.10 step 5），这里只把 `false` 变成 TypeError。
    if !obj.borrow_mut().set_prototype(proto) {
        return Err(RuntimeError::TypeError(
            "Object.setPrototypeOf called on a non-extensible object".to_string(),
        ));
    }
    Ok(Value::Object(*obj))
}

pub fn object_proto_getter(
    heap: &mut Heap,
    this: &Value,
) -> Result<Value, RuntimeError> {
    object_get_prototype_of(heap, &[this.clone()])
}

pub fn object_proto_setter(this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    // Annex B.2.2.1.2：原语接收者、非对象/非 null 的右值、以及自引用赋值
    // 都静默返回；但 SetImmutablePrototype 失败（不可扩展 / 环）必须抛 TypeError。
    let proto = args.first().cloned().unwrap_or(Value::Undefined);
    if !matches!(this, Value::Object(_)) {
        return Ok(Value::Undefined);
    }
    if !matches!(proto, Value::Object(_) | Value::Null) {
        return Ok(Value::Undefined);
    }
    if matches!((this, &proto), (Value::Object(a), Value::Object(b)) if Gc::ptr_eq(a, b)) {
        return Ok(Value::Undefined);
    }
    object_set_prototype_of(&[this.clone(), proto])?;
    Ok(Value::Undefined)
}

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

/// Downcast a receiver to `MapObject`, raising the TypeError the spec asks for
/// when a Map prototype method is applied to something else
/// (`Map.prototype.get.call({}, 'x')`).
pub fn as_map<'a>(
    this: &'a Value,
    method: &str,
) -> Result<std::cell::RefMut<'a, MapObject>, RuntimeError> {
    let Value::Object(obj_ref) = this else {
        return Err(RuntimeError::TypeError(format!(
            "Map.prototype.{method} called on a non-object"
        )));
    };
    // Borrow first, then downcast: `RefCell` hands out one mutable borrow at a
    // time and the receiver is not borrowed anywhere else down this path.
    let borrowed = obj_ref.borrow_mut();
    if borrowed.kind() != ObjectKind::Map {
        return Err(RuntimeError::TypeError(format!(
            "Map.prototype.{method} called on an incompatible receiver"
        )));
    }
    Ok(std::cell::RefMut::map(borrowed, |obj| {
        obj.as_map_mut()
            .expect("ObjectKind::Map implies MapObject")
    }))
}

/// `Map.prototype.size` — the number of entries.
///
/// The getter is reached as a *call* (`__map_size__`) with the receiver as
/// `this`, so unlike a real getter it has to validate the receiver itself.
pub fn map_size(this: &Value) -> Result<Value, RuntimeError> {
    let map = as_map(this, "size")?;
    Ok(Value::Number(map.size() as f64))
}

/// Downcast a receiver to `SetObject`, or raise the TypeError the spec asks for
/// when a `Set.prototype` method is applied to something else.
pub fn as_set<'a>(
    this: &'a Value,
    method: &str,
) -> Result<std::cell::RefMut<'a, SetObject>, RuntimeError> {
    let Value::Object(obj_ref) = this else {
        return Err(RuntimeError::TypeError(format!(
            "Set.prototype.{method} called on a non-object"
        )));
    };
    let borrowed = obj_ref.borrow_mut();
    if borrowed.kind() != ObjectKind::Set {
        return Err(RuntimeError::TypeError(format!(
            "Set.prototype.{method} called on an incompatible receiver"
        )));
    }
    Ok(std::cell::RefMut::map(borrowed, |obj| {
        obj.as_set_mut()
            .expect("ObjectKind::Set implies SetObject")
    }))
}

/// `Set.prototype.size`.
pub fn set_size(this: &Value) -> Result<Value, RuntimeError> {
    Ok(Value::Number(as_set(this, "size")?.size() as f64))
}
