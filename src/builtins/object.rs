pub use crate::vm::algorithms::object::{apply_property_descriptor, object_define_property, object_get_own_property_descriptor, object_get_prototype_of, object_proto_getter, object_proto_setter, object_set_prototype_of};

pub use crate::vm::convert::{object_constructor};
pub use crate::vm::convert::{descriptor_to_value, object_prototype_to_string};
use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::property::PropertyDescriptor;
use crate::vm::object::{OrdinaryObject, new_array_object_from_vec};
use crate::vm::property::PropertyKey;
use crate::vm::value::Value;
use std::cell::RefCell;
use std::rc::Rc;

use super::set_static_method_impl;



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
        Value::String(s) => Ok((0..s.len_units())
            .map(|i| PropertyKey::element(heap, i as u64))
            .collect()),
        Value::Number(_) | Value::Bool(_) | Value::Symbol(_) => Ok(Vec::new()),
        Value::Undefined | Value::Null => Err(RuntimeError::TypeError(
            "Cannot convert undefined or null to object".to_string(),
        )),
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
            .and_then(|i| s.unit_at(i as usize))
            .map(|u| Value::string_from_units(&[u]))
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
        let key = PropertyKey::intern(heap, &key.to_js_string_primitive());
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
    let proto = heap.realm().prototype("Object");
    let gc = heap.alloc(Object::Ordinary(result));
    if let Some(p) = proto {
        gc.borrow_mut().set_prototype(Some(p));
    }
    Ok(Value::Object(gc))
}





/// A `PropertyDescriptor` as the object `Object.getOwnPropertyDescriptor` (and
/// `Reflect.getOwnPropertyDescriptor`) answers. `None` becomes `undefined`.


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





/// `Object.prototype.__proto__` 的 getter / setter 内建名（ES Annex B.2.2.1）。
/// 与 `RegExp.prototype` 的 accessor 一样按名字分派，因为 getter 要用堆、
/// setter 要复用原型循环检测。
pub const OBJECT_PROTO_GET_NATIVE: &str = "__proto_getter__";
pub const OBJECT_PROTO_SET_NATIVE: &str = "__proto_setter__";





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
                Value::String(s) => PropertyKey::intern(heap, &s.to_string_lossy()),
                Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
                _ => PropertyKey::intern(heap, &args[1].to_js_string_primitive()),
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

pub fn object_is_extensible(args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(match integrity_target(args) {
        Some(obj) => obj.borrow().is_extensible(),
        None => false,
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
        Some(Value::String(s)) => PropertyKey::intern(heap, &s.to_string_lossy()),
        Some(Value::Symbol(sym)) => PropertyKey::Symbol(sym.id),
        Some(other) => PropertyKey::intern(heap, &other.to_js_string_primitive()),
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
                    .is_some_and(|i| (i as usize) < s.len_units()),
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
        Some(Value::String(s)) => PropertyKey::intern(heap, &s.to_string_lossy()),
        Some(Value::Symbol(sym)) => PropertyKey::Symbol(sym.id),
        Some(other) => PropertyKey::intern(heap, &other.to_js_string_primitive()),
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
    super::set_prototype_method_impl(proto, heap, "hasOwnProperty", crate::vm::native::NativeEntry::Vm(crate::builtins::dispatch::legacy_proto_entry("hasOwnProperty").expect("legacy proto op")), 1, "hasOwnProperty");
    super::set_prototype_method_impl(proto, heap, "isPrototypeOf", crate::vm::native::NativeEntry::Vm(crate::builtins::dispatch::legacy_proto_entry("isPrototypeOf").expect("legacy proto op")), 1, "isPrototypeOf");
    super::set_prototype_method_impl(proto, heap, "propertyIsEnumerable", crate::vm::native::NativeEntry::Vm(crate::builtins::dispatch::legacy_proto_entry("propertyIsEnumerable").expect("legacy proto op")), 1, "propertyIsEnumerable");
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
        name);
    }
    super::set_prototype_method_impl(proto, heap, "toLocaleString", crate::vm::native::NativeEntry::Vm(crate::builtins::dispatch::legacy_proto_entry("toLocaleString").expect("legacy proto op")), 0, "toLocaleString");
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
    let pure: &[(&str, usize, HeapImpl)] = &[
        ("fromEntries", 1, |h, _t, a| object_from_entries(h, a)),
        ("is", 2, |_h, _t, a| object_is(a)),
    ];
    for (name, length, f) in pure {
        set_static_method_impl(object_fn, name, heap, NativeEntry::Heap(*f), *length, name);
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
    use crate::vm::native::{DescKind, VmSlot};
fn os(name: &'static str, coerce: bool, desc: DescKind) -> VmSlot {
    let data = Box::leak(Box::new(crate::vm::native::ObjectStaticData {
        name,
        coerce,
        desc,
        pure: crate::builtins::dispatch::static_pure_entry(name).expect("pure static"),
    }));
    VmSlot::ObjectStatic(data)
}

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
    for (name, length, slot) in [
        ("defineProperty", 3, os("Object.defineProperty", true, DescKind::DefineProperty)),
        ("defineProperties", 2, os("Object.defineProperties", false, DescKind::DefineProperties)),
        ("getOwnPropertyDescriptor", 2, os("Object.getOwnPropertyDescriptor", true, DescKind::None)),
        ("create", 2, os("Object.create", false, DescKind::Create)),
        ("hasOwn", 2, os("Object.hasOwn", true, DescKind::None)),
        ("seal", 1, VmSlot::ObjectSeal),
        ("freeze", 1, VmSlot::ObjectFreeze),
        ("keys", 1, VmSlot::ObjectKeys),
        ("values", 1, VmSlot::ObjectValues),
        ("entries", 1, VmSlot::ObjectEntries),
        ("getOwnPropertyNames", 1, os("Object.getOwnPropertyNames", false, DescKind::None)),
        ("getOwnPropertySymbols", 1, os("Object.getOwnPropertySymbols", false, DescKind::None)),
        ("getOwnPropertyDescriptors", 0, VmSlot::ObjectGetOwnPropertyDescriptors),
        ("isSealed", 1, VmSlot::ObjectIsSealed),
        ("isFrozen", 1, VmSlot::ObjectIsFrozen),
        ("getPrototypeOf", 1, os("Object.getPrototypeOf", false, DescKind::None)),
        ("setPrototypeOf", 2, os("Object.setPrototypeOf", false, DescKind::None)),
        ("isExtensible", 1, os("Object.isExtensible", false, DescKind::None)),
        ("preventExtensions", 1, os("Object.preventExtensions", false, DescKind::None)),
    ] {
        set_static_method_impl(object_fn, name, heap, slot.entry(), length, name);
    }
}
