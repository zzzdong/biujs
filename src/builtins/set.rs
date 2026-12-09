//! `Set` builtin (ES 23.2).
//!
//! Mirrors `builtins/map.rs`: the entry store is `vm::object::SetObject`
//! (insertion order + `SameValueZero`), the pure methods live here, and
//! everything that can run user code (`new Set(iterable)`, `forEach`, the three
//! iterator factories) is dispatched by the VM.

use std::cell::RefCell;
use std::rc::Rc;

use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::{JSObject, NativeFunctionObject, SetObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

/// Native name of the `Set.prototype.size` getter, dispatched by the VM.
pub const SET_SIZE_NATIVE: &str = "__set_size__";

/// Native name of the `Set[Symbol.species]` getter (ES 23.2.2.2).
pub const SET_SPECIES_NATIVE: &str = "__set_species__";

/// True when `this` is a `Set` instance — the guard that keeps `add` / `has` /
/// `delete` / `clear` from hijacking a same-named property on any other object.
pub fn is_set_receiver(this: &Value) -> bool {
    matches!(this, Value::Object(obj) if obj.borrow().kind() == crate::vm::property::ObjectKind::Set)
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
    if borrowed.kind() != crate::vm::property::ObjectKind::Set {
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

/// `Set.prototype.add(value)` returns the set, so it chains.
pub fn set_add(this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    as_set(this, "add")?.add(value);
    Ok(this.clone())
}

pub fn set_has(this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(
        as_set(this, "has")?.has(args.first().unwrap_or(&Value::Undefined)),
    ))
}

pub fn set_delete(this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    Ok(Value::Bool(as_set(this, "delete")?.delete(&value)))
}

pub fn set_clear(this: &Value, _args: &[Value]) -> Result<Value, RuntimeError> {
    as_set(this, "clear")?.clear();
    Ok(Value::Undefined)
}

/// Populate `Set.prototype`.
///
/// `keys`/`values`/`entries`/`forEach` are registered as Map-style VM methods:
/// they either call a user callback or mint an iterator object, and they need
/// the same "receiver must carry `[[SetData]]`" check.
pub fn register_set_prototype(proto: &Gc<Object>, heap: &mut Heap) {

    // All of these carry the Set-specific dispatch prefix (see
    // `MAP_METHOD_PREFIX`): `has`/`delete`/`clear` also exist on
    // `Map.prototype` and are ordinary property names elsewhere, while
    // `forEach`/`entries`/`values` need the receiver-kind check.
    use crate::vm::native::{CollectionOp, VmSlot};
    for (name, op) in [
        ("add", CollectionOp::SetAdd),
        ("has", CollectionOp::SetHas),
        ("delete", CollectionOp::SetDelete),
        ("clear", CollectionOp::SetClear),
        ("forEach", CollectionOp::SetForEach),
        ("union", CollectionOp::SetUnion),
        ("intersection", CollectionOp::SetIntersection),
        ("difference", CollectionOp::SetDifference),
        ("symmetricDifference", CollectionOp::SetSymmetricDifference),
        ("isSubsetOf", CollectionOp::SetIsSubsetOf),
        ("isSupersetOf", CollectionOp::SetIsSupersetOf),
        ("isDisjointFrom", CollectionOp::SetIsDisjointFrom),
    ] {
        super::set_prototype_method_impl(proto, heap, name, VmSlot::Collection(op).entry(), crate::builtins::builtin_arity(&name), &crate::builtins::display_name_for(&name));
    }
    // 迭代器工厂各带 slot：与 Array/Map 的同名方法靠函数身份区分。
    for (name, slot) in [
        ("entries", VmSlot::SetEntries),
        ("keys", VmSlot::SetKeys),
        ("values", VmSlot::SetValues),
    ] {
        super::set_prototype_method_impl(proto, heap, name, slot.entry(), crate::builtins::builtin_arity(&name), &crate::builtins::display_name_for(&name));
    }

    // `Set.prototype.size` is an accessor (ES 23.2.3.9).
    let getter = Value::Object(heap.alloc(Object::NativeFunction(NativeFunctionObject::new(SET_SIZE_NATIVE, crate::vm::native::NativeEntry::VmSpecial(
        crate::vm::native::SpecialOp::SetSize,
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

    let _ = proto.borrow_mut().define_property(
        heap,
        super::to_string_tag_symbol_key(),
        PropertyDescriptor {
            value: Value::string("Set"),
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
}
