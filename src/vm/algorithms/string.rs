//! 字符串纯算法：`Heap`/`Value` 层即可完成，不执行用户代码。

use crate::RuntimeError;
use crate::vm::value::Value;

/// `String.fromCharCode(...)` — each argument is `ToUint16`-truncated, so a
/// BMP code unit (including lone surrogates) is appended to the result.
pub fn string_from_char_code(args: &[Value]) -> Result<Value, RuntimeError> {
    let mut out = String::new();
    for arg in args {
        let unit = crate::vm::convert::to_uint16(crate::vm::convert::to_number_throwing(arg)?);
        // Lone surrogates are valid in JS strings but not in Rust's `String`,
        // so they are encoded as the replacement character.
        out.push(char::from_u32(unit as u32).unwrap_or('\u{FFFD}'));
    }
    Ok(Value::string(&out))
}

/// `String.fromCodePoint(...)` — each argument must be a valid code point
/// (ES 21.1.2.2); invalid ones raise a `RangeError`.
pub fn string_from_code_point(args: &[Value]) -> Result<Value, RuntimeError> {
    let mut out = String::new();
    for arg in args {
        let n = crate::vm::convert::to_number_throwing(arg)?;
        // ToIntegerOrInfinity, then the range check.
        let code = if n.is_nan() { 0.0 } else { n.trunc() };
        if !code.is_finite() || code < 0.0 || code > 0x10_FFFF as f64 {
            return Err(RuntimeError::RangeError(
                "Invalid code point".to_string(),
            ));
        }
        out.push(char::from_u32(code as u32).unwrap_or('\u{FFFD}'));
    }
    Ok(Value::string(&out))
}

/// `String.prototype.split`'s core loop (ES 22.1.3.23 steps 10-24) with the
/// separator **already** converted.
///
/// Two shapes:
/// * an empty separator splits by code unit, so `"😀".split("").length === 2`
///   (a surrogate pair is two elements) and `limit` truncates it;
/// * otherwise every non-overlapping occurrence is a split point, and the
///   pieces between them are kept **including** the empty ones at the edges:
///   `"a,b".split(",")` → `["a","b"]`, `",a".split(",")` → `["","a"]`,
///   `"aa".split("a")` → `["","",""]`.
pub fn split_string(s: &str, separator: &str, lim: u32) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if lim == 0 {
        return out;
    }
    if separator.is_empty() {
        for unit in s.encode_utf16() {
            if out.len() as u32 >= lim {
                return out;
            }
            out.push(crate::vm::utf16::from_units(&[unit]));
        }
        return out;
    }
    let size = s.len();
    let mut p = 0usize; // 上一段的起点
    let mut q = 0usize; // 当前扫描位置（总是 char 边界）
    while q < size {
        if s[q..].starts_with(separator) {
            let e = q + separator.len();
            if e == p {
                // 与上一段起点重合的匹配不能再切一次（否则死循环）。
                q = crate::vm::convert::next_char_boundary(s, q);
                continue;
            }
            out.push(s[p..q].to_string());
            if out.len() as u32 >= lim {
                return out;
            }
            p = e;
            q = p;
        } else {
            q = crate::vm::convert::next_char_boundary(s, q);
        }
    }
    // 最后一段总是要的（可以为空串）。
    out.push(s[p..].to_string());
    out
}
