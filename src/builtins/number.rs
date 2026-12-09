pub use crate::vm::convert::{number_constructor};
use std::cell::RefCell;
use std::rc::Rc;

use crate::RuntimeError;
pub use crate::vm::convert::{number_to_fixed_ready, number_to_exponential_ready, number_to_precision_ready};
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::JSObject;
use crate::vm::value::Value;

use super::number_to_string;
use super::number_to_string_radix;
use crate::vm::native::{HeapImpl, NativeEntry};

// ─────────────────────────────────────────────────────────
// Prototype registration
// ─────────────────────────────────────────────────────────

pub fn register_number_prototype(proto: &Gc<Object>, heap: &mut Heap) {
    use super::{set_prototype_method_arity_impl, set_prototype_method_impl};

    // 归属（Number 而非 String/Array）现在由函数对象身份携带，`this` 只做
    // brand check（`require_number`），分派口不再按接收者形状猜。
    let methods: &[(&str, usize, HeapImpl)] = &[
        ("valueOf", 0, |_h, t, _a| number_value_of(t)),
        ("toLocaleString", 0, |_h, t, _a| number_to_string_proto(t)),
    ];
    for (name, length, entry) in methods {
        set_prototype_method_impl(proto, heap, name, NativeEntry::Heap(*entry), *length, name);
    }
    use crate::vm::native::VmSlot;
    for (name, length, slot) in [
        ("toFixed", 1, VmSlot::NumberToFixed),
        ("toExponential", 1, VmSlot::NumberToExponential),
        ("toPrecision", 1, VmSlot::NumberToPrecision),
    ] {
        set_prototype_method_impl(proto, heap, name, slot.entry(), length, name);
    }
    // `Number.prototype.toString.length` is 1（radix 算一个形参），
    // 其他所有 `toString` 都是 0，名字推不出来，只能显式给。
    set_prototype_method_arity_impl(
        proto,
        heap,
        "toString",
        1,
        crate::vm::native::VmSlot::NumberToString.entry(),
    "toString");
}

fn number_value_of(obj: &Value) -> Result<Value, RuntimeError> {
    // `thisNumberValue`：包装对象解包，别的接收者（`{}` / `'1'`）抛 TypeError。
    Ok(Value::Number(super::require_number(obj)?))
}

fn number_to_string_proto(obj: &Value) -> Result<Value, RuntimeError> {
    Ok(Value::string(&number_to_string(super::require_number(obj)?)))
}

/// `Number.prototype.toString([radix])`.
///
/// `radix` defaults to 10; outside `[2, 36]` a `RangeError` is raised, as the
/// spec requires (`toString` on a number is the only numeric conversion that
/// honours a radix).
pub fn number_to_string_with_radix(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let n = super::require_number(obj)?;
    let radix = match args.first() {
        None | Some(Value::Undefined) => 10,
        Some(v) => {
            let r = v.to_number();
            if r != 10.0 && (r < 2.0 || r > 36.0 || r.is_nan()) {
                return Err(RuntimeError::RangeError(
                    "toString() radix argument must be between 2 and 36".to_string(),
                ));
            }
            r as u32
        }
    };
    Ok(Value::string(&number_to_string_radix(n, radix)))
}

// ─────────────────────────────────────────────────────────
// Number constructor
// ─────────────────────────────────────────────────────────



// ─────────────────────────────────────────────────────────
// Static methods
// ─────────────────────────────────────────────────────────

pub fn register_number_statics(number_fn: &Value, _proto: &Gc<Object>, heap: &mut Heap) {
    use super::set_static_method_impl;
    let pure: &[(&str, usize, HeapImpl)] = &[
        ("isNaN", 1, |_h, _t, a| number_is_nan(a)),
        ("isFinite", 1, |_h, _t, a| number_is_finite(a)),
        ("isInteger", 1, |_h, _t, a| number_is_integer(a)),
        ("isSafeInteger", 1, |_h, _t, a| {
            // ES 20.1.2.5：非 Number 值直接 false，不做 ToNumber。
            Ok(Value::Bool(match a.first() {
                Some(Value::Number(n)) => {
                    n.is_finite() && n.fract() == 0.0 && n.abs() <= 9007199254740991.0
                }
                _ => false,
            }))
        }),
        ("parseInt", 2, |_h, _t, a| super::global_parse_int(a)),
        ("parseFloat", 1, |_h, _t, a| super::global_parse_float(a)),
    ];
    for (name, length, f) in pure {
        set_static_method_impl(number_fn, name, heap, NativeEntry::Heap(*f), *length, name);
    }

    // Numeric constants live as own properties of the constructor.
    if let Value::Object(obj_ref) = number_fn {
        let constants: [(&str, f64); 8] = [
            ("MAX_SAFE_INTEGER", 9007199254740991.0),
            ("MIN_SAFE_INTEGER", -9007199254740991.0),
            ("MAX_VALUE", f64::MAX),
            ("MIN_VALUE", 5e-324),
            ("EPSILON", f64::EPSILON),
            ("POSITIVE_INFINITY", f64::INFINITY),
            ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
            ("NaN", f64::NAN),
        ];
        // Numeric constants are read-only, non-enumerable, non-configurable.
        for (name, value) in constants {
            let desc = super::constant_descriptor(Value::Number(value));
            let key = crate::vm::PropertyKey::intern(heap, name);
            let _ = obj_ref.borrow_mut().define_property(heap, key, desc);
        }
    }
}

pub fn number_is_nan(args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Ok(Value::Bool(false));
    }
    match args[0] {
        Value::Number(n) => Ok(Value::Bool(n.is_nan())),
        _ => Ok(Value::Bool(false)),
    }
}

pub fn number_is_finite(args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Ok(Value::Bool(false));
    }
    match args[0] {
        Value::Number(n) => Ok(Value::Bool(n.is_finite())),
        _ => Ok(Value::Bool(false)),
    }
}

pub fn number_is_integer(args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Ok(Value::Bool(false));
    }
    match args[0] {
        Value::Number(n) => {
            if !n.is_finite() || n.is_nan() {
                return Ok(Value::Bool(false));
            }
            Ok(Value::Bool(n.fract() == 0.0))
        }
        _ => Ok(Value::Bool(false)),
    }
}

// ─────────────────────────────────────────────────────────
// Prototype methods
// ─────────────────────────────────────────────────────────



/// `Number.prototype.toFixed`，参数已由 VM 做过可观察的 ToIntegerOrInfinity。


/// `Number.prototype.toExponential`；`None` 表示参数省略/undefined。


/// `Number.prototype.toPrecision`；`None` 表示省略/undefined。



/// 纯内建兜底（无 VM，参数转换不跑用户代码；正常入口走 VmSlot）。
pub fn number_to_fixed(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let n = super::require_number(obj)?;
    let d = args.first().map(|v| v.to_number() as i64).unwrap_or(0);
    number_to_fixed_ready(n, Some(d))
}

pub fn number_to_exponential(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let n = super::require_number(obj)?;
    let d = args.first().filter(|v| !v.is_undefined()).map(|v| v.to_number() as i64);
    number_to_exponential_ready(n, d)
}

pub fn number_to_precision(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let n = super::require_number(obj)?;
    let p = args.first().filter(|v| !v.is_undefined()).map(|v| v.to_number() as i64);
    number_to_precision_ready(n, p)
}
