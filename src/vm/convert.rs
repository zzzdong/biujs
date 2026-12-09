//! 纯 JS 转换与函数元数据辅助（原在 builtins，下移到 vm 层以打断模块环）。

use crate::RuntimeError;
use crate::vm::ObjectKind;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::property::PropertyDescriptor;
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
