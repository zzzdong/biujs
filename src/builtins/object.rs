use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::property::PropertyDescriptor;
use crate::vm::object::{JSObject, OrdinaryObject, new_array_object_from_vec};
use crate::vm::property::PropertyKey;
use crate::vm::value::Value;
use std::cell::RefCell;
use std::rc::Rc;

use super::set_static_method_impl;

pub fn object_constructor(heap: &mut super::Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    match args.first() {
        // `Object()` / `Object(null)` / `Object(undefined)`: an empty ordinary
        // object. The prototype comes from the wrapper registry (a plain
        // `Object()` call reaches this builtin without the VM's `New` prologue,
        // which would otherwise leave the object prototype-less).
        None => {
            let proto = super::wrapper_prototype(heap, "Object");
            let mut obj = crate::vm::object::OrdinaryObject::new();
            obj.set_prototype(proto);
            Ok(Value::Object(heap.alloc(Object::Ordinary(obj))))
        }
        Some(v) if matches!(v, Value::Undefined | Value::Null) => {
            let proto = super::wrapper_prototype(heap, "Object");
            let mut obj = crate::vm::object::OrdinaryObject::new();
            obj.set_prototype(proto);
            Ok(Value::Object(heap.alloc(Object::Ordinary(obj))))
        }
        // `Object(value)`: ToObject — primitives are boxed in wrapper objects.
        Some(v) => super::to_object(heap, v),
    }
}

/// Own enumerable string keys of a value, applying `ToObject` first.
///
/// Shared by `Object.keys` / `values` / `entries`: a string primitive exposes
/// its index keys, other primitives have none, and null/undefined throw.
fn to_object_string_keys(
    heap: &mut super::Heap,
    value: &Value,
) -> Result<Vec<PropertyKey>, RuntimeError> {
    match value {
        Value::Object(obj_ref) => Ok(obj_ref
            .borrow()
            .own_keys()
            .into_iter()
            // 字符串键**和**索引键都算；只有 Symbol 键被 `Object.keys` 排除。
            // （这里原来是 `k.as_str().is_some()`，1A 之后索引键是 `Index`，会被漏掉。）
            .filter(|k| !matches!(k, PropertyKey::Symbol(_)))
            .filter(|k| {
                obj_ref
                    .borrow()
                    .property_get(k)
                    .is_some_and(|d| d.enumerable)
            })
            .collect()),
        Value::String(s) => Ok((0..s.chars().count())
            .map(|i| PropertyKey::element(heap, i as u64))
            .collect()),
        Value::Number(_) | Value::Bool(_) | Value::Symbol(_) => Ok(Vec::new()),
        Value::Undefined | Value::Null => Err(RuntimeError::TypeError(
            "Cannot convert undefined or null to object".to_string(),
        )),
        Value::Function(_) => Ok(Vec::new()),
    }
}

/// Read `key` from a value for `Object.values` / `Object.entries`, honouring
/// string index access on primitives.
fn to_object_get(value: &Value, key: &PropertyKey) -> Value {
    match value {
        Value::Object(obj_ref) => obj_ref
            .borrow()
            .property_get(key)
            .map(|d| d.value)
            .unwrap_or(Value::Undefined),
        Value::String(s) => key
            .array_index()
            .and_then(|i| s.chars().nth(i as usize))
            .map(|c| Value::string(&c.to_string()))
            .unwrap_or(Value::Undefined),
        _ => Value::Undefined,
    }
}

pub fn object_keys(heap: &mut super::Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Err(RuntimeError::TypeError(
            "Object.keys requires at least 1 argument".to_string(),
        ));
    }
    let keys = to_object_string_keys(heap, &args[0])?;
    let str_keys: Vec<Value> = keys
        .iter()
        .filter_map(|k| match k {
            PropertyKey::Str(atom) => Some(Value::string(heap.resolve(*atom))),
            PropertyKey::Index(index) => Some(Value::string(&index.to_string())),
            PropertyKey::Symbol(_) => None,
        })
        .collect();
    Ok(new_array_object_from_vec(heap, str_keys))
}

pub fn object_values(heap: &mut super::Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Err(RuntimeError::TypeError(
            "Object.values requires at least 1 argument".to_string(),
        ));
    }
    let keys = to_object_string_keys(heap, &args[0])?;
    let values: Vec<Value> = keys.iter().map(|k| to_object_get(&args[0], k)).collect();
    Ok(new_array_object_from_vec(heap, values))
}

pub fn object_entries(heap: &mut super::Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Err(RuntimeError::TypeError(
            "Object.entries requires at least 1 argument".to_string(),
        ));
    }
    let keys = to_object_string_keys(heap, &args[0])?;
    let entries: Vec<Value> = keys
        .iter()
        .map(|k| {
            new_array_object_from_vec(heap, vec![
                Value::string(&k.display(heap)),
                to_object_get(&args[0], k),
            ])
        })
        .collect();
    Ok(new_array_object_from_vec(heap, entries))
}

/// `Object.fromEntries(iterable)` (ES 20.1.2.5) — the inverse of
/// `Object.entries`: each entry contributes one own property.
///
/// Entries are read through the generic property path, so array-likes and
/// iterators materialised as objects work too; a non-object entry is a
/// TypeError, as in the spec.
pub fn object_from_entries(heap: &mut super::Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    let iterable = match args.first() {
        Some(v) => v,
        None => {
            return Err(RuntimeError::TypeError(
                "Object.fromEntries requires at least 1 argument".to_string(),
            ))
        }
    };
    let keys = to_object_string_keys(heap, iterable)?;
    let mut result = OrdinaryObject::new();
    let zero = PropertyKey::from_index(0);
    let one = PropertyKey::from_index(1);
    for k in &keys {
        let entry = to_object_get(iterable, k);
        if !matches!(entry, Value::Object(_)) {
            return Err(RuntimeError::TypeError(
                "Object.fromEntries: entry is not an object".to_string(),
            ));
        }
        let key = to_object_get(&entry, &zero);
        let value = to_object_get(&entry, &one);
        let key = PropertyKey::intern(heap, &key.to_js_string());
        let _ = result.define_property(heap, key,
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
    Ok(Value::Object(heap.alloc(Object::Ordinary(result))))
}

pub fn object_define_property(
    heap: &mut super::Heap,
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
        Value::String(s) => PropertyKey::intern(heap, s),
        Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
        other => PropertyKey::intern(heap, &other.to_js_string()),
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
    heap: &mut super::Heap,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    if args.len() < 2 {
        return Err(RuntimeError::TypeError(
            "Object.getOwnPropertyDescriptor requires at least 2 arguments".to_string(),
        ));
    }
    // ES 19.1.2.6: ToObject(O) — string primitives expose their index keys
    // and `length`; only undefined/null raise TypeError.
    let obj_val = super::to_object(heap, &args[0])?;
    let Value::Object(obj) = &obj_val else {
        return Err(RuntimeError::TypeError(
            "Object.getOwnPropertyDescriptor: first argument must be an object".to_string(),
        ));
    };
    let key = match &args[1] {
        Value::String(s) => PropertyKey::intern(heap, s),
        Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
        other => PropertyKey::intern(heap, &other.to_js_string()),
    };

    let borrowed = obj.borrow();
    Ok(descriptor_to_value(heap, borrowed.property_get(&key)))
}

/// `Object.getOwnPropertyDescriptors(O)` (ES 20.1.2.9)。
///
/// `OwnPropertyKeys(O)` 逐个取自有描述符，`FromPropertyDescriptor` 之后
/// `CreateDataProperty` 到结果对象上 —— 于是结果里没有 `undefined` 的项
/// （不可见的键直接跳过）。
pub fn object_get_own_property_descriptors(
    heap: &mut super::Heap,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let obj_val = super::to_object(heap, args.first().unwrap_or(&Value::Undefined))?;
    let Value::Object(obj) = &obj_val else {
        return Err(RuntimeError::TypeError(
            "Object.getOwnPropertyDescriptors: first argument must be an object".to_string(),
        ));
    };
    let keys = obj.borrow().own_keys();
    let mut out = crate::vm::object::OrdinaryObject::with_optional_prototype(
        crate::builtins::wrapper_prototype(heap, "Object"),
    );
    for key in keys {
        let desc = obj.borrow().property_get(&key);
        let Some(desc) = desc else { continue };
        let value = descriptor_to_value(heap, Some(desc));
        let _ = out.define_property(
            heap,
            key,
            PropertyDescriptor::data_descriptor(value),
        );
    }
    Ok(Value::Object(heap.alloc(super::Object::Ordinary(out))))
}

/// A `PropertyDescriptor` as the object `Object.getOwnPropertyDescriptor` (and
/// `Reflect.getOwnPropertyDescriptor`) answers. `None` becomes `undefined`.
pub fn descriptor_to_value(
    heap: &mut super::Heap,
    descriptor: Option<PropertyDescriptor>,
) -> Value {
    let Some(desc) = descriptor else {
        return Value::Undefined;
    };
    {
        // Create a descriptor object
        let mut desc_obj = crate::vm::object::OrdinaryObject::new();
        if desc.is_accessor_descriptor() {
            // Accessor descriptor: report get/set, never value/writable.
            let undefined = Value::Undefined;
            desc_obj
                .property_set(heap, PropertyKey::well_known("get").expect("well-known name"),
                    desc.getter.clone().unwrap_or(undefined.clone()),
                )
                .ok();
            desc_obj
                .property_set(heap, PropertyKey::well_known("set").expect("well-known name"),
                    desc.setter.clone().unwrap_or(undefined),
                )
                .ok();
        } else {
            desc_obj
                .property_set(heap, PropertyKey::well_known("value").expect("well-known name"), desc.value.clone())
                .ok();
            desc_obj
                .property_set(heap, PropertyKey::well_known("writable").expect("well-known name"),
                    Value::Bool(desc.writable),
                )
                .ok();
        }
        desc_obj
            .property_set(heap, PropertyKey::well_known("enumerable").expect("well-known name"),
                Value::Bool(desc.enumerable),
            )
            .ok();
        desc_obj
            .property_set(heap, PropertyKey::well_known("configurable").expect("well-known name"),
                Value::Bool(desc.configurable),
            )
            .ok();
        return Value::Object(heap.alloc(Object::Ordinary(desc_obj)));
    }
}

pub fn object_get_own_property_names(
    heap: &mut super::Heap,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Err(RuntimeError::TypeError(
            "Object.getOwnPropertyNames requires at least 1 argument".to_string(),
        ));
    }
    // ES 19.1.2.7: ToObject(O) — string primitives report index keys and
    // `length`; undefined/null raise TypeError.
    let obj_val = super::to_object(heap, &args[0])?;
    let Value::Object(obj_ref) = &obj_val else {
        return Ok(new_array_object_from_vec(heap, vec![]));
    };
    let borrowed = obj_ref.borrow();
    // String-keyed own properties only (symbols are reported by
    // `Object.getOwnPropertySymbols`).
    let str_keys: Vec<Value> = borrowed
        .own_keys()
        .into_iter()
        .filter_map(|k| match k {
            PropertyKey::Str(atom) => Some(Value::string(heap.resolve(atom))),
            PropertyKey::Index(index) => Some(Value::string(&index.to_string())),
            PropertyKey::Symbol(_) => None,
        })
        .collect();
    Ok(new_array_object_from_vec(heap, str_keys))
}

/// `Object.getOwnPropertySymbols(obj)` — own symbol-keyed properties, in
/// creation order.
pub fn object_get_own_property_symbols(
    heap: &mut super::Heap,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let Some(Value::Object(obj_ref)) = args.first() else {
        return Err(RuntimeError::TypeError(
            "Object.getOwnPropertySymbols called on non-object".to_string(),
        ));
    };
    let symbols: Vec<Value> = obj_ref
        .borrow()
        .own_keys()
        .into_iter()
        .filter_map(|k| match k {
            PropertyKey::Symbol(id) => Some(crate::builtins::symbol_value_by_id(id)),
            _ => None,
        })
        .collect();
    Ok(new_array_object_from_vec(heap, symbols))
}

pub fn object_get_prototype_of(
    heap: &mut super::Heap,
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
    let obj_val = super::to_object(heap, &args[0])?;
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

/// `Object.prototype.__proto__` 的 getter / setter 内建名（ES Annex B.2.2.1）。
/// 与 `RegExp.prototype` 的 accessor 一样按名字分派，因为 getter 要用堆、
/// setter 要复用原型循环检测。
pub const OBJECT_PROTO_GET_NATIVE: &str = "__proto_getter__";
pub const OBJECT_PROTO_SET_NATIVE: &str = "__proto_setter__";

pub fn object_proto_getter(
    heap: &mut super::Heap,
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
    if matches!((this, &proto), (Value::Object(a), Value::Object(b)) if crate::vm::gc::Gc::ptr_eq(a, b)) {
        return Ok(Value::Undefined);
    }
    object_set_prototype_of(&[this.clone(), proto])?;
    Ok(Value::Undefined)
}

pub fn object_create(heap: &mut super::Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Err(RuntimeError::TypeError(
            "Object.create requires at least 1 argument".to_string(),
        ));
    }
    let proto = match &args[0] {
        Value::Object(proto_ref) => Some(*proto_ref),
        Value::Null => None,
        _ => {
            return Err(RuntimeError::TypeError(
                "Object.create: prototype must be an object or null".to_string(),
            ));
        }
    };
    let mut new_obj = Object::Ordinary(crate::vm::object::OrdinaryObject::new());
    new_obj.set_prototype(proto);

    // Second argument: property descriptors, each applied in order.
    // `undefined` means "none"; anything else must be an object (ES 19.1.2.2).
    if let Some(props) = args.get(1) {
        if !props.is_undefined() {
            let boxed = super::to_object(heap, props)?;
            let Value::Object(props_ref) = boxed else {
                return Err(RuntimeError::TypeError(
                    "Object.create: properties must be an object".to_string(),
                ));
            };
            let keys: Vec<PropertyKey> = props_ref
                .borrow()
                .own_keys()
                .into_iter()
                .filter(|k| {
                    props_ref
                        .borrow()
                        .property_get(k)
                        .is_some_and(|d| d.enumerable)
                })
                .collect();
            for key in keys {
                let desc = props_ref
                    .borrow()
                    .property_get(&key)
                    .map(|d| d.value)
                    .unwrap_or(Value::Undefined);
                apply_property_descriptor(heap, &mut new_obj, &key, &desc)?;
            }
        }
    }

    Ok(Value::Object(heap.alloc(new_obj)))
}

/// Apply a property descriptor object (as consumed by `Object.defineProperty`
/// and the `properties` argument of `Object.create`) to any object kind.
///
/// Only the attributes the descriptor actually mentions are changed; the
/// others keep the value the existing property already has, and default to
/// `false` for a brand-new property — the ES `[[DefineOwnProperty]]` rule for
/// a partial descriptor.
pub fn apply_property_descriptor(
    heap: &mut super::Heap,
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
    let read = |heap: &mut super::Heap, name: &str| -> Option<Value> {
        desc_ref
            .borrow()
            .property_get(&PropertyKey::intern(heap, name))
            .map(|d| d.value)
    };
    let has = |heap: &mut super::Heap, name: &str| -> bool {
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

pub fn object_has_own(heap: &mut super::Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    if args.len() < 2 {
        return Err(RuntimeError::TypeError(
            "Object.hasOwn requires at least 2 arguments".to_string(),
        ));
    }
    // ES 20.1.2.13 step 2: `? ToObject(O)` — primitives do not answer `false`.
    let target = super::to_object(heap, &args[0])?;
    match &target {
        Value::Object(obj_ref) => {
            let key = match &args[1] {
                Value::String(s) => PropertyKey::intern(heap, s),
                Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
                _ => PropertyKey::intern(heap, &args[1].to_js_string()),
            };
            let borrowed = obj_ref.borrow();
            // Check if property exists directly on this object (not in prototype chain)
            // by checking if the property is in own_keys
            let own_keys = borrowed.own_keys();
            Ok(Value::Bool(own_keys.iter().any(|k| k == &key)))
        }
        _ => Ok(Value::Bool(false)),
    }
}

pub fn object_is(args: &[Value]) -> Result<Value, RuntimeError> {
    // ES 19.1.2.10：缺失的参数就是 undefined —— `Object.is()` 返回 true，
    // 不是 TypeError。`length` 是 2 只描述形参个数，不限制调用实参。
    let a = args.first().cloned().unwrap_or(Value::Undefined);
    let b = args.get(1).cloned().unwrap_or(Value::Undefined);
    // SameValue algorithm: NaN === NaN, +0 !== -0
    let result = match (&a, &b) {
        (Value::Number(a), Value::Number(b)) => {
            if a.is_nan() && b.is_nan() {
                true
            } else if *a == 0.0 && *b == 0.0 {
                // Check signs: +0 !== -0
                a.is_sign_positive() == b.is_sign_positive()
            } else {
                a == b
            }
        }
        (a, b) => a == b,
    };
    Ok(Value::Bool(result))
}

/// The six integrity verbs (ES 20.1.2.15–20.1.2.22).
///
/// They all share one rule that is easy to miss: a *primitive* argument is not
/// an error. `preventExtensions`/`seal`/`freeze` return it unchanged, while
/// `isExtensible` answers `false` and `isFrozen`/`isSealed` answer `true`
/// (a primitive has no properties to violate any invariant).
fn integrity_target(args: &[Value]) -> Option<Gc<Object>> {
    match args.first() {
        Some(Value::Object(obj_ref)) => Some(*obj_ref),
        _ => None,
    }
}

pub fn object_prevent_extensions(args: &[Value]) -> Result<Value, RuntimeError> {
    if let Some(obj) = integrity_target(args) {
        obj.borrow_mut().prevent_extensions();
    }
    Ok(args.first().cloned().unwrap_or(Value::Undefined))
}

pub fn object_seal(args: &[Value]) -> Result<Value, RuntimeError> {
    if let Some(obj) = integrity_target(args) {
        obj.borrow_mut().seal();
    }
    Ok(args.first().cloned().unwrap_or(Value::Undefined))
}

pub fn object_freeze(args: &[Value]) -> Result<Value, RuntimeError> {
    if let Some(obj) = integrity_target(args) {
        obj.borrow_mut().freeze();
    }
    Ok(args.first().cloned().unwrap_or(Value::Undefined))
}

pub fn object_is_extensible(args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(match integrity_target(args) {
        Some(obj) => obj.borrow().is_extensible(),
        None => false,
    }))
}

pub fn object_is_frozen(args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(match integrity_target(args) {
        Some(obj) => obj.borrow().is_frozen(),
        None => true,
    }))
}

pub fn object_is_sealed(args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(match integrity_target(args) {
        Some(obj) => obj.borrow().is_sealed(),
        None => true,
    }))
}

/// `Object.defineProperties(obj, props)`
pub fn object_define_properties(
    heap: &mut super::Heap,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let (Some(target), Some(props)) = (args.first(), args.get(1)) else {
        return Err(RuntimeError::TypeError(
            "Object.defineProperties requires 2 arguments".to_string(),
        ));
    };
    let Value::Object(target_ref) = target else {
        return Err(RuntimeError::TypeError(
            "Object.defineProperties: target is not an object".to_string(),
        ));
    };
    // ES 19.1.2.3 step 2：Properties 走 ToObject —— 字符串等原语有索引属性，
    // 只有 null/undefined 抛 TypeError。
    let boxed = super::to_object(heap, props)?;
    let Value::Object(props_ref) = boxed else {
        return Err(RuntimeError::TypeError(
            "Object.defineProperties: properties must be an object".to_string(),
        ));
    };
    // Every descriptor is converted *before* any property is defined, so a bad
    // descriptor leaves the target untouched. Only own *enumerable* keys count.
    let descriptors: Vec<(PropertyKey, Value)> = {
        let borrowed = props_ref.borrow();
        borrowed
            .own_keys()
            .into_iter()
            .filter(|k| borrowed.property_get(k).is_some_and(|d| d.enumerable))
            .filter_map(|k| borrowed.property_get(&k).map(|d| (k, d.value)))
            .collect()
    };
    for (key, descriptor) in descriptors {
        let key_value = match &key {
            PropertyKey::Str(atom) => Value::string(heap.resolve(*atom)),
            PropertyKey::Index(index) => Value::string(&index.to_string()),
            PropertyKey::Symbol(id) => crate::builtins::symbol_value_by_id(*id),
        };
        object_define_property(heap, &[target.clone(), key_value, descriptor])?;
    }
    Ok(target.clone())
}

/// `Object.prototype.toString.call(value)` — the spec's [[Class]] based form.
pub fn object_prototype_to_string(obj: &Value, _args: &[Value]) -> Result<Value, RuntimeError> {
    let class = match obj {
        Value::Object(o) => o.borrow().class_name().to_string(),
        Value::Undefined => "Undefined".to_string(),
        Value::Null => "Null".to_string(),
        Value::Bool(_) => "Boolean".to_string(),
        Value::Number(_) => "Number".to_string(),
        Value::String(_) => "String".to_string(),
        Value::Symbol(_) => "Symbol".to_string(),
        Value::Function(_) => "Function".to_string(),
    };
    Ok(Value::string(&format!("[object {class}]")))
}

/// `Object.prototype.hasOwnProperty(V)`
pub fn object_has_own_property(
    heap: &mut super::Heap,
    obj: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    // ES 20.1.3.3: `ToObject(this)` first, so `hasOwnProperty.call(null, "x")`
    // is a TypeError rather than `false`.
    super::require_object_coercible(obj)?;
    let key = match args.first() {
        Some(Value::String(s)) => PropertyKey::intern(heap, s),
        Some(Value::Symbol(sym)) => PropertyKey::Symbol(sym.id),
        Some(other) => PropertyKey::intern(heap, &other.to_js_string()),
        None => return Ok(Value::Bool(false)),
    };
    match obj {
        Value::Object(obj_ref) => Ok(Value::Bool(obj_ref.borrow().has_own_property(&key))),
        Value::String(s) => {
            // String wrappers expose an own `length` and their index keys.
            let own = match key.resolve(heap) {
                Some("length") => true,
                // 索引键走统一的 `array_index()`（`"01"` 之类不是索引）。
                _ => key
                    .array_index()
                    .is_some_and(|i| (i as usize) < s.chars().count()),
            };
            Ok(Value::Bool(own))
        }
        _ => Ok(Value::Bool(false)),
    }
}

/// `Object.prototype.isPrototypeOf(V)` — is `this` anywhere on `V`'s
/// prototype chain?
pub fn object_is_prototype_of(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    // ES 20.1.3.3 第 1 步：V 不是对象就直接 false —— **先于** `ToObject(this)`。
    // 所以 `Object.prototype.isPrototypeOf.call(null, 1)` 是 false 而不是
    // TypeError（`null-this-and-primitive-arg-returns-false`）。
    let Some(Value::Object(candidate)) = args.first() else {
        return Ok(Value::Bool(false));
    };
    // 参数确实是对象时才要求 this 可强制转换。
    super::require_object_coercible(obj)?;
    let Value::Object(target) = obj else {
        // A primitive receiver has no object identity, so no object can have it
        // on its prototype chain.
        return Ok(Value::Bool(false));
    };
    let mut current = candidate.borrow().get_prototype();
    let mut depth = 0;
    while let Some(proto) = current {
        if depth > 1000 {
            break;
        }
        if Gc::ptr_eq(&proto, target) {
            return Ok(Value::Bool(true));
        }
        current = proto.borrow().get_prototype();
        depth += 1;
    }
    Ok(Value::Bool(false))
}

/// `Object.prototype.propertyIsEnumerable(V)`.
pub fn object_property_is_enumerable(
    heap: &mut super::Heap,
    obj: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    // ES 20.1.3.4: `ToObject(this)` first.
    super::require_object_coercible(obj)?;
    let key = match args.first() {
        Some(Value::String(s)) => PropertyKey::intern(heap, s),
        Some(Value::Symbol(sym)) => PropertyKey::Symbol(sym.id),
        Some(other) => PropertyKey::intern(heap, &other.to_js_string()),
        None => return Ok(Value::Bool(false)),
    };
    match obj {
        Value::Object(obj_ref) => Ok(Value::Bool(
            obj_ref
                .borrow()
                .property_get(&key)
                .is_some_and(|d| d.enumerable),
        )),
        _ => Ok(Value::Bool(false)),
    }
}

/// ES B.2.2.1 `Object.prototype.__lookupGetter__` /
/// ES B.2.2.2 `Object.prototype.__lookupSetter__`。
///
/// 沿原型链找**第一个**与 `key` 同名的描述符：是 accessor 就返回所要的那一半
/// （没有那一半 ⇒ `undefined`），是数据属性 ⇒ `undefined`，一路到链尾都没找到
/// ⇒ `undefined`。`want_getter` 区分两个方向。
pub fn object_lookup_accessor(
    heap: &mut super::Heap,
    obj: &Value,
    args: &[Value],
    want_getter: bool,
) -> Result<Value, RuntimeError> {
    // `ToObject(this)` first：`__lookupGetter__.call(null, "x")` 是 TypeError，
    // 不是 `undefined`。
    super::require_object_coercible(obj)?;
    let key = match args.first() {
        Some(Value::String(s)) => PropertyKey::intern(heap, s),
        Some(Value::Symbol(sym)) => PropertyKey::Symbol(sym.id),
        Some(other) => PropertyKey::intern(heap, &other.to_js_string()),
        None => return Ok(Value::Undefined),
    };
    // 原语接收者装箱：字符串暴露出索引键与 `length`（`"ab".__lookupGetter__("0")`）。
    let target = match obj {
        Value::Object(_) => obj.clone(),
        other => super::to_object(heap, other)?,
    };
    let Value::Object(obj_ref) = target else {
        return Ok(Value::Undefined);
    };
    // `find_descriptor` 是纯描述符 walk，不调用 getter —— 正是这里要的。
    match crate::vm::prototype::find_descriptor(obj_ref, &key).map_err(RuntimeError::TypeError)? {
        Some((_, desc)) if desc.is_accessor_descriptor() => {
            let half = if want_getter { &desc.getter } else { &desc.setter };
            Ok(half.clone().unwrap_or(Value::Undefined))
        }
        _ => Ok(Value::Undefined),
    }
}

/// ES B.2.2.2 / B.2.2.3 `Object.prototype.__defineGetter__` /
/// `__defineSetter__`.
///
/// `ToObject(this)` → `IsCallable(fn)`（否则 TypeError）→
/// `DefinePropertyOrThrow(O, ToPropertyKey(P), {get/set, enumerable: true,
/// configurable: true})`。以前这两个方法**根本没注册**（`typeof
/// Object.prototype.__defineGetter__` 是 `undefined`），22 条 Annex B 用例因此
/// 直接报 "is not a function"。
pub fn object_define_accessor(
    heap: &mut super::Heap,
    obj: &Value,
    args: &[Value],
    want_getter: bool,
) -> Result<Value, RuntimeError> {
    // `ToObject(this value)`：`__defineGetter__.call(null, …)` 是 TypeError。
    let target = super::to_object(heap, obj)?;
    let accessor = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !(accessor.is_callable() || matches!(accessor, Value::Function(_))) {
        return Err(RuntimeError::TypeError(
            "__defineGetter__/__defineSetter__: the second argument is not callable".to_string(),
        ));
    }
    // `ToPropertyKey(P)`：VM 侧已转换（可能跑用户 `toString`），这里只做兜底。
    let key = match args.first() {
        Some(Value::String(s)) => PropertyKey::intern(heap, s),
        Some(Value::Symbol(sym)) => PropertyKey::Symbol(sym.id),
        Some(other) => PropertyKey::intern(heap, &other.to_js_string()),
        None => PropertyKey::intern(heap, "undefined"),
    };
    let mut desc = PropertyDescriptor {
        value: Value::Undefined,
        writable: false,
        enumerable: true,
        configurable: true,
        getter: want_getter.then(|| accessor.clone()),
        setter: (!want_getter).then(|| accessor),
    };
    let Value::Object(obj_ref) = target else {
        return Ok(Value::Undefined);
    };
    // `DefinePropertyOrThrow` 的 ValidateAndApply：描述符里**没写**的那一半
    // 要从当前自有描述符继承。先有 get+set 的 accessor 再
    // `__defineGetter__` 时，原来的 setter 必须还在（`define-existing`）。
    if let Some(existing) = obj_ref.borrow().property_get(&key)
        && existing.is_accessor_descriptor()
    {
        if want_getter {
            desc.setter = existing.setter;
        } else {
            desc.getter = existing.getter;
        }
    }
    obj_ref
        .borrow_mut()
        .define_property(heap, key, desc)
        .map_err(RuntimeError::from)?;
    Ok(Value::Undefined)
}

/// Name of the `Object.prototype.toString` native.
///
/// It needs a dedicated name because `Object.prototype.toString.call(x)` must
/// report the [[Class]] of `x` even when `x` is an Array or Number, whereas the
/// generic `toString` dispatch delegates to the receiver's own type.
pub const OBJECT_TO_STRING_NATIVE: &str = "Object.prototype.toString";

/// Populate `Object.prototype` with the methods every object inherits.
pub fn register_object_prototype(proto: &Gc<Object>, object_fn: &Value, heap: &mut Heap) {

    // Dedicated native so that `.call(receiver)` keeps Array/Number semantics.
    let desc = super::method_descriptor(Value::Object(heap.alloc(Object::NativeFunction(
        crate::vm::object::NativeFunctionObject::new(OBJECT_TO_STRING_NATIVE, crate::vm::native::NativeEntry::VmSpecial(crate::vm::native::SpecialOp::ObjectToString), 0, "toString"),
    ))));
    let _ = proto.borrow_mut().define_property(
        heap,
        PropertyKey::well_known("toString").expect("well-known name"),
        desc,
    );
    super::set_prototype_method_impl(proto, heap, "valueOf", crate::vm::native::VmSlot::ObjectProtoValueOf.entry(), 0, "valueOf");
    // 闭包从不被调用（`set_prototype_method` 忽略它，真正走
    // `call_prototype_method` 的按名分派）；实现需要 heap，住在分派里。
    super::set_prototype_method_impl(proto, heap, "hasOwnProperty", crate::vm::native::VmSlot::LegacyProto(crate::vm::native::LegacyProtoOp::from_name("hasOwnProperty").expect("legacy proto op")).entry(), 1, "hasOwnProperty");
    super::set_prototype_method_impl(proto, heap, "isPrototypeOf", crate::vm::native::VmSlot::LegacyProto(crate::vm::native::LegacyProtoOp::from_name("isPrototypeOf").expect("legacy proto op")).entry(), 1, "isPrototypeOf");
    super::set_prototype_method_impl(proto, heap, "propertyIsEnumerable", crate::vm::native::VmSlot::LegacyProto(crate::vm::native::LegacyProtoOp::from_name("propertyIsEnumerable").expect("legacy proto op")).entry(), 1, "propertyIsEnumerable");
    // ES B.2.2.1 / B.2.2.2（web 兼容遗留）：沿原型链找 accessor 的一半。
    // 找不到 ⇒ `undefined`；数据属性 ⇒ `undefined`。实现之前这两条路是靠
    // "方法不存在时静默返回 undefined" 的 bug 顺带跑过的（测试因此假绿），
    // `obj.missing()` 修正为抛 TypeError 之后必须真正实现它们。
    // 实现要 heap（原语接收者需装箱），住在 `call_prototype_method` 的分派里。
    use crate::vm::native::SpecialOp;
    for (name, arity, op) in [
        ("__lookupGetter__", 1, SpecialOp::ObjectLookupGetter),
        ("__lookupSetter__", 1, SpecialOp::ObjectLookupSetter),
        ("__defineGetter__", 2, SpecialOp::ObjectDefineGetter),
        ("__defineSetter__", 2, SpecialOp::ObjectDefineSetter),
    ] {
        super::set_prototype_method_arity_impl(
            proto,
            heap,
            name,
            arity,
            crate::vm::native::NativeEntry::VmSpecial(op),
        &crate::builtins::display_name_for(&name));
    }
    super::set_prototype_method_impl(proto, heap, "toLocaleString", crate::vm::native::VmSlot::LegacyProto(crate::vm::native::LegacyProtoOp::from_name("toLocaleString").expect("legacy proto op")).entry(), 0, "toLocaleString");
    let _ = proto.borrow_mut().define_property(
        heap,
        PropertyKey::well_known("constructor").expect("well-known name"),
        super::method_descriptor(object_fn.clone()),
    );

    // ES Annex B.2.2.1：`Object.prototype.__proto__` 是 accessor
    // { enumerable: false, configurable: true }，不是数据属性。以前完全没注册，
    // `Object.getOwnPropertyDescriptor(Object.prototype, '__proto__')` 返回
    // undefined（test262 `Object/prototype/__proto__/prop-desc.js`）。
    let getter = Value::Object(heap.alloc(Object::NativeFunction(
        crate::vm::object::NativeFunctionObject::new(OBJECT_PROTO_GET_NATIVE, crate::vm::native::NativeEntry::VmSpecial(crate::vm::native::SpecialOp::ObjectProtoGet), 0, "__proto_getter__"),
    )));
    let setter = Value::Object(heap.alloc(Object::NativeFunction(
        crate::vm::object::NativeFunctionObject::new(OBJECT_PROTO_SET_NATIVE, crate::vm::native::NativeEntry::VmSpecial(crate::vm::native::SpecialOp::ObjectProtoSet), 0, "__proto_setter__"),
    )));
    // ES 规定 accessor 函数的 `name` 是 "get __proto__" / "set __proto__"，
    // 合成内建名不能拿来做 JS-visible 的 name。
    for (function, name) in [(&getter, "get __proto__"), (&setter, "set __proto__")] {
        if let Value::Object(obj_ref) = function {
            let _ = obj_ref.borrow_mut().define_property(
                heap,
                PropertyKey::well_known("name").expect("well-known name"),
                PropertyDescriptor {
                    value: Value::string(name),
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: None,
                    setter: None,
                },
            );
        }
    }
    let key = PropertyKey::intern(heap, "__proto__");
    let _ = proto.borrow_mut().define_property(
        heap,
        key,
        PropertyDescriptor {
            value: Value::Undefined,
            writable: false,
            enumerable: false,
            configurable: true,
            getter: Some(getter),
            setter: Some(setter),
        },
    );
}

pub fn register_object_statics(object_fn: &Value, _builtins: &super::Builtins, heap: &mut Heap) {
    // 纯静态方法：实现就是普通的 `fn` 指针，注册时放进函数对象。
    use crate::vm::native::{HeapImpl, NativeEntry};
    let pure: &[(&str, HeapImpl)] = &[
        ("fromEntries", |h, _t, a| object_from_entries(h, a)),
        ("is", |_h, _t, a| object_is(a)),
    ];
    for (name, f) in pure {
        set_static_method_impl(object_fn, name, heap, NativeEntry::Heap(*f), crate::builtins::builtin_arity(&format!("Object.{name}")), &crate::builtins::display_name_for(&name));
    }
    // `assign` 要走真实的 `[[Get]]` / `[[Set]]`（访问器、Proxy trap），实现在 VM。
    set_static_method_impl(
        object_fn,
        "assign",
        heap,
        crate::vm::native::VmSlot::ObjectAssign.entry(),
    2, "assign");
    // 下面几个要先在 VM 里做 ToPropertyKey / Proxy trap / 描述符 [[Get]]，
    // 再落到纯 builtin 表 —— 统一由 `VM::object_static_vm` 串起来。
    use crate::vm::native::VmSlot;
    // `for-in` 的内部键枚举器（不是规范暴露的属性名，仅供编译器 lowering 使用）。
    set_static_method_impl(
        object_fn,
        "__forInKeys__",
        heap,
        VmSlot::ForInKeys.entry(),
    0, "__forInKeys__");
    set_static_method_impl(
        object_fn,
        "__objectLiteralProto__",
        heap,
        VmSlot::ObjectLiteralProto.entry(),
    0, "__objectLiteralProto__");
    set_static_method_impl(
        object_fn,
        "__toPropertyKey__",
        heap,
        VmSlot::ToPropertyKey.entry(),
    0, "__toPropertyKey__");
    set_static_method_impl(
        object_fn,
        "__requireObjectCoercible__",
        heap,
        VmSlot::RequireObjectCoercible.entry(),
    0, "__requireObjectCoercible__");
    for (name, slot) in [
        ("defineProperty", VmSlot::ObjectDefineProperty),
        ("defineProperties", VmSlot::ObjectDefineProperties),
        ("getOwnPropertyDescriptor", VmSlot::ObjectGetOwnPropertyDescriptor),
        ("create", VmSlot::ObjectCreate),
        ("hasOwn", VmSlot::ObjectHasOwn),
        ("seal", VmSlot::ObjectSeal),
        ("freeze", VmSlot::ObjectFreeze),
        ("keys", VmSlot::ObjectKeys),
        ("values", VmSlot::ObjectValues),
        ("entries", VmSlot::ObjectEntries),
        ("getOwnPropertyNames", VmSlot::ObjectGetOwnPropertyNames),
        ("getOwnPropertySymbols", VmSlot::ObjectGetOwnPropertySymbols),
        ("getOwnPropertyDescriptors", VmSlot::ObjectGetOwnPropertyDescriptors),
        ("isSealed", VmSlot::ObjectIsSealed),
        ("isFrozen", VmSlot::ObjectIsFrozen),
        ("getPrototypeOf", VmSlot::ObjectGetPrototypeOf),
        ("setPrototypeOf", VmSlot::ObjectSetPrototypeOf),
        ("isExtensible", VmSlot::ObjectIsExtensible),
        ("preventExtensions", VmSlot::ObjectPreventExtensions),
    ] {
        set_static_method_impl(object_fn, name, heap, slot.entry(), crate::builtins::builtin_arity(&format!("Object.{name}")), &crate::builtins::display_name_for(&name));
    }
}
