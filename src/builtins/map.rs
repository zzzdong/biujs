//! `Map` builtin (ES 23.1).
//!
//! The entry store itself lives in `vm::object::MapObject` (insertion order +
//! `SameValueZero` keys). This layer holds the parts that need no user code:
//! `get` / `set` / `has` / `delete` / `clear` and the `size` getter prologue.
//! Everything that *can* run user code — the constructor's iterable argument,
//! `forEach`, and the three iterator factories — is dispatched by the VM
//! (`vm/mod.rs`), which is the only place with a re-entrant call.
//!
//! `WeakMap` is deliberately absent: `Rc` has no weak form here, so it cannot
//! be implemented honestly (§8 of the plan records that deviation).

pub use crate::vm::algorithms::object::{as_map, map_size};

use std::cell::RefCell;
use std::rc::Rc;

use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::NativeFunctionObject;
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

/// Native name of the `Map.prototype.size` getter, dispatched by the VM.
pub const MAP_SIZE_NATIVE: &str = "__map_size__";

/// Native name of the `Map[Symbol.species]` getter (ES 23.1.2.2): an accessor
/// that answers its receiver.
pub const MAP_SPECIES_NATIVE: &str = "__map_species__";

/// True when `this` is a `Map` instance.
///
/// Needed as a dispatch *guard*: `get` / `set` / `has` / `delete` / `clear` are
/// ordinary property names on any other object, so the prototype-method
/// dispatch may only claim them when the receiver really is a Map.
pub fn is_map_receiver(this: &Value) -> bool {
    matches!(this, Value::Object(obj) if obj.borrow().kind() == crate::vm::property::ObjectKind::Map)
}





pub fn map_get(this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let map = as_map(this, "get")?;
    Ok(map
        .get(args.first().unwrap_or(&Value::Undefined))
        .unwrap_or(Value::Undefined))
}

/// `Map.prototype.set(key, value)` returns the map itself, so `new
/// Map().set(1,2).set(3,4)` chains.
pub fn map_set(this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let key = args.first().cloned().unwrap_or(Value::Undefined);
    let value = args.get(1).cloned().unwrap_or(Value::Undefined);
    {
        let mut map = as_map(this, "set")?;
        map.set(key, value);
    }
    Ok(this.clone())
}

pub fn map_has(this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let map = as_map(this, "has")?;
    Ok(Value::Bool(
        map.has(args.first().unwrap_or(&Value::Undefined)),
    ))
}

pub fn map_delete(this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let key = args.first().cloned().unwrap_or(Value::Undefined);
    let mut map = as_map(this, "delete")?;
    Ok(Value::Bool(map.delete(&key)))
}

pub fn map_clear(this: &Value, _args: &[Value]) -> Result<Value, RuntimeError> {
    let mut map = as_map(this, "clear")?;
    map.clear();
    Ok(Value::Undefined)
}

/// Populate `Map.prototype`.
///
/// `forEach` and `entries` / `keys` / `values` are registered as ordinary
/// prototype methods, but the VM intercepts all four (see
/// `VM::try_map_method`): they either call a user callback or mint an iterator
/// object, and neither is possible from this layer.
pub fn register_map_prototype(proto: &Gc<Object>, heap: &mut Heap) {

    // Every method carries the Map-specific dispatch prefix: they either call
    // a user callback / mint an iterator (`forEach`, `entries`, `keys`,
    // `values`) or their *name* is also an ordinary property name elsewhere
    // (`get`, `has`, `set`, `delete`, `clear` — and `has`/`delete`/`clear` also
    // exist on `Set.prototype`). The VM validates the receiver kind.
    use crate::vm::native::{CollectionOp, VmSlot};
    for (name, length, op) in [
        ("get", 1, CollectionOp::MapGet),
        ("has", 1, CollectionOp::MapHas),
        ("set", 2, CollectionOp::MapSet),
        ("delete", 1, CollectionOp::MapDelete),
        ("clear", 0, CollectionOp::MapClear),
        ("forEach", 1, CollectionOp::MapForEach),
        ("getOrInsert", 2, CollectionOp::MapGetOrInsert),
        ("getOrInsertComputed", 2, CollectionOp::MapGetOrInsertComputed),
    ] {
        super::set_prototype_method_impl(proto, heap, name, VmSlot::Collection(op).entry(), length, name);
    }
    // 迭代器工厂各带 slot：与 Array/Set 的同名方法靠函数身份区分。
    for (name, length, slot) in [
        ("entries", 0, VmSlot::MapEntries),
        ("keys", 0, VmSlot::MapKeys),
        ("values", 0, VmSlot::MapValues),
    ] {
        super::set_prototype_method_impl(proto, heap, name, slot.entry(), length, name);
    }

    // `size` is an accessor (ES 23.1.3.9): a getter with no setter.
    let getter = Value::Object(heap.alloc(Object::NativeFunction(NativeFunctionObject::new(MAP_SIZE_NATIVE, crate::vm::native::NativeEntry::VmSpecial(
        crate::vm::native::SpecialOp::MapSize,
    ), 0, "get size"))));
    let desc = PropertyDescriptor {
        value: Value::Undefined,
        writable: false,
        enumerable: false,
        configurable: true,
        getter: Some(getter),
        setter: None,
    };
    let _ = proto
        .borrow_mut()
        .define_property(heap, PropertyKey::well_known("size").expect("well-known name"), desc);

    // `Map.prototype[Symbol.toStringTag] === "Map"` — and `new Map()` already
    // reports `[object Map]` through `class_name`.
    let _ = proto.borrow_mut().define_property(
        heap,
        super::to_string_tag_symbol_key(),
        PropertyDescriptor {
            value: Value::string("Map"),
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
}
