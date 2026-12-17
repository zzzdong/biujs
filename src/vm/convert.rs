//! 纯 JS 转换与函数元数据辅助（原在 builtins，下移到 vm 层以打断模块环）。

use crate::RuntimeError;
use crate::vm::ObjectKind;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::{ArrayObject, JSObject, OrdinaryObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

pub fn wrapper_prototype(heap: &Heap, name: &str) -> Option<Gc<Object>> {
    heap.realm().prototype(name)
}

pub fn to_object(heap: &mut Heap, value: &Value) -> Result<Value, RuntimeError> {
    match value {
        Value::Object(_) => Ok(value.clone()),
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
    let n = value.map(|v| v.to_number_primitive()).unwrap_or(f64::NAN);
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

/// ES `WhiteSpace` + `LineTerminator` (11.2 / 11.3).
///
/// This is *not* Rust's `char::is_whitespace`: U+0085 (NEL) is excluded and
/// U+FEFF (ZWNBSP) is included, and the Unicode `Space_Separator` category is
/// spelled out rather than taken from the host Unicode tables.
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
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
        _ => Ok(value.to_js_string_primitive()),
    }
}

/// `ToString` that preserves lone surrogates (B6).
pub fn to_string_throwing_wtf8(value: &Value) -> Result<crate::vm::wtf8::Wtf8Buf, RuntimeError> {
    match value {
        Value::Symbol(_) => Err(RuntimeError::TypeError(
            "Cannot convert a Symbol value to a string".to_string(),
        )),
        Value::String(text) => Ok((**text).clone()),
        other => Ok(crate::vm::wtf8::Wtf8Buf::from_str(
            &other.to_js_string_primitive(),
        )),
    }
}

pub fn to_number_throwing(value: &Value) -> Result<f64, RuntimeError> {
    match value {
        Value::Symbol(_) => Err(RuntimeError::TypeError(
            "Cannot convert a Symbol value to a number".to_string(),
        )),
        _ => Ok(value.to_number_primitive()),
    }
}

pub fn string_receiver(value: &Value) -> Result<String, RuntimeError> {
    require_object_coercible(value)?;
    to_string_throwing(value)
}

/// `ToString` without losing lone surrogates (B6). String builtins must use
/// this variant; `string_receiver` is kept for host/error paths.
pub fn string_receiver_wtf8(value: &Value) -> Result<crate::vm::wtf8::Wtf8Buf, RuntimeError> {
    require_object_coercible(value)?;
    match value {
        Value::String(text) => Ok((**text).clone()),
        Value::Symbol(_) => Err(RuntimeError::TypeError(
            "Cannot convert a Symbol value to a string".to_string(),
        )),
        _ => Ok(crate::vm::wtf8::Wtf8Buf::from_str(
            &value.to_js_string_primitive(),
        )),
    }
}

/// WTF-8 版本：`String.prototype.toString/valueOf` 的非对象接收者必须抛
/// TypeError，不能像普通 ToString 那样强制转换。
pub fn require_string_wtf8(value: &Value) -> Result<crate::vm::wtf8::Wtf8Buf, RuntimeError> {
    match value {
        Value::String(text) => Ok((**text).clone()),
        Value::Object(obj_ref) => {
            let borrowed = obj_ref.borrow();
            if let crate::vm::gc::Object::PrimitiveWrapper(wrapper) = &*borrowed
                && let Value::String(text) = wrapper.wrapped()
            {
                return Ok((**text).clone());
            }
            Err(RuntimeError::TypeError(
                "String.prototype.toString/valueOf called on an incompatible receiver".to_string(),
            ))
        }
        _ => Err(RuntimeError::TypeError(
            "String.prototype.toString/valueOf called on an incompatible receiver".to_string(),
        )),
    }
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

/// ES 7.1.20 `ToLength` 的数值分支：`ToNumber` 之后的结果转成长度。
pub fn to_length_from_number(n: f64) -> u64 {
    to_length_from(n)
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

/// 兼容旧调用点：合法字符串走码元转义。
pub fn quote_json_string(value: &str, out: &mut String) {
    quote_json_wtf8(&crate::vm::wtf8::Wtf8Buf::from_str(value), out);
}

/// ES2015 JSON 字符串转义：孤立代理按 `\udXXX` 输出（well-formed 是 ES2019）。
pub fn quote_json_wtf8(value: &crate::vm::wtf8::Wtf8Buf, out: &mut String) {
    out.push('"');
    for unit in value.units() {
        match unit {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0C => out.push_str("\\f"),
            0x0A => out.push_str("\\n"),
            0x0D => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x00..=0x1F | 0xD800..=0xDFFF => out.push_str(&format!("\\u{unit:04x}")),
            u => out.push(char::from_u32(u32::from(u)).unwrap_or('\u{FFFD}')),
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
    heap: &mut Heap,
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
        let proto = heap.realm().prototype("Object");
        let gc = heap.alloc(Object::Ordinary(desc_obj));
        if let Some(p) = proto {
            gc.borrow_mut().set_prototype(Some(p));
        }
        return Value::Object(gc);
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
    };
    Ok(Value::string(&format!("[object {class}]")))
}

pub fn can_be_held_weakly(value: &Value) -> bool {
    match value {
        Value::Object(_) => true,
        Value::Symbol(sym) => !sym.registered,
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ErrorType {
    Error,
    TypeError,
    ReferenceError,
    RangeError,
    SyntaxError,
    URIError,
    EvalError,
}

impl ErrorType {
    pub fn name(&self) -> &'static str {
        match self {
            ErrorType::Error => "Error",
            ErrorType::TypeError => "TypeError",
            ErrorType::ReferenceError => "ReferenceError",
            ErrorType::RangeError => "RangeError",
            ErrorType::SyntaxError => "SyntaxError",
            ErrorType::URIError => "URIError",
            ErrorType::EvalError => "EvalError",
        }
    }
}

// ── 精确十进制（B8）──────────────────────────────────────────
//
// f64 的二进制值 mantissa * 2^exp 总能写成精确的有限十进制：
// exp >= 0 时乘 2^exp，exp < 0 时乘 5^(-exp) 并把小数点左移 -exp 位。
// 乘数用 base-1e9 的小整数数组完成，不引 BigInt 依赖。

struct BigDec {
    limbs: Vec<u32>, // little-endian, base 1_000_000_000
}

impl BigDec {
    fn from_u64(mut v: u64) -> Self {
        let mut limbs = Vec::new();
        while v > 0 {
            limbs.push((v % 1_000_000_000) as u32);
            v /= 1_000_000_000;
        }
        if limbs.is_empty() {
            limbs.push(0);
        }
        Self { limbs }
    }

    fn mul_small(&mut self, m: u32) {
        let mut carry = 0u64;
        for limb in &mut self.limbs {
            let v = *limb as u64 * m as u64 + carry;
            *limb = (v % 1_000_000_000) as u32;
            carry = v / 1_000_000_000;
        }
        if carry > 0 {
            self.limbs.push(carry as u32);
        }
    }

    fn digits(&self) -> Vec<u8> {
        let mut out = String::new();
        for (i, limb) in self.limbs.iter().rev().enumerate() {
            if i == 0 {
                out.push_str(&limb.to_string());
            } else {
                out.push_str(&format!("{limb:09}"));
            }
        }
        out.bytes().map(|b| b - b'0').collect()
    }
}

/// 精确十进制：`(negative, coefficient digits, exponent)`，
/// 值为 `(-1)^negative * digits * 10^exponent`。
fn exact_decimal(n: f64) -> (bool, Vec<u8>, i32) {
    let negative = n.is_sign_negative();
    let bits = n.abs().to_bits();
    let exp_bits = ((bits >> 52) & 0x7FF) as i32;
    let frac = bits & 0x000F_FFFF_FFFF_FFFF;
    let (mantissa, exp2) = if exp_bits == 0 {
        (frac, -1074)
    } else {
        (frac | (1u64 << 52), exp_bits - 1023 - 52)
    };
    let mut big = BigDec::from_u64(mantissa);
    let mut exponent = 0i32;
    if exp2 >= 0 {
        for _ in 0..exp2 {
            big.mul_small(2);
        }
    } else {
        for _ in 0..(-exp2) {
            big.mul_small(5);
        }
        exponent = exp2;
    }
    let mut digits = big.digits();
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
        exponent += 1;
    }
    (negative, digits, exponent)
}

fn decimal_increment(q: &mut Vec<u8>) {
    for d in q.iter_mut().rev() {
        if *d < 9 {
            *d += 1;
            return;
        }
        *d = 0;
    }
    q.insert(0, 1);
}

/// `round(digits * 10^shift)`，half-up（两候选取较大 n）。
fn round_scaled(digits: &[u8], shift: i32) -> Vec<u8> {
    if shift >= 0 {
        let mut q = digits.to_vec();
        q.extend(std::iter::repeat_n(0, shift as usize));
        return q;
    }
    let k = (-shift) as usize;
    if k >= digits.len() {
        // 值 < 0.1（或恰为 0.5 当 k == len 且首位 >= 5）。
        if k == digits.len() && digits[0] >= 5 {
            vec![1]
        } else {
            vec![0]
        }
    } else {
        let split = digits.len() - k;
        let mut q = digits[..split].to_vec();
        if digits[split] >= 5 {
            decimal_increment(&mut q);
        }
        q
    }
}

/// ES 要求科学记数法用**最短往返表示**确定指数（"k is as small as possible"）。
fn shortest_exponent(n: f64) -> i32 {
    let s = format!("{:e}", n.abs());
    s.split_once('e')
        .and_then(|(_, e)| e.parse().ok())
        .unwrap_or(0)
}

fn digits_string(digits: &[u8]) -> String {
    digits.iter().map(|d| (b'0' + *d) as char).collect()
}

fn fixed_from_scaled(mut q: Vec<u8>, fraction_digits: usize) -> String {
    while q.len() > 1 && q[0] == 0 {
        q.remove(0);
    }
    if fraction_digits == 0 {
        return digits_string(&q);
    }
    if q.len() <= fraction_digits {
        format!("0.{}{}", "0".repeat(fraction_digits - q.len()), digits_string(&q))
    } else {
        let split = q.len() - fraction_digits;
        format!("{}.{}", digits_string(&q[..split]), digits_string(&q[split..]))
    }
}

pub fn number_to_fixed_ready(n: f64, digits: Option<i64>) -> Result<Value, RuntimeError> {
    let d = digits.unwrap_or(0);
    if !(0..=100).contains(&d) {
        return Err(RuntimeError::RangeError(
            "toFixed: fractionDigits out of range".to_string(),
        ));
    }
    if n.is_nan() {
        return Ok(Value::string("NaN"));
    }
    if n.is_infinite() {
        return Ok(Value::string(if n > 0.0 { "Infinity" } else { "-Infinity" }));
    }
    if n.abs() >= 1e21 {
        return Ok(Value::string(&number_to_string(n)));
    }
    if n == 0.0 {
        return Ok(Value::string(&fixed_from_scaled(vec![0], d as usize)));
    }
    let (negative, coeff, exponent) = exact_decimal(n);
    let scaled = round_scaled(&coeff, exponent + d as i32);
    let text = fixed_from_scaled(scaled, d as usize);
    Ok(Value::string(&if negative { format!("-{text}") } else { text }))
}

pub fn number_to_exponential_ready(n: f64, digits: Option<i64>) -> Result<Value, RuntimeError> {
    if n.is_nan() {
        return Ok(Value::string("NaN"));
    }
    if n.is_infinite() {
        return Ok(Value::string(if n > 0.0 { "Infinity" } else { "-Infinity" }));
    }
    if let Some(d) = digits
        && !(0..=100).contains(&d)
    {
        return Err(RuntimeError::RangeError(
            "toExponential: fractionDigits out of range".to_string(),
        ));
    }
    let Some(d) = digits else {
        let s = format!("{n:e}");
        return Ok(Value::string(&if let Some((m, e)) = s.split_once('e') {
            let exp = e.parse::<i64>().unwrap_or(0);
            format!("{m}e{}{}", if exp < 0 { "-" } else { "+" }, exp.abs())
        } else {
            s
        }));
    };
    if n == 0.0 {
        return Ok(Value::string(&if d == 0 {
            "0e+0".to_string()
        } else {
            format!("0.{}e+0", "0".repeat(d as usize))
        }));
    }
    let (negative, coeff, exponent) = exact_decimal(n);
    let exp10 = shortest_exponent(n) as i64;
    // mantissa = x / 10^exp10 ∈ [1,10)；q = round(mantissa * 10^d)。
    let mut scaled = round_scaled(&coeff, exponent + d as i32 - exp10 as i32);
    while scaled.len() < (d + 1) as usize {
        scaled.push(0);
    }
    let mantissa = if d == 0 {
        format!("{}", scaled[0])
    } else {
        format!("{}.{}", scaled[0], digits_string(&scaled[1..]))
    };
    let sign = if negative { "-" } else { "" };
    Ok(Value::string(&format!(
        "{sign}{mantissa}e{}{}",
        if exp10 < 0 { "-" } else { "+" },
        exp10.abs()
    )))
}

pub fn number_to_precision_ready(n: f64, prec: Option<i64>) -> Result<Value, RuntimeError> {
    if n.is_nan() {
        return Ok(Value::string("NaN"));
    }
    if n.is_infinite() {
        return Ok(Value::string(if n > 0.0 { "Infinity" } else { "-Infinity" }));
    }
    if let Some(p) = prec
        && !(1..=100).contains(&p)
    {
        return Err(RuntimeError::RangeError(
            "toPrecision: precision out of range".to_string(),
        ));
    }
    let Some(p) = prec else {
        return Ok(Value::string(&number_to_string(n)));
    };
    if n == 0.0 {
        return Ok(Value::string(&if p == 1 {
            "0".to_string()
        } else {
            format!("0.{}", "0".repeat((p - 1) as usize))
        }));
    }
    let (negative, coeff, exponent) = exact_decimal(n);
    let exp10 = shortest_exponent(n) as i64;
    let sign = if negative { "-" } else { "" };
    if exp10 < -6 || exp10 >= p {
        let v = number_to_exponential_ready(n, Some(p - 1))?;
        return Ok(v);
    }
    let fraction_digits = (p - 1 - exp10).max(0);
    let scaled = round_scaled(&coeff, exponent + fraction_digits as i32);
    let text = fixed_from_scaled(scaled, fraction_digits as usize);
    Ok(Value::string(&format!("{sign}{text}")))
}

#[cfg(test)]
mod exact_decimal_tests {
    use super::*;

    #[test]
    fn exact_decimal_is_exact() {
        let (neg, digits, exp) = exact_decimal(0.5);
        assert!(!neg);
        assert_eq!(digits_string(&digits), "5");
        assert_eq!(exp, -1);
        let (_, digits, exp) = exact_decimal(5e-324);
        assert_eq!(digits_string(&digits).len(), 751);
        assert_eq!(exp, -1074);
    }

    #[test]
    fn fixed_half_up_and_exact_rounding() {
        assert_eq!(number_to_fixed_ready(0.5, Some(0)).unwrap(), Value::string("1"));
        assert_eq!(number_to_fixed_ready(2.5, Some(0)).unwrap(), Value::string("3"));
        assert_eq!(number_to_fixed_ready(1.005, Some(2)).unwrap(), Value::string("1.00"));
        assert_eq!(number_to_fixed_ready(1e21, Some(0)).unwrap(), Value::string("1e+21"));
        assert_eq!(number_to_fixed_ready(-0.0, Some(2)).unwrap(), Value::string("0.00"));
        assert_eq!(number_to_fixed_ready(5e-324, Some(100)).unwrap(), Value::string(&format!("0.{}", "0".repeat(100))));
    }

    #[test]
    fn exponential_and_precision() {
        let s = number_to_exponential_ready(1.23456, Some(17)).unwrap();
        assert_eq!(s, Value::string("1.23456000000000010e+0"));
        assert_eq!(number_to_precision_ready(123.456, Some(2)).unwrap(), Value::string("1.2e+2"));
        assert_eq!(number_to_precision_ready(0.0000123456, Some(3)).unwrap(), Value::string("0.0000123"));
    }

    #[test]
    fn out_of_range_is_range_error() {
        assert!(number_to_fixed_ready(1.0, Some(101)).is_err());
        assert!(number_to_exponential_ready(1.0, Some(101)).is_err());
        assert!(number_to_precision_ready(1.0, Some(0)).is_err());
    }
}

pub fn error_message_descriptor(value: Value) -> crate::vm::property::PropertyDescriptor {
    crate::vm::property::PropertyDescriptor {
        value,
        writable: true,
        enumerable: false,
        configurable: true,
        getter: None,
        setter: None,
    }
}

pub fn array_constructor(heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    if args.len() == 1 {
        if let Value::Number(n) = args[0] {
            // ES `Array(len)`: `intLen = ToUint32(len)` and `len` must equal it.
            // This rejects NaN, ±Infinity, negatives, non-integers and anything
            // >= 2**32 (previously `new Array(2**32)` tried to allocate 96 GB).
            let int_len = to_uint32(n);
            if n != int_len as f64 {
                return Err(RuntimeError::RangeError("Invalid array length".to_string()));
            }
            let len = int_len as usize;
            // `new Array(n)` is `n` **holes**, not `n` `undefined` elements:
            // `0 in new Array(3)` is false and `Object.keys` is empty. Only the
            // length moves, so the `MAX_MATERIALIZED_LEN` guard is no longer
            // needed on this path — nothing is allocated.
            let arr = ArrayObject::with_length(len);
            return Ok(Value::Object(heap.alloc(Object::Array(arr))));
        }
    }
    let mut arr = ArrayObject::new();
    for arg in args {
        arr.push(arg.clone())?;
    }
    Ok(Value::Object(heap.alloc(Object::Array(arr))))
}

pub fn boolean_constructor(args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        Ok(Value::Bool(false))
    } else {
        Ok(Value::Bool(args[0].to_boolean()))
    }
}

pub fn error_constructor(heap: &mut Heap, error_type: ErrorType, args: &[Value]) -> Result<Value, RuntimeError> {
    // `new Error()` has no own `message`; `new Error(undefined)` neither. The
    // VM installs the constructor's `prototype` afterwards.
    let message = match args.first() {
        None | Some(Value::Undefined) => None,
        Some(v) => Some(v.to_js_string_primitive()),
    };

    // `Error(...)` called *without* `new` must still produce an object whose
    // `[[Prototype]]` is the matching error prototype (ES 20.5.1.1 step 3).
    let mut obj = OrdinaryObject::with_class_name("Error");
    if let Some(proto) = wrapper_prototype(heap, error_type.name()) {
        obj.set_prototype(Some(proto));
    }
    if let Some(msg) = message {
        obj.define_property(heap, PropertyKey::well_known("message").expect("well-known name"),
            error_message_descriptor(Value::string(&msg)),
        )
        .ok();
    }
    // `new Error(message, { cause })` installs an own, non-enumerable `cause`
    // (ES 20.5.1.1 step 3).
    if let Some(cause) = options_cause(args.get(1)) {
        obj.define_property(heap, PropertyKey::well_known("cause").expect("well-known name"), cause)
        .ok();
    }

    Ok(Value::Object(heap.alloc(Object::Ordinary(obj))))
}

pub fn function_constructor(_heap: &mut Heap, _args: &[Value]) -> Result<Value, RuntimeError> {
    Err(RuntimeError::TypeError(
        "Function constructor is not supported (eval-like features are disabled)".to_string(),
    ))
}

pub fn number_constructor(args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        Ok(Value::Number(0.0))
    } else {
        Ok(Value::Number(args[0].to_number_primitive()))
    }
}

pub fn object_constructor(heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    match args.first() {
        // `Object()` / `Object(null)` / `Object(undefined)`: an empty ordinary
        // object. The prototype comes from the wrapper registry (a plain
        // `Object()` call reaches this builtin without the VM's `New` prologue,
        // which would otherwise leave the object prototype-less).
        None => {
            let proto = wrapper_prototype(heap, "Object");
            let mut obj = crate::vm::object::OrdinaryObject::new();
            obj.set_prototype(proto);
            Ok(Value::Object(heap.alloc(Object::Ordinary(obj))))
        }
        Some(v) if matches!(v, Value::Undefined | Value::Null) => {
            let proto = wrapper_prototype(heap, "Object");
            let mut obj = crate::vm::object::OrdinaryObject::new();
            obj.set_prototype(proto);
            Ok(Value::Object(heap.alloc(Object::Ordinary(obj))))
        }
        // `Object(value)`: ToObject — primitives are boxed in wrapper objects.
        Some(v) => to_object(heap, v),
    }
}

pub fn string_constructor(args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        Ok(Value::string(""))
    } else {
        // `new String(Symbol())` must throw TypeError: ToString(Symbol) is an
        // abrupt completion. (The call form `String(Symbol())` is handled by
        // SpecialOp::StringCtor separately and returns the descriptive string.)
        let s = to_string_throwing(&args[0])?;
        if s.len() > 1024 * 1024 * 256 {
            return Err(RuntimeError::RangeError("String too long".to_string()));
        }
        Ok(Value::string(&s))
    }
}

pub fn options_cause(options: Option<&Value>) -> Option<crate::vm::property::PropertyDescriptor> {
    let Value::Object(obj_ref) = options? else {
        return None;
    };
    obj_ref
        .borrow()
        .property_get(&PropertyKey::well_known("cause").expect("well-known name"))
        .map(|d| error_message_descriptor(d.value))
}
