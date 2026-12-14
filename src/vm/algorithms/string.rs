//! 字符串纯算法：`Heap`/`Value` 层即可完成，不执行用户代码。

use crate::RuntimeError;
use crate::vm::value::Value;

/// `String.fromCharCode(...)` — each argument is `ToUint16`-truncated, so a
/// BMP code unit (including lone surrogates) is appended to the result.
pub fn string_from_char_code(args: &[Value]) -> Result<Value, RuntimeError> {
    let mut out = crate::vm::wtf8::Wtf8Buf::empty();
    for arg in args {
        let unit = crate::vm::convert::to_uint16(crate::vm::convert::to_number_throwing(arg)?);
        out.push_unit(unit);
    }
    Ok(Value::String(std::rc::Rc::new(out)))
}

/// `String.fromCodePoint(...)` — each argument must be a valid code point
/// (ES 21.1.2.2); invalid ones raise a `RangeError`.
pub fn string_from_code_point(args: &[Value]) -> Result<Value, RuntimeError> {
    let mut out = String::new();
    for arg in args {
        let n = crate::vm::convert::to_number_throwing(arg)?;
        // ES 21.1.2.2 step b: nextCP must be an integral Number.
        // NaN, Infinity, non-integers, negatives, and > 0x10FFFF all throw RangeError.
        if !n.is_finite() || n != n.trunc() || n < 0.0 || n > 0x10_FFFF as f64 {
            return Err(RuntimeError::RangeError(
                "Invalid code point".to_string(),
            ));
        }
        out.push(char::from_u32(n as u32).unwrap_or('\u{FFFD}'));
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

/// WTF-8 版本的 `String.prototype.split` 核心循环：按 UTF-16 码元切分，
/// 孤立代理位原样保留（B6 不变量 #3：JS 语义内不得走 lossy 转换）。
pub fn split_wtf8(
    s: &crate::vm::wtf8::Wtf8Buf,
    separator: &crate::vm::wtf8::Wtf8Buf,
    lim: u32,
) -> Vec<crate::vm::wtf8::Wtf8Buf> {
    use crate::vm::wtf8::Wtf8Buf;
    let mut out: Vec<Wtf8Buf> = Vec::new();
    if lim == 0 {
        return out;
    }
    let units: Vec<u16> = s.units().collect();
    let sep: Vec<u16> = separator.units().collect();
    if sep.is_empty() {
        for unit in &units {
            if out.len() as u32 >= lim {
                return out;
            }
            out.push(Wtf8Buf::from_units(&[*unit]));
        }
        return out;
    }
    let mut p = 0usize;
    let mut q = 0usize;
    while q < units.len() {
        if units[q..].starts_with(&sep) {
            let e = q + sep.len();
            if e == p {
                q += 1;
                continue;
            }
            out.push(Wtf8Buf::from_units(&units[p..q]));
            if out.len() as u32 >= lim {
                return out;
            }
            p = e;
            q = p;
        } else {
            q += 1;
        }
    }
    out.push(Wtf8Buf::from_units(&units[p..]));
    out
}
