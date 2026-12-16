use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::wtf8::Wtf8Buf;

/// Symbol internal data
#[derive(Debug, Clone)]
pub struct SymbolData {
    pub description: Option<String>,
    pub id: u64,
    /// True for `Symbol.for(name)` values, which live in the global registry.
    ///
    /// `CanBeHeldWeakly` (ES 24.2.1) accepts objects and *non-registered*
    /// symbols only, so the weak collections have to be able to tell them
    /// apart.
    pub registered: bool,
}

impl SymbolData {
    pub fn new(description: Option<String>, id: u64) -> Self {
        Self {
            description,
            id,
            registered: false,
        }
    }

    /// A symbol created by `Symbol.for` (registered in the global registry).
    pub fn new_registered(description: Option<String>, id: u64) -> Self {
        Self {
            description,
            id,
            registered: true,
        }
    }
}

/// JavaScript Value type.
///
/// Represents all JS values. Objects (including arrays, functions, etc.)
/// use reference semantics via `Gc<Object>`.
/// Numbers use unified f64 as per ECMAScript specification.
#[derive(Debug)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(Rc<Wtf8Buf>),
    Symbol(Rc<SymbolData>),
    /// All object types (ordinary, array, function, builtins, etc.)
    Object(Gc<Object>),
}

/// Bytecode function id behind a boxed `FunctionObject`, if it is one.
// Manual PartialEq — `Object` compares by slot identity
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Undefined, Value::Undefined) => true,
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => {
                if a.is_nan() || b.is_nan() {
                    false
                } else {
                    a == b
                }
            }
            (Value::String(a), Value::String(b)) => Rc::ptr_eq(a, b) || a == b,
            (Value::Symbol(a), Value::Symbol(b)) => a.id == b.id,
            (Value::Object(a), Value::Object(b)) => Gc::ptr_eq(a, b),
            _ => false,
        }
    }
}

// Manual Clone — the Object variant is a Copy handle, so a clone just copies it
impl Clone for Value {
    fn clone(&self) -> Self {
        match self {
            Value::Object(obj) => Value::Object(*obj),
            Value::Symbol(sym) => Value::Symbol(Rc::clone(sym)),
            Value::String(s) => Value::String(Rc::clone(s)),
            other => other.clone_enum(),
        }
    }
}

impl Value {
    // Helper for clones that are simple enum copies
    fn clone_enum(&self) -> Self {
        match self {
            Value::Undefined => Value::Undefined,
            Value::Null => Value::Null,
            Value::Bool(b) => Value::Bool(*b),
            Value::Number(n) => Value::Number(*n),
            _ => unreachable!(),
        }
    }

    pub fn undefined() -> Self {
        Value::Undefined
    }

    /// Convenience: create a string Value
    pub fn string(s: &str) -> Self {
        Value::String(Rc::new(Wtf8Buf::from_str(s)))
    }

    /// Create a string Value from UTF-16 code units (lone surrogates preserved).
    pub fn string_from_units(units: &[u16]) -> Self {
        Value::String(Rc::new(Wtf8Buf::from_units(units)))
    }

    /// Create a string Value from an existing WTF-8 buffer without going
    /// through a lossy UTF-8 conversion.
    pub fn string_from_wtf8(text: Wtf8Buf) -> Self {
        Value::String(Rc::new(text))
    }

    /// Convenience: create a number Value from i32
    pub fn int(n: i32) -> Self {
        Value::Number(n as f64)
    }

    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }

    /// Whether this value is a primitive (not an object/function).
    pub fn is_primitive(&self) -> bool {
        !self.is_object()
    }

    /// Whether this value is a string primitive.
    pub fn is_string(&self) -> bool {
        matches!(self, Value::String(_))
    }

    /// Whether this value is callable (a bytecode function reference, a user
    /// function object, or a native built-in).
    pub fn is_callable(&self) -> bool {
        use crate::vm::property::ObjectKind;
        match self {
            Value::Object(obj) => {
                let kind = obj.borrow().kind();
                if kind == ObjectKind::Proxy {
                    // A proxy is callable exactly when its target is
                    // (ES 10.5.12) — `typeof new Proxy(f, {})` is "function".
                    return match &*obj.borrow() {
                        Object::Proxy(proxy) => proxy.target.is_callable(),
                        _ => false,
                    };
                }
                matches!(kind, ObjectKind::Function | ObjectKind::NativeFunction)
            }
            _ => false,
        }
    }

    /// Whether this value is a *user-defined* (bytecode) callable, as opposed to a
    /// native builtin. Used to decide whether coercion can re-entrantly call it.
    pub fn is_user_function(&self) -> bool {
        match self {
            Value::Object(obj) => {
                // Native functions live under `ObjectKind::NativeFunction`; user
                // functions are `ObjectKind::Function`.
                obj.borrow().kind() == crate::vm::property::ObjectKind::Function
            }
            _ => false,
        }
    }

    /// Unwrap the object handle, if this is an Object variant
    pub fn as_object(&self) -> Option<Gc<Object>> {
        match self {
            Value::Object(obj) => Some(*obj),
            _ => None,
        }
    }

    /// Convert to a JS string key for property access
    pub fn to_property_key(&self) -> String {
        match self {
            Value::String(s) => s.to_string_lossy().into_owned(),
            Value::Symbol(_) => format!("Symbol({self})"),
            other => other.to_string(),
        }
    }

    /// JS typeof operator
    pub fn type_of(&self) -> &'static str {
        match self {
            Value::Undefined => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Symbol(_) => "symbol",
            Value::Object(obj) => obj.borrow().type_of(),
        }
    }

    /// Convert to boolean (ToBoolean abstract operation)
    pub fn to_boolean(&self) -> bool {
        match self {
            Value::Undefined => false,
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::String(s) => !s.is_empty(),
            Value::Symbol(_) => true,
            Value::Object(_) => true,
        }
    }

    /// 只把**原语**转成数字（ES 7.1.3 的原语分支）。
    ///
    /// B1 契约：调用者必须保证值已是原语（或刚走完 `ToPrimitive`）。需要执行
    /// 用户代码（`valueOf` / `toString` / `@@toPrimitive`）的对象必须改走
    /// [`crate::vm::runtime_ops::RuntimeOps::to_number`]。debug 档对对象直接
    /// panic；release 保留旧的对象降级行为，不让引擎 abort。
    pub(crate) fn to_number_primitive(&self) -> f64 {
        debug_assert!(
            self.is_primitive(),
            "to_number_primitive called on {self:?}; use RuntimeOps::to_number"
        );
        match self {
            Value::Undefined => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(b) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            Value::Number(n) => *n,
            Value::String(s) => s
                .as_str()
                .map_or(f64::NAN, |t| string_numeric_literal(t.trim())),
            Value::Symbol(_) => f64::NAN,
            Value::Object(obj) => {
                // Primitive wrappers convert back to the wrapped primitive;
                // ordinary objects have no primitive form and stay NaN.
                let prim = obj.borrow().to_primitive("number").unwrap_or(Value::Undefined);
                if matches!(prim, Value::Object(_)) {
                    f64::NAN
                } else {
                    prim.to_number_primitive()
                }
            }
        }
    }

    /// 只把**原语**转成字符串（ES 7.1.12 的原语分支）。
    ///
    /// B1 契约同 [`Self::to_number_primitive`]：对象必须走
    /// [`crate::vm::runtime_ops::RuntimeOps::to_string`]，否则会拿到
    /// `"[object Object]"` 而不是用户 `toString` 的结果。Symbol 在此仍返回
    /// 描述串——调用方（RuntimeOps）负责在需要时抛 TypeError。
    pub(crate) fn to_js_string_primitive(&self) -> String {
        debug_assert!(
            self.is_primitive(),
            "to_js_string_primitive called on {self:?}; use RuntimeOps::to_string"
        );
        match self {
            Value::Undefined => "undefined".to_string(),
            Value::Null => "null".to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => format_number(*n),
            Value::String(s) => s.to_string_lossy().into_owned(),
            Value::Symbol(sym) => match &sym.description {
                Some(desc) => format!("Symbol({desc})"),
                None => "Symbol()".to_string(),
            },
            Value::Object(obj) => {
                let kind = obj.borrow().kind();
                if kind == crate::vm::property::ObjectKind::Array {
                    // Arrays stringify their elements, so a self-referencing or
                    // deeply nested array would recurse until the *host* stack
                    // overflows (an abort, not a catchable error). Bound it.
                    if let Object::Array(arr) = &*obj.borrow() {
                        // `arguments` borrows the ArrayObject representation
                        // but is *not* an Array: ToString(arguments) reaches
                        // Object.prototype.toString and produces
                        // "[object Arguments]", not a comma-joined list.
                        if arr.is_arguments() {
                            return "[object Arguments]".to_string();
                        }
                        if enter_to_string().is_ok() {
                            let result = arr.join_elements();
                            leave_to_string();
                            result
                        } else {
                            // Cyclic / pathologically nested: stop expanding.
                            String::new()
                        }
                    } else {
                        "[object Array]".to_string()
                    }
                } else {
                    // Primitive wrappers (`Object(42)`, ToObject boxing) convert
                    // back to the wrapped primitive.
                    if let Ok(prim) = obj.borrow().to_primitive("string") {
                        if !matches!(prim, Value::Object(_)) {
                            return prim.to_js_string_primitive();
                        }
                    }
                    format!("[object {}]", obj.borrow().class_name())
                }
            }
        }
    }

    /// ToPrimitive abstract operation (ES6 7.1.1).
    ///
    /// Converts a Value to a primitive. For non-objects, returns self.
    /// For objects, delegates to `JSObject::to_primitive`; falls back
    /// to `to_js_string()` if the object-level conversion is unavailable.
    ///
    /// The `hint` parameter is `"default"`, `"number"`, or `"string"`.
    pub fn to_primitive(&self, hint: &str) -> Value {
        match self {
            Value::Object(obj_ref) => {
                let result = obj_ref.borrow().to_primitive(hint);
                match result {
                    Ok(v) => v,
                    // Fallback: use string representation as primitive
                    Err(_) => Value::string(&self.to_js_string_primitive()),
                }
            }
            other => other.clone(),
        }
    }

    /// Object identity: true only when both values are the *same* object.
    ///
    /// Used where `SameValue` on objects is meant (comparing a `new.target`
    /// with the constructor being run), without the coercion `===` implies.
    pub fn strict_eq_obj(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Object(a), Value::Object(b)) => Gc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// JS strict equality (===)
    pub fn strict_eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Undefined, Value::Undefined) => true,
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => {
                if a.is_nan() || b.is_nan() {
                    false
                } else {
                    a == b
                }
            }
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Symbol(a), Value::Symbol(b)) => a.id == b.id,
            (Value::Object(a), Value::Object(b)) => Gc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// JS abstract equality (==)
    pub fn abstract_eq(&self, other: &Value) -> bool {
        match (self, other) {
            // Same type: use strict equality
            (Value::Undefined, Value::Undefined) => true,
            (Value::Null, Value::Null) => true,
            (Value::Bool(_), Value::Bool(_)) => self.strict_eq(other),
            (Value::Number(_), Value::Number(_)) => self.strict_eq(other),
            (Value::String(_), Value::String(_)) => self.strict_eq(other),
            // Symbol == Symbol：同类型按 Strict Equality 比较身份；缺这一支会
            // 落到兜底 false，连 `sym == sym` 都为假。
            (Value::Symbol(_), Value::Symbol(_)) => self.strict_eq(other),

            // null == undefined
            (Value::Null, Value::Undefined) | (Value::Undefined, Value::Null) => true,

            // Number == String: convert string to number
            (Value::Number(_), Value::String(_)) => {
                let other_num = other.to_number_primitive();
                self.strict_eq(&Value::Number(other_num))
            }
            (Value::String(_), Value::Number(_)) => {
                let self_num = self.to_number_primitive();
                Value::Number(self_num).strict_eq(other)
            }

            // Bool == anything: convert bool to number first
            (Value::Bool(_), _) => {
                let self_num = Value::Number(self.to_number_primitive());
                self_num.abstract_eq(other)
            }
            (_, Value::Bool(_)) => {
                let other_num = Value::Number(other.to_number_primitive());
                self.abstract_eq(&other_num)
            }

            // Object == Primitive: convert object to primitive (ToPrimitive with hint "default")
            (Value::Object(_), _) => {
                let prim = self.to_primitive("default");
                prim.abstract_eq(other)
            }
            (_, Value::Object(_)) => {
                let prim = other.to_primitive("default");
                self.abstract_eq(&prim)
            }

            _ => false,
        }
    }

    /// Check if value is an object type (for typeof "object" null handling)
    pub fn is_object_type(&self) -> bool {
        matches!(self, Value::Object(_) | Value::Null)
    }
}

// ─────────────────────────────────────────────────────────
// Recursion guard for element-wise stringification
// ─────────────────────────────────────────────────────────

/// Maximum nesting depth `ToString` will follow through arrays.
///
/// `[a]` where `a` contains the array again has no finite expansion; without a
/// bound it exhausts the native stack (which aborts the process rather than
/// raising a catchable error).
const MAX_TO_STRING_DEPTH: usize = 32;

thread_local! {
    static TO_STRING_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Returns `Err(())` when the depth limit is reached.
fn enter_to_string() -> Result<(), ()> {
    TO_STRING_DEPTH.with(|depth| {
        let current = depth.get();
        if current >= MAX_TO_STRING_DEPTH {
            return Err(());
        }
        depth.set(current + 1);
        Ok(())
    })
}

fn leave_to_string() {
    TO_STRING_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
}

// ─────────────────────────────────────────────────────────
// Number conversion / formatting helpers
// ─────────────────────────────────────────────────────────

/// ES `StringNumericLiteral` (7.1.4.1) → number.
///
/// Rust's `f64::from_str` rejects the `0x` / `0o` / `0b` radix prefixes and the
/// non-finite names, all of which the grammar accepts (`Number("0x10")` is 16,
/// `Number("Infinity")` is `+∞`). `text` must already be trimmed; an empty
/// string is 0.
/// ES `ToNumber(String)` —— `StringNumericLiteral` 的完整语义
/// （十进制 / 十六进制 / 八进制 / 二进制字面量、`Infinity`、空串 → 0）。
///
/// Rust 的 `f64::from_str` 与它有三处不一致（接受 `inf` / `nan`、不认
/// `0x` 前缀、接受 `5.`），所以字符串→数字只有这一处实现。
pub(crate) fn string_numeric_literal(text: &str) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    let (sign, digits, signed) = match text.strip_prefix('-') {
        Some(rest) => (-1.0, rest, true),
        None => match text.strip_prefix('+') {
            Some(rest) => (1.0, rest, true),
            None => (1.0, text, false),
        },
    };
    // ES ToNumber(string)：只有 "Infinity" 这个大小写形式；Rust 的 parse
    // 接受 "inf"/"INFINITY"，这里必须挡掉。
    if digits == "Infinity" {
        return sign * f64::INFINITY;
    }
    let radix = match digits.as_bytes() {
        [b'0', b'x' | b'X', ..] => Some(16),
        [b'0', b'o' | b'O', ..] => Some(8),
        [b'0', b'b' | b'B', ..] => Some(2),
        _ => None,
    };
    // StringNumericLiteral 的 Hex/Octal/Binary 分支没有符号前缀。
    if radix.is_some() && signed {
        return f64::NAN;
    }
    if let Some(radix) = radix {
        let body = &digits[2..];
        if body.is_empty() {
            return f64::NAN;
        }
        // Accumulate in f64: a radix literal may exceed u64 (and even f64's
        // exact integer range, which is fine — the value is approximate).
        let mut acc = 0.0f64;
        for c in body.chars() {
            match c.to_digit(radix) {
                Some(d) => acc = acc * radix as f64 + d as f64,
                None => return f64::NAN,
            }
        }
        return sign * acc;
    }
    // Rust 还接受 "inf" / "infinity" 等拼写，JS 的 StringNumericLiteral 不接受。
    if digits.eq_ignore_ascii_case("infinity") || digits.eq_ignore_ascii_case("inf") {
        return f64::NAN;
    }
    sign * digits.parse::<f64>().unwrap_or(f64::NAN)
}

fn format_number(n: f64) -> String {
    // One implementation of `Number::toString` for the whole engine.
    crate::vm::convert::number_to_string(n)
}

// ─────────────────────────────────────────────────────────
// Operator implementations
// ─────────────────────────────────────────────────────────

impl std::ops::Add for Value {
    type Output = Value;

    fn add(self, rhs: Value) -> Value {
        match (&self, &rhs) {
            (Value::String(a), _) => {
                let b = rhs.to_js_string_primitive();
                let mut units: Vec<u16> = a.units().collect();
                units.extend(b.encode_utf16());
                Value::string_from_units(&units)
            }
            (_, Value::String(b)) => {
                let a = self.to_js_string_primitive();
                let mut units: Vec<u16> = a.encode_utf16().collect();
                units.extend(b.units());
                Value::string_from_units(&units)
            }
            _ => Value::Number(self.to_number_primitive() + rhs.to_number_primitive()),
        }
    }
}

impl std::ops::Sub for Value {
    type Output = Value;

    fn sub(self, rhs: Value) -> Value {
        Value::Number(self.to_number_primitive() - rhs.to_number_primitive())
    }
}

impl std::ops::Mul for Value {
    type Output = Value;

    fn mul(self, rhs: Value) -> Value {
        Value::Number(self.to_number_primitive() * rhs.to_number_primitive())
    }
}

impl std::ops::Div for Value {
    type Output = Value;

    fn div(self, rhs: Value) -> Value {
        Value::Number(self.to_number_primitive() / rhs.to_number_primitive())
    }
}

impl std::ops::Rem for Value {
    type Output = Value;

    fn rem(self, rhs: Value) -> Value {
        Value::Number(self.to_number_primitive() % rhs.to_number_primitive())
    }
}

impl std::ops::Neg for Value {
    type Output = Value;

    fn neg(self) -> Value {
        Value::Number(-self.to_number_primitive())
    }
}

// ─────────────────────────────────────────────────────────
// Display + Debug
// ─────────────────────────────────────────────────────────

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Undefined => write!(f, "undefined"),
            Value::Null => write!(f, "null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Number(n) => write!(f, "{}", format_number(*n)),
            Value::String(s) => write!(f, "{}", s.to_string_lossy()),
            Value::Symbol(sym) => match &sym.description {
                Some(desc) => write!(f, "Symbol({desc})"),
                None => write!(f, "Symbol()"),
            },
            Value::Object(_) => write!(f, "[object Object]"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ──────────────────────── type_of ────────────────────────

    #[test]
    fn test_typeof_undefined() {
        assert_eq!(Value::Undefined.type_of(), "undefined");
    }

    #[test]
    fn test_typeof_null() {
        assert_eq!(Value::Null.type_of(), "object");
    }

    #[test]
    fn test_typeof_boolean() {
        assert_eq!(Value::Bool(true).type_of(), "boolean");
        assert_eq!(Value::Bool(false).type_of(), "boolean");
    }

    #[test]
    fn test_typeof_number() {
        assert_eq!(Value::Number(0.0).type_of(), "number");
        assert_eq!(Value::Number(42.0).type_of(), "number");
        assert_eq!(Value::Number(f64::NAN).type_of(), "number");
    }

    #[test]
    fn test_typeof_string() {
        assert_eq!(Value::String(Rc::new(Wtf8Buf::from_str(""))).type_of(), "string");
        assert_eq!(
            Value::String(Rc::new(Wtf8Buf::from_str("hello"))).type_of(),
            "string"
        );
    }

    #[test]
    fn test_typeof_symbol() {
        assert_eq!(
            Value::Symbol(Rc::new(SymbolData::new(Some("test".to_string()), 1))).type_of(),
            "symbol"
        );
    }

    #[test]
    fn test_typeof_function() {
    }

    // ──────────────────────── to_boolean ────────────────────────

    #[test]
    fn test_to_boolean_falsy() {
        assert!(!Value::Undefined.to_boolean());
        assert!(!Value::Null.to_boolean());
        assert!(!Value::Bool(false).to_boolean());
        assert!(!Value::Number(0.0).to_boolean());
        assert!(!Value::Number(-0.0).to_boolean());
        assert!(!Value::Number(f64::NAN).to_boolean());
        assert!(!Value::String(Rc::new(Wtf8Buf::from_str(""))).to_boolean());
    }

    #[test]
    fn test_to_boolean_truthy() {
        assert!(Value::Bool(true).to_boolean());
        assert!(Value::Number(1.0).to_boolean());
        assert!(Value::Number(-1.0).to_boolean());
        assert!(Value::Number(f64::INFINITY).to_boolean());
        assert!(Value::String(Rc::new(Wtf8Buf::from_str("hello"))).to_boolean());
        assert!(Value::String(Rc::new(Wtf8Buf::from_str("0"))).to_boolean());
        assert!(Value::String(Rc::new(Wtf8Buf::from_str("false"))).to_boolean());
        assert!(Value::Symbol(Rc::new(SymbolData::new(None, 1))).to_boolean());
    }

    // ──────────────────────── to_number ────────────────────────

    #[test]
    fn test_to_number_undefined() {
        assert!(Value::Undefined.to_number_primitive().is_nan());
    }

    #[test]
    fn test_to_number_null() {
        assert_eq!(Value::Null.to_number_primitive(), 0.0);
    }

    #[test]
    fn test_to_number_boolean() {
        assert_eq!(Value::Bool(true).to_number_primitive(), 1.0);
        assert_eq!(Value::Bool(false).to_number_primitive(), 0.0);
    }

    #[test]
    fn test_to_number_number() {
        assert_eq!(Value::Number(42.0).to_number_primitive(), 42.0);
        assert_eq!(Value::Number(-3.14).to_number_primitive(), -3.14);
    }

    #[test]
    fn test_to_number_string() {
        assert_eq!(Value::String(Rc::new(Wtf8Buf::from_str("42"))).to_number_primitive(), 42.0);
        assert_eq!(Value::String(Rc::new(Wtf8Buf::from_str("3.14"))).to_number_primitive(), 3.14);
        assert!(
            Value::String(Rc::new(Wtf8Buf::from_str("hello")))
                .to_number_primitive()
                .is_nan()
        );
    }

    #[test]
    fn test_to_number_symbol() {
        assert!(
            Value::Symbol(Rc::new(SymbolData::new(None, 1)))
                .to_number_primitive()
                .is_nan()
        );
    }

    #[test]
    fn test_to_number_empty_string() {
        assert_eq!(Value::string("").to_number_primitive(), 0.0);
        assert_eq!(Value::string("   ").to_number_primitive(), 0.0);
        assert_eq!(Value::string("\t\n").to_number_primitive(), 0.0);
    }

    // ──────────────────────── to_primitive ────────────────────────

    #[test]
    fn test_to_primitive_non_object() {
        // Non-object values return themselves
        assert!(matches!(
            Value::Undefined.to_primitive("default"),
            Value::Undefined
        ));
        assert!(matches!(Value::Null.to_primitive("default"), Value::Null));
        assert!(matches!(
            Value::Bool(true).to_primitive("default"),
            Value::Bool(true)
        ));
        assert!(matches!(
            Value::Number(42.0).to_primitive("default"),
            Value::Number(42.0)
        ));
        assert!(matches!(
            Value::string("hello").to_primitive("default"),
            Value::String(_)
        ));
    }

    #[test]
    fn test_to_primitive_array() {
        use crate::vm::object::new_array_object_from_vec;
        let mut heap = crate::vm::gc::Heap::new();
        let arr = new_array_object_from_vec(&mut heap, vec![
            Value::Number(1.0),
            Value::Number(2.0),
            Value::Number(3.0),
        ]);
        let prim = arr.to_primitive("default");
        assert_eq!(prim.to_js_string_primitive(), "1,2,3");
    }

    #[test]
    fn test_to_primitive_empty_array() {
        use crate::vm::object::new_array_object;
        let mut heap = crate::vm::gc::Heap::new();
        let arr = new_array_object(&mut heap);
        let prim = arr.to_primitive("default");
        assert_eq!(prim.to_js_string_primitive(), "");
    }

    #[test]
    fn test_to_primitive_array_mixed() {
        use crate::vm::object::new_array_object_from_vec;
        let mut heap = crate::vm::gc::Heap::new();
        let arr = new_array_object_from_vec(&mut heap, vec![
            Value::Number(1.0),
            Value::string("hello"),
            Value::Bool(true),
        ]);
        let prim = arr.to_primitive("default");
        assert_eq!(prim.to_js_string_primitive(), "1,hello,true");
    }

    // ──────────────────────── abstract_eq ────────────────────────

    #[test]
    fn test_abstract_eq_object_vs_number() {
        use crate::vm::object::new_array_object_from_vec;
        let mut heap = crate::vm::gc::Heap::new();

        // [1] == 1
        let arr = new_array_object_from_vec(&mut heap, vec![Value::Number(1.0)]);
        assert!(arr.abstract_eq(&Value::Number(1.0)));

        // [1,2] == 1 → ToPrimitive("1,2") → Number("1,2") = NaN → false
        let arr2 = new_array_object_from_vec(&mut heap, vec![Value::Number(1.0), Value::Number(2.0)]);
        assert!(!arr2.abstract_eq(&Value::Number(1.0)));
    }

    #[test]
    fn test_abstract_eq_object_vs_string() {
        use crate::vm::object::new_array_object_from_vec;
        let mut heap = crate::vm::gc::Heap::new();

        // [1,2,3] == "1,2,3"
        let arr = new_array_object_from_vec(&mut heap, vec![
            Value::Number(1.0),
            Value::Number(2.0),
            Value::Number(3.0),
        ]);
        assert!(arr.abstract_eq(&Value::string("1,2,3")));

        // [] == ""
        let empty = crate::vm::object::new_array_object(&mut heap);
        assert!(empty.abstract_eq(&Value::string("")));
    }

    // ──────────────────────── to_js_string ────────────────────────

    #[test]
    fn test_to_string_primitives() {
        assert_eq!(Value::Undefined.to_js_string_primitive(), "undefined");
        assert_eq!(Value::Null.to_js_string_primitive(), "null");
        assert_eq!(Value::Bool(true).to_js_string_primitive(), "true");
        assert_eq!(Value::Bool(false).to_js_string_primitive(), "false");
    }

    #[test]
    fn test_to_string_numbers() {
        assert_eq!(Value::Number(0.0).to_js_string_primitive(), "0");
        assert_eq!(Value::Number(42.0).to_js_string_primitive(), "42");
        assert_eq!(Value::Number(-5.0).to_js_string_primitive(), "-5");
        assert_eq!(Value::Number(3.14).to_js_string_primitive(), "3.14");
        assert_eq!(Value::Number(f64::NAN).to_js_string_primitive(), "NaN");
        assert_eq!(Value::Number(f64::INFINITY).to_js_string_primitive(), "Infinity");
        assert_eq!(Value::Number(f64::NEG_INFINITY).to_js_string_primitive(), "-Infinity");
    }

    // ──────────────────────── strict_eq ────────────────────────

    #[test]
    fn test_strict_eq_undefined() {
        assert!(Value::Undefined.strict_eq(&Value::Undefined));
        assert!(!Value::Undefined.strict_eq(&Value::Null));
    }

    #[test]
    fn test_strict_eq_null() {
        assert!(Value::Null.strict_eq(&Value::Null));
        assert!(!Value::Null.strict_eq(&Value::Undefined));
    }

    #[test]
    fn test_strict_eq_boolean() {
        assert!(Value::Bool(true).strict_eq(&Value::Bool(true)));
        assert!(!Value::Bool(true).strict_eq(&Value::Bool(false)));
    }

    #[test]
    fn test_strict_eq_number() {
        assert!(Value::Number(42.0).strict_eq(&Value::Number(42.0)));
        assert!(!Value::Number(42.0).strict_eq(&Value::Number(43.0)));
        assert!(!Value::Number(f64::NAN).strict_eq(&Value::Number(f64::NAN)));
        assert!(Value::Number(0.0).strict_eq(&Value::Number(-0.0)));
    }

    #[test]
    fn test_strict_eq_string() {
        assert!(
            Value::String(Rc::new(Wtf8Buf::from_str("hello")))
                .strict_eq(&Value::String(Rc::new(Wtf8Buf::from_str("hello"))))
        );
        assert!(
            !Value::String(Rc::new(Wtf8Buf::from_str("hello")))
                .strict_eq(&Value::String(Rc::new(Wtf8Buf::from_str("world"))))
        );
    }

    #[test]
    fn test_strict_eq_type_mismatch() {
        assert!(!Value::String(Rc::new(Wtf8Buf::from_str("42"))).strict_eq(&Value::Number(42.0)));
        assert!(!Value::Bool(true).strict_eq(&Value::Number(1.0)));
    }

    // ──────────────────────── abstract_eq ────────────────────────

    #[test]
    fn test_abstract_eq_null_undefined() {
        assert!(Value::Null.abstract_eq(&Value::Undefined));
        assert!(Value::Undefined.abstract_eq(&Value::Null));
    }

    #[test]
    fn test_abstract_eq_number_string() {
        assert!(Value::Number(42.0).abstract_eq(&Value::String(Rc::new(Wtf8Buf::from_str("42")))));
        assert!(Value::String(Rc::new(Wtf8Buf::from_str("42"))).abstract_eq(&Value::Number(42.0)));
    }

    #[test]
    fn test_abstract_eq_boolean_number() {
        assert!(Value::Bool(true).abstract_eq(&Value::Number(1.0)));
        assert!(Value::Bool(false).abstract_eq(&Value::Number(0.0)));
    }

    #[test]
    fn test_abstract_eq_boolean_string() {
        assert!(Value::Bool(true).abstract_eq(&Value::String(Rc::new(Wtf8Buf::from_str("1")))));
        assert!(Value::Bool(false).abstract_eq(&Value::String(Rc::new(Wtf8Buf::from_str("0")))));
    }

    // ──────────────────────── arithmetic ────────────────────────

    #[test]
    fn test_add_numbers() {
        let a = Value::Number(1.0) + Value::Number(2.0);
        assert_eq!(a, Value::Number(3.0));
    }

    #[test]
    fn test_add_string_concatenation() {
        let a = Value::String(Rc::new(Wtf8Buf::from_str("hello")))
            + Value::String(Rc::new(Wtf8Buf::from_str(" world")));
        assert_eq!(a, Value::String(Rc::new(Wtf8Buf::from_str("hello world"))));
    }

    #[test]
    fn test_add_string_number_coercion() {
        let a = Value::String(Rc::new(Wtf8Buf::from_str("hello"))) + Value::Number(42.0);
        assert_eq!(a, Value::String(Rc::new(Wtf8Buf::from_str("hello42"))));
        let b = Value::Number(42.0) + Value::String(Rc::new(Wtf8Buf::from_str("hello")));
        assert_eq!(b, Value::String(Rc::new(Wtf8Buf::from_str("42hello"))));
    }

    #[test]
    fn test_sub_numbers() {
        assert_eq!(Value::Number(10.0) - Value::Number(3.0), Value::Number(7.0));
    }

    #[test]
    fn test_mul_numbers() {
        assert_eq!(Value::Number(4.0) * Value::Number(5.0), Value::Number(20.0));
    }

    #[test]
    fn test_div_numbers() {
        assert_eq!(Value::Number(10.0) / Value::Number(2.0), Value::Number(5.0));
    }

    #[test]
    fn test_rem_numbers() {
        assert_eq!(Value::Number(10.0) % Value::Number(3.0), Value::Number(1.0));
    }

    #[test]
    fn test_neg_number() {
        assert_eq!(-Value::Number(5.0), Value::Number(-5.0));
        assert_eq!(-Value::Number(-3.0), Value::Number(3.0));
    }

    // ──────────────────────── Clone ────────────────────────

    #[test]
    fn test_value_clone_primitives() {
        let v = Value::Number(42.0);
        assert_eq!(v.clone(), v);
    }

    #[test]
    fn test_value_clone_string() {
        let v = Value::String(Rc::new(Wtf8Buf::from_str("hello")));
        let cloned = v.clone();
        assert_eq!(cloned, v);
        // They share the same Rc
        assert!(Rc::ptr_eq(
            match &v {
                Value::String(s) => s,
                _ => unreachable!(),
            },
            match &cloned {
                Value::String(s) => s,
                _ => unreachable!(),
            },
        ));
    }
}
