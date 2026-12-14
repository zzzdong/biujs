//! 全局纯算法：parseInt / parseFloat / URI encode / decode。
//!
//! B1：参数转换（会执行用户代码的部分）由调用方通过 `RuntimeOps` 完成；本模块
//! 只接收已经转好的字符串/数字，保持纯算法、不碰 `Value` 的近似转换。
//! URI 算法按 UTF-16 码元处理，WTF-8 中的孤立代理在 decode 时原样保留、在
//! encode 时按规范抛 URIError。

use crate::RuntimeError;
use crate::vm::convert::is_js_whitespace;
use crate::vm::gc::Heap;
use crate::vm::value::Value;
use crate::vm::wtf8::Wtf8Buf;

/// 跳过 JS 白空格（不是 Rust 的 Unicode whitespace）。
fn trim_start_js_whitespace(s: &str) -> &str {
    let mut start = 0usize;
    for (index, ch) in s.char_indices() {
        if is_js_whitespace(ch) {
            start = index + ch.len_utf8();
        } else {
            break;
        }
    }
    &s[start..]
}

/// `parseInt(string, radix)` where `radix` is already `ToInt32(radix)`.
pub fn global_parse_int(input: &str, radix: i32) -> Result<Value, RuntimeError> {
    let trimmed = trim_start_js_whitespace(input);
    let (sign, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let radix = if radix == 16 {
        16
    } else if radix != 0 {
        if !(2..=36).contains(&radix) {
            return Ok(Value::Number(f64::NAN));
        }
        radix as u32
    } else if digits.starts_with("0x") || digits.starts_with("0X") {
        16
    } else {
        10
    };
    let body = if radix == 16 {
        digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
            .unwrap_or(digits)
    } else {
        digits
    };
    let end = body
        .find(|c: char| c.to_digit(radix).is_none())
        .unwrap_or(body.len());
    if end == 0 {
        return Ok(Value::Number(f64::NAN));
    }
    match i64::from_str_radix(&body[..end], radix) {
        Ok(n) => Ok(Value::Number(sign * n as f64)),
        Err(_) => {
            // Longer than i64: fall back to a floating-point accumulation.
            let mut acc = 0.0f64;
            for c in body[..end].chars() {
                acc = acc * radix as f64 + c.to_digit(radix).unwrap_or(0) as f64;
            }
            Ok(Value::Number(sign * acc))
        }
    }
}

/// `parseFloat(string)` — parses a leading decimal number.
pub fn global_parse_float(input: &str) -> Result<Value, RuntimeError> {
    let trimmed = trim_start_js_whitespace(input);
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    if matches!(bytes.first(), Some(b'+') | Some(b'-')) {
        i += 1;
    }
    if trimmed[i..].starts_with("Infinity") {
        let negative = trimmed.starts_with('-');
        return Ok(Value::Number(if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        }));
    }
    let value_start = 0usize;
    let digit_start = i;
    let mut saw_digit = false;
    while matches!(bytes.get(i), Some(b) if b.is_ascii_digit()) {
        i += 1;
        saw_digit = true;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while matches!(bytes.get(i), Some(b) if b.is_ascii_digit()) {
            i += 1;
            saw_digit = true;
        }
    }
    if !saw_digit {
        return Ok(Value::Number(f64::NAN));
    }
    if matches!(bytes.get(i), Some(b'e') | Some(b'E')) {
        let save = i;
        i += 1;
        if matches!(bytes.get(i), Some(b'+') | Some(b'-')) {
            i += 1;
        }
        let exponent_start = i;
        while matches!(bytes.get(i), Some(b) if b.is_ascii_digit()) {
            i += 1;
        }
        if i == exponent_start {
            i = save;
        }
    }
    debug_assert!(digit_start <= i);
    match trimmed[value_start..i].parse::<f64>() {
        Ok(n) => Ok(Value::Number(n)),
        Err(_) => Ok(Value::Number(f64::NAN)),
    }
}

fn hex_value(unit: u16) -> Option<u8> {
    if unit > 0x7F {
        return None;
    }
    (unit as u8 as char)
        .to_digit(16)
        .map(|digit| digit as u8)
}

/// Read `%XX` starting at code-unit index `at`.
fn read_percent(units: &[u16], at: usize) -> Option<u8> {
    if units.get(at) != Some(&u16::from(b'%')) {
        return None;
    }
    let hi = hex_value(*units.get(at + 1)?)?;
    let lo = hex_value(*units.get(at + 2)?)?;
    Some(hi * 16 + lo)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn read_percent_bytes(bytes: &[u8], at: usize) -> Option<u8> {
    if bytes.get(at) != Some(&b'%') {
        return None;
    }
    let hi = hex_digit(*bytes.get(at + 1)?)?;
    let lo = hex_digit(*bytes.get(at + 2)?)?;
    Some(hi * 16 + lo)
}

/// Fast path for the overwhelmingly common case: the input is valid UTF-8
/// (no lone surrogates), so URI decode can work on bytes directly. The unit
/// path below handles surrogate-preserving WTF-8 input.
fn decode_uri_str(
    heap: &mut Heap,
    s: &str,
    whole_uri: bool,
) -> Result<Value, RuntimeError> {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let Some(first) = read_percent_bytes(bytes, i) else {
            return uri_error(heap, "URI malformed");
        };
        if first < 0x80 {
            let ch = first as char;
            let reserved = whole_uri
                && matches!(ch, ';' | ',' | '/' | '?' | ':' | '@' | '&' | '=' | '+' | '$' | '#');
            if reserved {
                out.extend_from_slice(&bytes[i..i + 3]);
            } else {
                out.push(first);
            }
            i += 3;
            continue;
        }
        let width = match first {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return uri_error(heap, "URI malformed"),
        };
        let mut sequence = [0u8; 4];
        sequence[0] = first;
        let mut j = i + 3;
        for slot in sequence.iter_mut().take(width).skip(1) {
            let Some(next) = read_percent_bytes(bytes, j) else {
                return uri_error(heap, "URI malformed");
            };
            *slot = next;
            j += 3;
        }
        if std::str::from_utf8(&sequence[..width]).is_err() {
            return uri_error(heap, "URI malformed");
        }
        out.extend_from_slice(&sequence[..width]);
        i = j;
    }
    match String::from_utf8(out) {
        Ok(text) => Ok(Value::string_from_wtf8(Wtf8Buf::from_string(text))),
        Err(_) => uri_error(heap, "URI malformed"),
    }
}

/// `encodeURI` / `encodeURIComponent` (ES 19.2.6.2 / 19.2.6.4).
///
/// Input is converted by the caller; lone surrogates are URIError per the
/// `UTF16EncodeCodePoint`/`Encode` abstract operation (ES 7.1.14).
pub fn global_encode_uri(
    heap: &mut Heap,
    input: &Wtf8Buf,
    whole_uri: bool,
) -> Result<Value, RuntimeError> {
    let units: Vec<u16> = input.units().collect();
    let mut out = String::with_capacity(input.len_units());
    let mut i = 0usize;
    while i < units.len() {
        let unit = units[i];
        let ch = if (0xD800..=0xDBFF).contains(&unit) {
            let Some(low) = units.get(i + 1).copied() else {
                return uri_error(heap, "URI malformed");
            };
            if !(0xDC00..=0xDFFF).contains(&low) {
                return uri_error(heap, "URI malformed");
            }
            i += 2;
            let cp = 0x10000
                + (((unit as u32) - 0xD800) << 10)
                + ((low as u32) - 0xDC00);
            char::from_u32(cp).expect("surrogate pair decodes to a scalar value")
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            return uri_error(heap, "URI malformed");
        } else {
            i += 1;
            char::from_u32(unit as u32).expect("non-surrogate BMP unit is a scalar value")
        };
        let mut buf = [0u8; 4];
        for &b in ch.encode_utf8(&mut buf).as_bytes() {
            let keep = b.is_ascii_alphanumeric()
                || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')')
                || (whole_uri
                    && matches!(
                        b,
                        b';' | b',' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b'#'
                    ));
            if keep {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    Ok(Value::string(&out))
}

/// `decodeURI` / `decodeURIComponent` (ES 19.2.6.3 / 19.2.6.5).
///
/// Non-escaped code units (including lone surrogates) pass through untouched;
/// `whole_uri` keeps the original spelling of escapes whose decoded ASCII char
/// is in `uriReserved ∪ {#}`.
pub fn global_decode_uri(
    heap: &mut Heap,
    input: &Wtf8Buf,
    whole_uri: bool,
) -> Result<Value, RuntimeError> {
    if let Some(text) = input.as_str() {
        return decode_uri_str(heap, text, whole_uri);
    }
    let units: Vec<u16> = input.units().collect();
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut i = 0usize;
    while i < units.len() {
        if units[i] != u16::from(b'%') {
            out.push(units[i]);
            i += 1;
            continue;
        }
        let Some(first) = read_percent(&units, i) else {
            return uri_error(heap, "URI malformed");
        };
        if first < 0x80 {
            let ch = first as char;
            let reserved = whole_uri
                && matches!(ch, ';' | ',' | '/' | '?' | ':' | '@' | '&' | '=' | '+' | '$' | '#');
            if reserved {
                out.extend_from_slice(&units[i..i + 3]);
            } else {
                out.push(first as u16);
            }
            i += 3;
            continue;
        }
        let width = match first {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return uri_error(heap, "URI malformed"),
        };
        let mut bytes = Vec::with_capacity(width);
        bytes.push(first);
        let mut j = i + 3;
        for _ in 1..width {
            let Some(next) = read_percent(&units, j) else {
                return uri_error(heap, "URI malformed");
            };
            bytes.push(next);
            j += 3;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return uri_error(heap, "URI malformed");
        };
        out.extend(text.encode_utf16());
        i = j;
    }
    Ok(Value::string_from_units(&out))
}

fn uri_error(heap: &mut Heap, message: &str) -> Result<Value, RuntimeError> {
    let err = crate::vm::convert::error_constructor(
        heap,
        crate::vm::convert::ErrorType::URIError,
        &[Value::string(message)],
    )?;
    Err(RuntimeError::Thrown(err))
}
