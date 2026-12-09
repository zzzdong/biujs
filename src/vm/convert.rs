//! 纯 JS 转换与函数元数据辅助（原在 builtins，下移到 vm 层以打断模块环）。

use crate::RuntimeError;
use crate::vm::ObjectKind;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::JSObject;
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

pub fn wrapper_prototype(heap: &Heap, name: &str) -> Option<Gc<Object>> {
    heap.realm().prototype(name)
}

pub fn to_object(heap: &mut Heap, value: &Value) -> Result<Value, RuntimeError> {
    match value {
        Value::Object(_) | Value::Function(_) => Ok(value.clone()),
        Value::Undefined | Value::Null => Err(RuntimeError::TypeError(
            "Cannot convert undefined or null to object".to_string(),
        )),
        kind => {
            let name: &'static str = match kind {
                Value::Bool(_) => "Boolean",
                Value::Number(_) => "Number",
                Value::String(_) => "String",
                Value::Symbol(_) => "Symbol",
                _ => "Object",
            };
            let proto = wrapper_prototype(heap, name);
            Ok(Value::Object(heap.alloc(Object::PrimitiveWrapper(
                crate::vm::object::PrimitiveWrapperObject::new(value.clone(), proto),
            ))))
        }
    }
}

pub fn to_integer_or_infinity(value: Option<&Value>) -> i64 {
    let n = value.map(|v| v.to_number()).unwrap_or(f64::NAN);
    if n.is_nan() {
        return 0;
    }
    if n.is_infinite() {
        return if n.is_sign_positive() { i64::MAX } else { i64::MIN };
    }
    let truncated = n.trunc();
    if truncated >= i64::MAX as f64 {
        i64::MAX
    } else if truncated <= i64::MIN as f64 {
        i64::MIN
    } else {
        truncated as i64
    }
}

pub fn to_uint16(n: f64) -> u16 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    let truncated = n.trunc();
    let rem = truncated % 65_536.0;
    (rem as i64 % 65_536) as u16
}

pub fn to_uint32_number(n: f64) -> u32 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    (n.trunc().rem_euclid(4_294_967_296.0)) as u32
}

pub fn next_char_boundary(s: &str, at: usize) -> usize {
    let mut i = at + 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i.min(s.len())
}

pub fn require_object_coercible(value: &Value) -> Result<&Value, RuntimeError> {
    match value {
        Value::Undefined | Value::Null => Err(RuntimeError::TypeError(
            "Cannot convert undefined or null to object".to_string(),
        )),
        other => Ok(other),
    }
}

pub fn to_string_throwing(value: &Value) -> Result<String, RuntimeError> {
    match value {
        Value::Symbol(_) => Err(RuntimeError::TypeError(
            "Cannot convert a Symbol value to a string".to_string(),
        )),
        _ => Ok(value.to_js_string()),
    }
}

pub fn to_number_throwing(value: &Value) -> Result<f64, RuntimeError> {
    match value {
        Value::Symbol(_) => Err(RuntimeError::TypeError(
            "Cannot convert a Symbol value to a number".to_string(),
        )),
        _ => Ok(value.to_number()),
    }
}

pub fn string_receiver(value: &Value) -> Result<String, RuntimeError> {
    require_object_coercible(value)?;
    to_string_throwing(value)
}

pub fn require_string(value: &Value) -> Result<String, RuntimeError> {
    let incompatible = || {
        RuntimeError::TypeError(
            "String.prototype.toString/valueOf called on an incompatible receiver".to_string(),
        )
    };
    match value {
        Value::String(text) => Ok(text.to_string()),
        Value::Object(obj_ref) => {
            let borrowed = obj_ref.borrow();
            if let crate::vm::gc::Object::PrimitiveWrapper(wrapper) = &*borrowed
                && let Value::String(text) = wrapper.wrapped()
            {
                return Ok(text.to_string());
            }
            Err(incompatible())
        }
        _ => Err(incompatible()),
    }
}

pub fn to_integer_or_infinity_throwing(value: Option<&Value>) -> Result<i64, RuntimeError> {
    let n = match value {
        Some(v) => to_number_throwing(v)?,
        None => f64::NAN,
    };
    Ok(to_integer_or_infinity_from(n))
}

fn to_integer_or_infinity_from(n: f64) -> i64 {
    if n.is_nan() {
        return 0;
    }
    if n.is_infinite() {
        return if n.is_sign_positive() { i64::MAX } else { i64::MIN };
    }
    let truncated = n.trunc();
    if truncated >= i64::MAX as f64 {
        i64::MAX
    } else if truncated <= i64::MIN as f64 {
        i64::MIN
    } else {
        truncated as i64
    }
}

pub fn to_length_throwing(value: &Value) -> Result<u64, RuntimeError> {
    let n = to_number_throwing(value)?;
    Ok(to_length_from(n))
}

fn to_length_from(n: f64) -> u64 {
    if n.is_nan() || n <= 0.0 {
        0
    } else if n.is_infinite() {
        (1u64 << 53) - 1
    } else {
        n.trunc().min(((1u64 << 53) - 1) as f64) as u64
    }
}

pub fn method_descriptor(value: Value) -> PropertyDescriptor {
    PropertyDescriptor {
        value,
        writable: true,
        enumerable: false,
        configurable: true,
        getter: None,
        setter: None,
    }
}

pub fn require_number(value: &Value) -> Result<f64, RuntimeError> {
    let incompatible = || {
        RuntimeError::TypeError(
            "Number.prototype method called on an incompatible receiver".to_string(),
        )
    };
    match value {
        Value::Number(n) => Ok(*n),
        Value::Object(obj_ref) => {
            let borrowed = obj_ref.borrow();
            if let crate::vm::gc::Object::PrimitiveWrapper(wrapper) = &*borrowed
                && let Value::Number(n) = wrapper.wrapped()
            {
                return Ok(*n);
            }
            Err(incompatible())
        }
        _ => Err(incompatible()),
    }
}

pub fn is_native_function(val: &Value) -> bool {
    match val {
        Value::Object(obj_ref) => obj_ref.borrow().kind() == ObjectKind::NativeFunction,
        _ => false,
    }
}

pub fn native_function_name(val: &Value) -> Option<String> {
    match val {
        Value::Object(obj_ref) => {
            let borrowed = obj_ref.borrow();
            if borrowed.kind() == ObjectKind::NativeFunction {
                borrowed.as_native_function()
                    .map(|f| f.name.clone())
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn validate_array_length(n: f64) -> Result<usize, RuntimeError> {
    let int_len = to_uint32(n) as usize;
    if n != int_len as f64 {
        return Err(RuntimeError::RangeError(
            "Invalid array length".to_string(),
        ));
    }
    Ok(int_len)
}

pub(crate) fn to_uint32(n: f64) -> u32 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    let truncated = n.trunc();
    let rem = truncated % 4_294_967_296.0; // 2**32
    (rem as i64 % 4_294_967_296i64) as u32
}

pub fn quote_json_string(value: &str, out: &mut String) {
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn is_unknown_builtin(err: &RuntimeError) -> bool {
    matches!(
        err,
        RuntimeError::TypeError(msg)
            if msg.starts_with("unknown prototype method: ")
                || msg.starts_with("unknown static method: ")
                || msg.starts_with("unknown built-in: ")
    )
}

pub fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == 0.0 {
        // Also covers `-0`.
        return "0".to_string();
    }
    if n < 0.0 {
        return format!("-{}", number_to_string(-n));
    }
    if n.is_infinite() {
        return "Infinity".to_string();
    }

    // `s * 10^(n_es - k)` is exactly `n`, with `k = |s|` minimal.
    let scientific = format!("{n:e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("`{:e}` always emits an exponent");
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n_es = exponent + 1;

    if k <= n_es && n_es <= 21 {
        // Integers: the digits, then `n_es - k` zeros.
        let mut out = digits;
        out.push_str(&"0".repeat((n_es - k) as usize));
        out
    } else if 0 < n_es && n_es <= 21 {
        // A decimal point inside the digits.
        let (head, tail) = digits.split_at(n_es as usize);
        format!("{head}.{tail}")
    } else if -6 < n_es && n_es <= 0 {
        // `0.` followed by `-n_es` zeros, then the digits.
        format!("0.{}{}", "0".repeat((-n_es) as usize), digits)
    } else {
        let e = n_es - 1;
        let sign = if e >= 0 { '+' } else { '-' };
        let e_abs = e.abs();
        if k == 1 {
            format!("{digits}e{sign}{e_abs}")
        } else {
            let (head, tail) = digits.split_at(1);
            format!("{head}.{tail}e{sign}{e_abs}")
        }
    }
}

pub fn number_to_string_radix(n: f64, radix: u32) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n.is_infinite() {
        return if n.is_sign_positive() {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        };
    }
    if radix < 2 || radix > 36 {
        // Default to base 10
        return number_to_string(n);
    }
    if radix == 10 {
        return number_to_string(n);
    }
    let int_part = n.trunc() as i64;
    match int_part.checked_abs() {
        Some(abs) => {
            let sign = if n.is_sign_negative() { "-" } else { "" };
            let converted = radix_format(abs as u64, radix);
            let frac = n.fract().abs();
            if frac > 0.0 {
                format!("{sign}{converted}.{}", radix_format_frac(frac, radix, 8))
            } else {
                format!("{sign}{converted}")
            }
        }
        None => format!("{}", n),
    }
}

fn radix_format(mut n: u64, radix: u32) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let digits = "0123456789abcdefghijklmnopqrstuvwxyz".as_bytes();
    let mut result = Vec::new();
    while n > 0 {
        result.push(digits[(n % radix as u64) as usize]);
        n /= radix as u64;
    }
    result.reverse();
    String::from_utf8(result).unwrap_or_else(|_| "0".to_string())
}

fn radix_format_frac(mut frac: f64, radix: u32, max_digits: usize) -> String {
    let digits = "0123456789abcdefghijklmnopqrstuvwxyz".as_bytes();
    let mut result = Vec::new();
    for _ in 0..max_digits {
        frac *= radix as f64;
        let digit = frac.trunc() as usize;
        result.push(digits[digit.min(35)]);
        frac -= digit as f64;
        if frac.abs() < 1e-12 {
            break;
        }
    }
    String::from_utf8(result).unwrap_or_default()
}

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

pub fn can_be_held_weakly(value: &Value) -> bool {
    match value {
        Value::Object(_) | Value::Function(_) => true,
        Value::Symbol(sym) => !sym.registered,
        _ => false,
    }
}
