pub use crate::vm::convert::{array_constructor};
pub use crate::vm::convert::validate_array_length;
use std::cell::RefCell;
use std::rc::Rc;

use crate::RuntimeError;
use crate::vm::algorithms::MAX_MATERIALIZED_LEN;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::ArrayObject;
use crate::vm::property::ObjectKind;
use crate::vm::property::PropertyKey;
use crate::vm::value::Value;

// ─────────────────────────────────────────────────────────
// Prototype registration
// ─────────────────────────────────────────────────────────

pub fn register_array_prototype(proto: &Gc<Object>, heap: &mut Heap) {
    use crate::vm::native::{ArrayOp, VmSlot};

    // 每个原型方法都自带算法选择器：名字只用于 arity / name / toString，
    // 实现由 `NativeEntry::VmArray` 在调用时直接分派。
    let methods: &[(&str, usize, ArrayOp)] = &[
        ("push", 1, ArrayOp::Push),
        ("pop", 0, ArrayOp::Pop),
        ("shift", 0, ArrayOp::Shift),
        ("unshift", 1, ArrayOp::Unshift),
        ("indexOf", 1, ArrayOp::IndexOf),
        ("lastIndexOf", 1, ArrayOp::LastIndexOf),
        ("includes", 1, ArrayOp::Includes),
        ("join", 1, ArrayOp::Join),
        ("slice", 2, ArrayOp::Slice),
        ("concat", 1, ArrayOp::Concat),
        ("splice", 2, ArrayOp::Splice),
        ("reverse", 0, ArrayOp::Reverse),
        ("fill", 1, ArrayOp::Fill),
        ("toString", 0, ArrayOp::ToString),
        ("toLocaleString", 0, ArrayOp::ToLocaleString),
        ("at", 1, ArrayOp::At),
        ("flat", 1, ArrayOp::Flat),
        ("flatMap", 1, ArrayOp::FlatMap),
        ("copyWithin", 2, ArrayOp::CopyWithin),
        ("map", 1, ArrayOp::Map),
        ("filter", 1, ArrayOp::Filter),
        ("forEach", 1, ArrayOp::ForEach),
        ("some", 1, ArrayOp::Some),
        ("every", 1, ArrayOp::Every),
        ("reduce", 1, ArrayOp::Reduce),
        ("reduceRight", 1, ArrayOp::ReduceRight),
        ("find", 1, ArrayOp::Find),
        ("findIndex", 1, ArrayOp::FindIndex),
        ("sort", 1, ArrayOp::Sort),
        ("findLast", 1, ArrayOp::FindLast),
        ("findLastIndex", 1, ArrayOp::FindLastIndex),
        ("toReversed", 0, ArrayOp::ToReversed),
        ("toSorted", 0, ArrayOp::ToSorted),
        ("toSpliced", 2, ArrayOp::ToSpliced),
        ("with", 2, ArrayOp::With),
    ];
    for (name, length, op) in methods {
        super::set_prototype_method_impl(proto, heap, name, VmSlot::ArrayProto(*op).entry(), *length, name);
    }

    // 迭代器工厂也需要 VM；三个名字各自带 slot，不再由分派口按方法名猜。
    for (name, length, slot) in [
        ("entries", 0, VmSlot::ArrayEntries),
        ("keys", 0, VmSlot::ArrayKeys),
        ("values", 0, VmSlot::ArrayValues),
    ] {
        super::set_prototype_method_impl(proto, heap, name, slot.entry(), length, name);
    }

    // ES 22.1.3.30 `Array.prototype[@@unscopables]`：普通对象，属性全部为
    // `true`；自身描述符 {W:false, E:false, C:true}。
    let unscopables = heap.alloc(crate::vm::gc::Object::Ordinary(
        crate::vm::object::OrdinaryObject::new(),
    ));
    for name in [
        "copyWithin", "entries", "fill", "find", "findIndex",
        "flat", "flatMap", "includes", "keys", "values",
    ] {
        let key = crate::vm::property::PropertyKey::intern(heap, name);
        let _ = unscopables.borrow_mut().define_property(
            heap,
            key,
            crate::vm::property::PropertyDescriptor::data_descriptor(Value::Bool(true)),
        );
    }
    let key = crate::vm::symbols::unscopables_symbol_key();
    let _ = proto.borrow_mut().define_property(
        heap,
        key,
        crate::vm::property::PropertyDescriptor {
            value: Value::Object(unscopables),
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
}

/// Register `Array` constructor statics.
pub fn register_array_statics(array_fn: &Value, heap: &mut Heap) {
    use super::set_static_method_impl;
    use crate::vm::native::VmSlot;

    // `isArray` 要看穿 Proxy；`from` / `of` 要用 `this` 当构造器并跑迭代协议。
    for (name, length, slot) in [
        ("isArray", 1, VmSlot::ArrayIsArray),
        ("of", 0, VmSlot::ArrayOf),
        ("from", 1, VmSlot::ArrayFrom),
    ] {
        set_static_method_impl(array_fn, name, heap, slot.entry(), length, name);
    }
    register_species_accessor(array_fn, heap);
}

/// Native name of the `get Array[Symbol.species]` accessor.
pub const ARRAY_SPECIES_NATIVE: &str = "__array_species__";

/// ES 22.1.2.5: `Array[Symbol.species]` is an accessor whose getter returns
/// its receiver (`get [Symbol.species]() { return this; }`).
///
/// It is what makes `ArraySpeciesCreate` (VM side) able to tell "no override"
/// from "inherited default": without it every subclass instance would look like
/// it had no species and would silently get an `Array` back.
fn register_species_accessor(array_fn: &Value, heap: &mut Heap) {
    let Value::Object(obj) = array_fn else {
        return;
    };
    let getter = Value::Object(heap.alloc(Object::NativeFunction(
        crate::vm::object::NativeFunctionObject::new(ARRAY_SPECIES_NATIVE, crate::vm::native::NativeEntry::VmSpecial(crate::vm::native::SpecialOp::Species), 0, "get [Symbol.species]"),
    )));
    let desc = crate::vm::property::PropertyDescriptor {
        value: Value::Undefined,
        writable: false,
        enumerable: false,
        configurable: true,
        getter: Some(getter),
        setter: None,
    };
    let _ = obj
        .borrow_mut()
        .define_property(heap, super::species_symbol_key(), desc);
}

// ─────────────────────────────────────────────────────────
// Array constructor
// ─────────────────────────────────────────────────────────

/// Largest length `Array(len)` will actually materialize. Anything above this
/// raises `RangeError` instead of trying to allocate gigabytes up front.



/// Validate an array `length` assignment, returning the new length or `Err`
/// when the spec requires a `RangeError` (ES 10.4.2.4: `ToUint32` round-trip).
///
/// The old `MAX_MATERIALIZED_LEN` cap is gone from here: `length` is a number
/// decoupled from the element store now, so `a.length = 2**32 - 1` costs
/// nothing. The cap still guards the paths that *materialize* a result
/// (`ArraySpeciesCreate` / `Array.from` / `join`), where a huge length would
/// mean a huge allocation or loop.


/// ES `ToUint32` (modulo 2**32, saturating NaN to 0).


// ─────────────────────────────────────────────────────────
// Generic (array-like) helpers
// ─────────────────────────────────────────────────────────
//
// The spec defines every Array.prototype method in terms of `length`,
// `HasProperty` and index `[[Get]]`/`[[Set]]`/`[[Delete]]`, so each method below
// has a fast path for real arrays and a generic fallback. Two properties of the
// fallback matter for the conformance suite:
//
// * It must not walk `length` indices one by one when the receiver is sparse
//   with a `length` near 2^53 (`slice`/`splice`/`reverse` all have such cases),
//   hence `own_index_keys` / `generic_window_move`.
// * It cannot run accessors: `[[Get]]` here reads the property table directly,
//   so an index whose value is defined by a getter is seen as `undefined`.

/// Largest valid array `length` (2^53 - 1).
const MAX_ARRAY_LENGTH: u64 = (1u64 << 53) - 1;

/// Upper bound on how many elements a *generic* (array-like) path will
/// materialize or touch one by one.
///
/// A receiver may legally claim `length = 2^53 - 1` — test262 exercises several
/// such cases — but an operation whose result is built element by element
/// cannot honour that: this engine's arrays are `Vec`-backed and top out at
/// `MAX_MATERIALIZED_LEN` entries. Those paths therefore raise `RangeError`
/// instead of attempting a gigantic allocation (the sparse-aware paths —
/// `shift`/`unshift`/`reverse`/`splice`'s window move — are unaffected, they
/// only touch indices that exist).
const MAX_GENERIC_ELEMENTS: u64 = 1 << 22;

/// Upper bound for the string `join` is allowed to build (see `array_join`).
const MAX_JOIN_LENGTH: usize = 1 << 20;

/// `ToObject(this)` for the generic Array.prototype paths.
fn to_object(heap: &mut Heap, obj: &Value) -> Result<Gc<Object>, RuntimeError> {
    match super::to_object(heap, obj) {
        Ok(Value::Object(o)) => Ok(o),
        Ok(_) => Err(RuntimeError::TypeError(
            "Array.prototype method called on a non-object".to_string(),
        )),
        Err(err) => Err(err),
    }
}

/// `ToLength(Get(O, "length"))` — saturating, so a huge `length` cannot make
/// the caller allocate or loop forever.
fn generic_length(_heap: &mut Heap, obj: &Value) -> u64 {
    let raw = match obj {
        Value::Object(o) => o
            .borrow()
            .property_get(&PropertyKey::well_known("length").expect("well-known name"))
            .map(|d| d.value.to_number_primitive()),
        _ => None,
    };
    let n = raw.unwrap_or(f64::NAN);
    if n.is_nan() || n <= 0.0 {
        0
    } else if n.is_infinite() {
        MAX_ARRAY_LENGTH
    } else {
        n.trunc().min(MAX_ARRAY_LENGTH as f64) as u64
    }
}

fn generic_get(heap: &mut Heap, obj: &Value, index: u64) -> Value {
    match obj {
        Value::Object(o) => o
            .borrow()
            .property_get(&PropertyKey::element(heap, index))
            .map(|d| d.value)
            .unwrap_or(Value::Undefined),
        _ => Value::Undefined,
    }
}

fn generic_set(heap: &mut Heap, obj: &Value, index: u64, value: Value) -> Result<(), RuntimeError> {
    match obj {
        Value::Object(o) => {
            let key = PropertyKey::element(heap, index);
            o.borrow_mut()
                .property_set(heap, key, value)
                .map(|_| ())
                .map_err(RuntimeError::from)
        }
        _ => Ok(()),
    }
}

/// `HasProperty(O, key)` — walks the prototype chain, as the spec requires.
fn generic_has(heap: &mut Heap, obj: &Value, index: u64) -> bool {
    match obj {
        Value::Object(o) => crate::vm::prototype::internal_has_property(
            *o,
            &PropertyKey::element(heap, index),
        )
        .unwrap_or(false),
        _ => false,
    }
}

/// `[[Delete]](O, key)`.
fn generic_delete(heap: &mut Heap, obj: &Value, index: u64) -> Result<bool, RuntimeError> {
    match obj {
        Value::Object(o) => {
            let key = PropertyKey::element(heap, index);
            crate::vm::prototype::internal_delete(heap, *o, &key)
        }
        .map_err(RuntimeError::TypeError),
        _ => Ok(true),
    }
}

/// `Set(O, "length", len, true)`.
fn generic_set_length(heap: &mut Heap, obj: &Value, len: u64) -> Result<(), RuntimeError> {
    match obj {
        Value::Object(o) => o
            .borrow_mut()
            .property_set(heap, PropertyKey::well_known("length").expect("well-known name"), Value::Number(len as f64))
            .map(|_| ())
            .map_err(RuntimeError::from),
        _ => Ok(()),
    }
}

/// Own index keys of `obj` below `limit`, ascending.
fn own_index_keys_below(obj: &Value, limit: u64) -> Vec<u64> {
    let Value::Object(o) = obj else {
        return Vec::new();
    };
    let keys = o.borrow().own_keys();
    let mut indices: Vec<u64> = keys
        .iter()
        .filter_map(|key| key.array_index().map(|index| index as u64))
        .filter(|index| *index < limit)
        .collect();
    indices.sort_unstable();
    indices.dedup();
    indices
}

/// Move the window `[from, to)` by `delta` indices (`delta > 0` moves towards
/// higher indices), touching only the indices that exist.
///
/// Mirrors "for each k: if HasProperty(from + k) then Set(to + k, Get(...))
/// else Delete(to + k)" without paying O(length) on a sparse receiver: the
/// destinations that do not receive a value are deleted, the rest are written
/// from a snapshot taken before anything is modified.
fn generic_window_move(
    heap: &mut Heap,
    obj: &Value,
    from: u64,
    to: u64,
    delta: i64,
    len: u64,
) -> Result<(), RuntimeError> {
    if to <= from || delta == 0 {
        return Ok(());
    }
    let present = own_index_keys_below(obj, len);
    let shift = |k: u64| -> u64 {
        if delta > 0 {
            k + delta as u64
        } else {
            k - (-delta) as u64
        }
    };

    let mut moves: Vec<(u64, Value)> = Vec::new();
    for k in &present {
        if *k >= from && *k < to {
            let value = generic_get(heap, obj, *k);
            moves.push((shift(*k), value));
        }
    }
    let destinations: std::collections::HashSet<u64> = moves.iter().map(|(d, _)| *d).collect();

    let (dest_from, dest_to) = (shift(from), shift(to - 1) + 1);
    for k in &present {
        if *k >= dest_from && *k < dest_to && !destinations.contains(k) {
            generic_delete(heap, obj, *k)?;
        }
    }
    for (dest, value) in moves {
        generic_set(heap, obj, dest, value)?;
    }
    Ok(())
}

/// Delete every *present* index in `[from, to)`.
fn generic_delete_range(
    heap: &mut Heap,
    obj: &Value,
    from: u64,
    to: u64,
    len: u64,
) -> Result<(), RuntimeError> {
    if to <= from {
        return Ok(());
    }
    for k in own_index_keys_below(obj, len) {
        if k >= from && k < to {
            generic_delete(heap, obj, k)?;
        }
    }
    Ok(())
}

/// `ToIntegerOrInfinity(arg)` resolved against a length: negatives count from
/// the end and the result is clamped into `[0, len]` (ES 23.1.3.3 steps 5-9).
///
/// `ToNumber`'s abrupt completion is propagated, so a `Symbol` argument raises
/// a TypeError instead of silently reading as `0`.
fn relative_index(arg: Option<&Value>, len: u64) -> Result<u64, RuntimeError> {
    let n = super::to_integer_or_infinity_throwing(arg)?;
    let len_i = len.min(i64::MAX as u64) as i64;
    let index = if n < 0 { n.saturating_add(len_i) } else { n };
    Ok(index.clamp(0, len_i) as u64)
}

/// `ToNumber(arg)` clamped into `[0, len]` with negatives counting from the end —
/// the bound shared by `slice` and the `start` of `splice`/`indexOf`.
fn clamped_index(arg: Option<&Value>, len: usize) -> Result<usize, RuntimeError> {
    let n = arg.map_or(Ok(f64::NAN), super::to_number_throwing)?;
    if n.is_nan() {
        return Ok(0);
    }
    let n = if n.is_infinite() {
        if n.is_sign_positive() {
            len as i64
        } else {
            0
        }
    } else {
        n.trunc() as i64
    };
    Ok(if n < 0 {
        ((len as i64) + n).max(0) as usize
    } else {
        (n as usize).min(len)
    })
}

/// `IsConcatSpreadable(value)` (ES 23.1.3.1.1): an Array is spread unless
/// `Symbol.isConcatSpreadable` says otherwise; a non-Array only when that
/// property is truthy.
fn is_concat_spreadable(value: &Value) -> bool {
    let Value::Object(obj_ref) = value else {
        return false;
    };
    let is_array = obj_ref.borrow().kind() == crate::vm::ObjectKind::Array;
    let flag = crate::vm::prototype::find_descriptor(
        *obj_ref,
        &super::is_concat_spreadable_symbol_key(),
    )
    .ok()
    .flatten()
    .map(|(_, desc)| desc.value);
    match flag {
        Some(Value::Undefined) | None => is_array,
        Some(v) => v.to_boolean(),
    }
}

// ─────────────────────────────────────────────────────────
// Prototype methods
// ─────────────────────────────────────────────────────────

/// `Array.prototype.at(index)` — negative indices count from the end
/// (ES 23.1.3.1).
pub fn array_at(heap: &mut Heap, obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        if let Some(arr) = obj_ref.borrow().as_array() {
            let len = arr.len() as i64;
            let n = super::to_integer_or_infinity_throwing(args.first())?;
            let index = if n < 0 { n + len } else { n };
            if index < 0 || index >= len {
                return Ok(Value::Undefined);
            }
            return Ok(arr.get(index as usize).cloned().unwrap_or(Value::Undefined));
        }
    }
    to_object(heap, obj)?;
    let len = generic_length(heap, obj);
    let n = super::to_integer_or_infinity_throwing(args.first())?;
    let len_i = len.min(i64::MAX as u64) as i64;
    let index = if n < 0 { n.saturating_add(len_i) } else { n };
    if index < 0 || index >= len_i {
        return Ok(Value::Undefined);
    }
    Ok(generic_get(heap, obj, index as u64))
}

/// `Array.prototype.copyWithin(target, start, end)`.
///
/// The range is read into a buffer first, which makes overlapping source and
/// destination ranges behave as the spec requires (the algorithm is defined in
/// terms of a snapshot of the values, not of the live elements).
pub fn array_copy_within(
    heap: &mut Heap,
    obj: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let len = if let Value::Object(obj_ref) = obj {
        if let Some(arr) = obj_ref.borrow().as_array() {
            arr.len() as u64
        } else {
            generic_length(heap, obj)
        }
    } else {
        generic_length(heap, obj)
    };

    let to = relative_index(args.first(), len)?;
    let from = relative_index(args.get(1), len)?;
    let end = match args.get(2) {
        Some(v) if !v.is_undefined() => relative_index(Some(v), len)?,
        _ => len,
    };
    // ToLength(2**53) must not be looped over.
    let count = end.saturating_sub(from).min(len.saturating_sub(to));
    if count > MAX_GENERIC_ELEMENTS {
        return Err(RuntimeError::RangeError(
            "Invalid array length".to_string(),
        ));
    }

    let mut buffer: Vec<Value> = Vec::with_capacity(count as usize);
    for k in 0..count {
        buffer.push(generic_get(heap, obj, from + k));
    }
    for (k, value) in buffer.into_iter().enumerate() {
        generic_set(heap, obj, to + k as u64, value)?;
    }
    Ok(obj.clone())
}

/// ES `Set(O, "length", …, true)` (`Throw` = true) for the real-array fast
/// paths, which mutate the dense store directly and so skip `[[Set]]`.
///
/// `push`/`pop`/`shift`/`unshift` all perform this Set — `pop` and `shift` even
/// when the array is empty — hence `Object.freeze(a); a.push()` is a TypeError
/// rather than a silent no-op.
fn set_length_throwing(array_obj: &ArrayObject) -> Result<(), RuntimeError> {
    if !array_obj.length_is_writable() {
        return Err(RuntimeError::TypeError(
            "Cannot assign to read-only property 'length'".to_string(),
        ));
    }
    Ok(())
}

/// `Array.prototype.push(...items)` (ES 23.1.3.20).
pub fn array_push(heap: &mut Heap, obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        if let Some(array_obj) = obj_ref.borrow_mut().as_array_mut() {
            set_length_throwing(array_obj)?;
            for arg in args {
                array_obj.push(arg.clone())?;
            }
            return Ok(Value::Number(array_obj.len() as f64));
        }
    }
    to_object(heap, obj)?;
    let len = generic_length(heap, obj);
    let count = args.len() as u64;
    let new_len = len.saturating_add(count);
    if new_len > MAX_ARRAY_LENGTH {
        return Err(RuntimeError::TypeError("Invalid array length".to_string()));
    }
    for (i, arg) in args.iter().enumerate() {
        generic_set(heap, obj, len + i as u64, arg.clone())?;
    }
    generic_set_length(heap, obj, new_len)?;
    Ok(Value::Number(new_len as f64))
}

/// `Array.prototype.pop()` (ES 23.1.3.19).
pub fn array_pop(heap: &mut Heap, obj: &Value) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        if let Some(array_obj) = obj_ref.borrow_mut().as_array_mut() {
            // Step 3 performs `Set(O, "length", 0, true)` even for an empty
            // array, so a non-writable length aborts before anything changes.
            set_length_throwing(array_obj)?;
            return array_obj.pop();
        }
    }
    to_object(heap, obj)?;
    let len = generic_length(heap, obj);
    if len == 0 {
        generic_set_length(heap, obj, 0)?;
        return Ok(Value::Undefined);
    }
    let index = len - 1;
    let element = generic_get(heap, obj, index);
    if !generic_delete(heap, obj, index)? {
        return Err(RuntimeError::TypeError("Cannot delete property".to_string()));
    }
    generic_set_length(heap, obj, index)?;
    Ok(element)
}

/// `Array.prototype.shift()` (ES 23.1.3.29).
pub fn array_shift(heap: &mut Heap, obj: &Value) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        if let Some(array_obj) = obj_ref.borrow_mut().as_array_mut() {
            set_length_throwing(array_obj)?;
            return array_obj.shift();
        }
    }
    to_object(heap, obj)?;
    let len = generic_length(heap, obj);
    if len == 0 {
        generic_set_length(heap, obj, 0)?;
        return Ok(Value::Undefined);
    }
    let first = generic_get(heap, obj, 0);
    generic_window_move(heap, obj, 1, len, -1, len)?;
    generic_delete_range(heap, obj, len - 1, len, len)?;
    generic_set_length(heap, obj, len - 1)?;
    Ok(first)
}

/// `Array.prototype.unshift(...items)` (ES 23.1.3.32).
pub fn array_unshift(heap: &mut Heap, obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        if let Some(array_obj) = obj_ref.borrow_mut().as_array_mut() {
            set_length_throwing(array_obj)?;
            for arg in args.iter().rev() {
                array_obj.unshift(arg.clone())?;
            }
            return Ok(Value::Number(array_obj.len() as f64));
        }
    }
    to_object(heap, obj)?;
    let len = generic_length(heap, obj);
    let count = args.len() as u64;
    let new_len = len.saturating_add(count);
    if new_len > MAX_ARRAY_LENGTH {
        return Err(RuntimeError::TypeError("Invalid array length".to_string()));
    }
    if count > 0 {
        generic_window_move(heap, obj, 0, len, count as i64, len)?;
        for (i, arg) in args.iter().enumerate() {
            generic_set(heap, obj, i as u64, arg.clone())?;
        }
    }
    generic_set_length(heap, obj, new_len)?;
    Ok(Value::Number(new_len as f64))
}

/// `Array.prototype.reverse()` (ES 23.1.3.24).
///
/// Implemented over the present indices: a pair with exactly one side present
/// moves that value to the other side, a pair with both present swaps them.
/// That is what the spec's `lower`/`upper` loop produces, without iterating
/// `length / 2` times on a sparse receiver.
pub fn array_reverse(heap: &mut Heap, obj: &Value) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        let mut borrowed = obj_ref.borrow_mut();
        if let Some(array_obj) = borrowed.as_array_mut() {
            array_obj.reverse()?;
            return Ok(obj.clone());
        }
    }
    to_object(heap, obj)?;
    let len = generic_length(heap, obj);
    if len < 2 {
        return Ok(obj.clone());
    }
    let present = own_index_keys_below(obj, len);
    let present_set: std::collections::HashSet<u64> = present.iter().copied().collect();

    let mut swaps: Vec<(u64, u64)> = Vec::new();
    let mut moves: Vec<(u64, Value)> = Vec::new();
    let mut deletes: Vec<u64> = Vec::new();
    for k in &present {
        let other = len - 1 - *k;
        if other == *k {
            // Middle element of an odd-length window: nothing to do.
            continue;
        }
        if present_set.contains(&other) {
            if *k < other {
                swaps.push((*k, other));
            }
        } else {
            moves.push((other, generic_get(heap, obj, *k)));
            deletes.push(*k);
        }
    }

    for (lo, hi) in swaps {
        let (low_value, high_value) = (generic_get(heap, obj, lo), generic_get(heap, obj, hi));
        generic_set(heap, obj, lo, high_value)?;
        generic_set(heap, obj, hi, low_value)?;
    }
    for (dest, value) in moves {
        generic_set(heap, obj, dest, value)?;
    }
    for k in deletes {
        generic_delete(heap, obj, k)?;
    }
    Ok(obj.clone())
}

/// `LengthOfArrayLike` for the **generic** search paths, capped at the engine's
/// iteration budget — the same `1 << 24` the VM's `array_like_length` uses.
///
/// Without the cap a receiver that merely *claims* `length = 2**32 - 1`
/// (`Array.prototype.indexOf.call({ length: 2**32 - 1 }, 1)`, which test262
/// exercises) turns one call into four billion `[[Get]]`s; the suite wall clock
/// went from ~130s to ~520s before this.
fn capped_generic_length(heap: &mut Heap, obj: &Value) -> u64 {
    generic_length(heap, obj).min(1 << 24)
}

/// `Array.prototype.indexOf(searchElement[, fromIndex])` (ES 23.1.3.11).
///
/// Generic over array-likes: `Array.prototype.indexOf.call('ab', 'b')` is `1`
/// because `ToObject('ab')` is a String wrapper whose index properties are the
/// elements. The dense-array fast path stays first; anything else goes through
/// `HasProperty` + `[[Get]]` one index at a time.
pub fn array_index_of(
    heap: &mut Heap,
    obj: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let needle = args.first().cloned().unwrap_or(Value::Undefined);
    // Dense fast path — **without** copying the elements: `indexOf` on a big
    // array must not allocate a snapshot per call.
    if let Value::Object(obj_ref) = obj {
        let borrowed = obj_ref.borrow();
        if let Some(dense) = borrowed.as_array().and_then(|array| array.dense_elements()) {
            let from = if args.len() < 2 {
                0
            } else {
                clamped_index(Some(&args[1]), dense.len())?
            };
            return Ok(Value::Number(
                match dense[from..].iter().position(|v| v.strict_eq(&needle)) {
                    Some(offset) => (from + offset) as f64,
                    None => -1.0,
                },
            ));
        }
    }
    let len = capped_generic_length(heap, obj);
    let mut index = relative_index(args.get(1), len)?;
    while index < len {
        // `HasProperty` first: a hole may still be visible through the prototype.
        if generic_has(heap, obj, index) && generic_get(heap, obj, index).strict_eq(&needle) {
            return Ok(Value::Number(index as f64));
        }
        index += 1;
    }
    Ok(Value::Number(-1.0))
}

/// `Array.prototype.includes(searchElement[, fromIndex])` (ES 23.1.3.13).
pub fn array_includes(
    heap: &mut Heap,
    obj: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let needle = args.first().cloned().unwrap_or(Value::Undefined);
    let len = capped_generic_length(heap, obj);
    let mut index = relative_index(args.get(1), len)?;
    while index < len {
        // No `HasProperty` step here: holes compare as `undefined`.
        if crate::vm::object::same_value_zero(&generic_get(heap, obj, index), &needle) {
            return Ok(Value::Bool(true));
        }
        index += 1;
    }
    Ok(Value::Bool(false))
}

/// `Array.prototype.lastIndexOf(searchElement[, fromIndex])`.
pub fn array_last_index_of(
    heap: &mut Heap,
    obj: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let needle = args.first().cloned().unwrap_or(Value::Undefined);
    let len = capped_generic_length(heap, obj);
    if len == 0 {
        return Ok(Value::Number(-1.0));
    }
    // `fromIndex` defaults to +Infinity here (unlike `indexOf`, whose default is 0).
    let from = if args.len() < 2 {
        len as i64 - 1
    } else {
        let n = super::to_integer_or_infinity_throwing(args.get(1))?;
        if n >= 0 {
            n.min(len as i64 - 1)
        } else {
            let wrapped = len as i64 + n;
            if wrapped < 0 {
                return Ok(Value::Number(-1.0));
            }
            wrapped
        }
    };
    let mut index = from;
    while index >= 0 {
        if generic_has(heap, obj, index as u64)
            && generic_get(heap, obj, index as u64).strict_eq(&needle)
        {
            return Ok(Value::Number(index as f64));
        }
        index -= 1;
    }
    Ok(Value::Number(-1.0))
}

/// `Array.prototype.fill(value[, start[, end]])` (ES 23.1.3.6).
pub fn array_fill(heap: &mut Heap, obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        let mut arr = obj_ref.borrow_mut();
        if let Some(array_obj) = arr.as_array_mut() {
            let value = args.first().cloned().unwrap_or(Value::Undefined);
            let len = array_obj.len();
            let resolve = |arg: Option<&Value>, default: usize| -> Result<usize, RuntimeError> {
                match arg {
                    Some(v) => {
                        let n = super::to_number_throwing(v)?;
                        Ok(if n < 0.0 {
                            ((len as f64) + n).max(0.0) as usize
                        } else {
                            (n as usize).min(len)
                        })
                    }
                    None => Ok(default),
                }
            };
            let start = resolve(args.get(1), 0)?;
            let end = resolve(args.get(2), len)?;
            for i in start..end {
                if let Some(slot) = array_obj.get_mut(i) {
                    *slot = value.clone();
                }
            }
            return Ok(obj.clone());
        }
    }
    to_object(heap, obj)?;
    let len = generic_length(heap, obj);
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    let start = relative_index(args.get(1), len)?;
    let end = match args.get(2) {
        Some(v) if !v.is_undefined() => relative_index(Some(v), len)?,
        _ => len,
    };
    if end.saturating_sub(start) > MAX_GENERIC_ELEMENTS {
        return Err(RuntimeError::RangeError(
            "Invalid array length".to_string(),
        ));
    }
    for k in start..end {
        generic_set(heap, obj, k, value.clone())?;
    }
    Ok(obj.clone())
}

/// `Array.prototype.join(separator)` (ES 23.1.3.15).
pub fn array_join(heap: &mut Heap, obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        let arr = obj_ref.borrow();
        if let Some(array_obj) = arr.as_array() {
            let sep = if args.is_empty() {
                ","
            } else {
                &args[0].to_js_string_primitive()
            };
            return Ok(Value::string(&array_obj.join(sep)));
        }
    }
    to_object(heap, obj)?;
    let separator = args
        .first()
        .map(|v| v.to_js_string_primitive())
        .unwrap_or_else(|| ",".to_string());
    let len = generic_length(heap, obj);
    if len == 0 {
        return Ok(Value::string(""));
    }
    // Every index past the first contributes a separator, present or not; a
    // `length` near 2^53 must therefore fail fast instead of building a string
    // that cannot exist anyway.
    let separator_bytes = separator.len().max(1) as u64;
    if len.saturating_sub(1).saturating_mul(separator_bytes) > MAX_JOIN_LENGTH as u64 {
        // The reference engines raise a `TypeError` here (`join` has no
        // specified error for "the result cannot exist"); match them.
        return Err(RuntimeError::TypeError("Invalid string length".to_string()));
    }
    // A separator precedes every index but the first, whether or not that index
    // exists, so `written` counts the separators emitted so far (= the last
    // index written) and index `k` needs `k - written` more.
    let mut out = String::new();
    let mut written = 0u64;
    for k in own_index_keys_below(obj, len) {
        for _ in written..k {
            out.push_str(&separator);
        }
        written = k;
        let value = generic_get(heap, obj, k);
        if !matches!(value, Value::Undefined | Value::Null) {
            out.push_str(&value.to_js_string_primitive());
        }
    }
    let separators_after = len - 1;
    for _ in written..separators_after {
        out.push_str(&separator);
    }
    Ok(Value::string(&out))
}

/// `Array.prototype.slice(start, end)` (ES 23.1.3.25).
pub fn array_slice(heap: &mut Heap, obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        let arr = obj_ref.borrow();
        if let Some(array_obj) = arr.as_array() {
            let len = array_obj.len();
            let start = clamped_index(args.first(), len)?;
            // ES 22.1.3.22: `end === undefined` ⇒ `len`，无论参数是省略还是
            // 显式传入 `undefined`（与下面的泛型路径同语义）。
            let end = if args.get(1).map_or(true, Value::is_undefined) {
                len
            } else {
                clamped_index(args.get(1), len)?
            };
            let sliced = array_obj.slice(start, end);
            return Ok(Value::Object(heap.alloc(Object::Array(sliced))));
        }
    }
    to_object(heap, obj)?;
    let len = generic_length(heap, obj);
    let start = relative_index(args.first(), len)?;
    let end = match args.get(1) {
        Some(v) if !v.is_undefined() => relative_index(Some(v), len)?,
        _ => len,
    };
    let count = end.saturating_sub(start);
    if count > MAX_MATERIALIZED_LEN as u64 {
        return Err(RuntimeError::RangeError("Invalid array length".to_string()));
    }
    let mut result = ArrayObject::new();
    for k in 0..count {
        let index = start + k;
        if generic_has(heap, obj, index) {
            result.push(generic_get(heap, obj, index))?;
        } else {
            result.push(Value::Undefined)?;
            result.mark_hole(k as usize);
        }
    }
    Ok(Value::Object(heap.alloc(Object::Array(result))))
}

/// `Array.prototype.flat([depth])` (ES 23.1.3.?) — depth defaults to 1, and
/// holes are *skipped* rather than materialised as `undefined` (they are not
/// elements, so there is nothing to flatten).
///
/// `flatMap` is deliberately absent: its callback would have to call back into
/// JS, which only the VM can do.
pub fn array_flat(heap: &mut Heap, obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    to_object(heap, obj)?;
    let depth = match args.first() {
        None => 1usize,
        Some(v) => {
            let n = v.to_number_primitive();
            if n.is_nan() || n <= 0.0 {
                0usize
            } else if n.is_infinite() {
                usize::MAX
            } else {
                n.floor() as usize
            }
        }
    };
    let mut out: Vec<Value> = Vec::new();
    flatten_into(heap, &mut out, obj, depth);
    Ok(Value::Object(heap.alloc(Object::Array(ArrayObject::from_vec(out)))))
}

/// ES `FlattenIntoArray`: the depth test happens **per element**, not on entry —
/// an array element is spread while `depth > 0`, and only then do its own items
/// get `depth - 1`. (Checking `depth == 0` on entry instead would keep the
/// element whole and make `flat()` behave like `flat(0)`.)
fn flatten_into(heap: &mut Heap, out: &mut Vec<Value>, value: &Value, depth: usize) {
    let len = generic_length(heap, value);
    for i in 0..len {
        // A hole is not an element, so `flat` drops it.
        if !generic_has(heap, value, i) {
            continue;
        }
        let element = generic_get(heap, value, i);
        let is_array =
            matches!(element, Value::Object(ref o) if o.borrow().kind() == ObjectKind::Array);
        if is_array && depth > 0 {
            flatten_into(heap, out, &element, depth - 1);
        } else {
            out.push(element);
        }
    }
}

/// `Array.prototype.concat(...items)` (ES 23.1.3.1).
///
/// Items are spread when `IsConcatSpreadable` says so, which is what
/// `Symbol.isConcatSpreadable` is for.
pub fn array_concat(heap: &mut Heap, obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let mut result = ArrayObject::new();
    let mut append = |item: &Value,
                      result: &mut ArrayObject|
     -> Result<(), RuntimeError> {
        if is_concat_spreadable(item) {
            let len = generic_length(heap, item);
            if len > MAX_MATERIALIZED_LEN as u64 {
                return Err(RuntimeError::RangeError("Invalid array length".to_string()));
            }
            for k in 0..len {
                result.push(generic_get(heap, item, k))?;
            }
        } else {
            result.push(item.clone())?;
        }
        Ok(())
    };

    append(obj, &mut result)?;
    for arg in args {
        append(arg, &mut result)?;
    }
    Ok(Value::Object(heap.alloc(Object::Array(result))))
}

/// `Array.prototype.splice(start, deleteCount, ...items)` (ES 23.1.3.28).
pub fn array_splice(heap: &mut Heap, obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Object(obj_ref) = obj {
        let mut arr = obj_ref.borrow_mut();
        if let Some(array_obj) = arr.as_array_mut() {
            let len = array_obj.len();
            let start = clamped_index(args.first(), len)?;
            // ES 23.1.3.28 第 7 步按**实参个数**分支，不是按值：
            //   0 个 → 不删；1 个（只有 start）→ 删到结尾；
            //   ≥2 个 → `ToIntegerOrInfinity(deleteCount)`，于是**显式**的
            //   `undefined` 是 0 (`x.splice(1, undefined)` 一条都不删，
            //   `S15.4.4.12_A1.5_T1/T2`)，而对象会跑它的 `valueOf`。
            let delete_count = match args.len() {
                0 => 0,
                1 => len - start,
                _ => {
                    if args[1].is_undefined() {
                        0
                    } else {
                        let n = super::to_number_throwing(&args[1])?;
                        let n = if n.is_nan() || n < 0.0 {
                            0usize
                        } else if n.is_infinite() {
                            len - start
                        } else {
                            n.trunc() as usize
                        };
                        n.min(len - start)
                    }
                }
            };
            let insert_items: Vec<Value> = if args.len() > 2 {
                args[2..].to_vec()
            } else {
                vec![]
            };
            let removed = array_obj.splice(start, delete_count, &insert_items)?;
            return Ok(Value::Object(heap.alloc(Object::Array(ArrayObject::from_vec(removed,)))));
        }
    }

    to_object(heap, obj)?;
    let len = generic_length(heap, obj);
    let start = relative_index(args.first(), len)?;
    // 与密集路径同一口径（第 7 步按实参个数分支）。
    let delete_count = match args.len() {
        0 => 0,
        1 => len - start,
        _ => match args.get(1) {
            Some(Value::Undefined) => 0,
            Some(v) => {
                let n = super::to_integer_or_infinity_throwing(Some(v))?;
                n.max(0).min((len - start) as i64) as u64
            }
            None => len - start,
        },
    };
    let items: &[Value] = if args.len() > 2 { &args[2..] } else { &[] };
    let item_count = items.len() as u64;
    let new_len = len - delete_count + item_count;
    if new_len > MAX_ARRAY_LENGTH {
        return Err(RuntimeError::TypeError("Invalid array length".to_string()));
    }

    // 1. Snapshot the removed range (holes stay holes in the result). The
    //    removed array's length is `delete_count`, which an array-like may have
    //    set far beyond what can be materialized.
    if delete_count > MAX_GENERIC_ELEMENTS {
        return Err(RuntimeError::RangeError(
            "Invalid array length".to_string(),
        ));
    }
    let mut removed = ArrayObject::new();
    for k in 0..delete_count {
        let index = start + k;
        if generic_has(heap, obj, index) {
            removed.push(generic_get(heap, obj, index))?;
        } else {
            removed.push(Value::Undefined)?;
            removed.mark_hole(k as usize);
        }
    }

    // 2. Move the tail, then write the inserted items.
    if item_count < delete_count {
        generic_window_move(heap, obj, start + delete_count, len, -((delete_count - item_count) as i64), len)?;
        // Everything past the new length is dropped.
        generic_delete_range(heap, obj, new_len, len, len)?;
    } else if item_count > delete_count {
        generic_window_move(heap, obj, start + delete_count, len, (item_count - delete_count) as i64, len)?;
    }
    for (i, item) in items.iter().enumerate() {
        generic_set(heap, obj, start + i as u64, item.clone())?;
    }
    generic_set_length(heap, obj, new_len)?;
    Ok(Value::Object(heap.alloc(Object::Array(removed))))
}

impl crate::vm::native::ArrayOp {
    /// 由方法身份直接选实现，vm 侧不再经过 `call_prototype_method` 名字表。
    pub(crate) fn call(
        self,
        heap: &mut crate::vm::gc::Heap,
        obj: &Value,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        use crate::vm::native::ArrayOp as Op;
        match self {
            Op::CopyWithin => array_copy_within(heap, obj, args),
            Op::Flat => array_flat(heap, obj, args),
            Op::Push => array_push(heap, obj, args),
            Op::Pop => array_pop(heap, obj),
            Op::Shift => array_shift(heap, obj),
            Op::Unshift => array_unshift(heap, obj, args),
            Op::Fill => array_fill(heap, obj, args),
            Op::Join => array_join(heap, obj, args),
            Op::Slice => array_slice(heap, obj, args),
            Op::Includes => array_includes(heap, obj, args),
            Op::At => array_at(heap, obj, args),
            Op::Concat => array_concat(heap, obj, args),
            Op::Reverse => array_reverse(heap, obj),
            Op::Splice => array_splice(heap, obj, args),
            Op::IndexOf => array_index_of(heap, obj, args),
            Op::LastIndexOf => array_last_index_of(heap, obj, args),
            Op::ToLocaleString => Ok(Value::string(&obj.to_js_string_primitive())),
            Op::ToString => super::dispatch_to_string(heap, obj),
            // 以下一族由 VM 的回调宿主处理，不会走到纯实现兜底。
            Op::Map
            | Op::Filter
            | Op::ForEach
            | Op::Some
            | Op::Every
            | Op::Reduce
            | Op::ReduceRight
            | Op::Find
            | Op::FindIndex
            | Op::FlatMap
            | Op::Sort
            | Op::FindLast
            | Op::FindLastIndex
            | Op::ToReversed
            | Op::ToSorted
            | Op::ToSpliced
            | Op::With => Err(RuntimeError::TypeError(format!(
                "Array.prototype.{} must be handled by the VM",
                self.as_str()
            ))),
        }
    }
}
