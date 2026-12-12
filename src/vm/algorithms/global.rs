//! 全局纯算法：parseInt / parseFloat / decodeURI 的文本解析。
//!
//! B1：参数转换（会执行用户代码的部分）由调用方通过 `RuntimeOps` 完成；本模块
//! 只接收已经转好的 `&str` / `f64`，保持纯算法、不碰 `Value` 的近似转换。

use crate::RuntimeError;
use crate::vm::gc::Heap;
use crate::vm::value::Value;

pub fn global_parse_int(input: &str, radix: f64) -> Result<Value, RuntimeError> {
    let trimmed = input.trim_start();
    let (sign, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let radix = if radix == 0.0 {
        if digits.starts_with("0x") || digits.starts_with("0X") {
            16
        } else {
            10
        }
    } else if (2.0..=36.0).contains(&radix) {
        radix.trunc() as u32
    } else {
        return Ok(Value::Number(f64::NAN));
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
    let trimmed = input.trim_start();
    // Longest prefix that still parses as a number.
    let mut best = f64::NAN;
    let candidate = if let Some(rest) = trimmed.strip_prefix("Infinity") {
        let _ = rest;
        return Ok(Value::Number(f64::INFINITY));
    } else if trimmed.starts_with("-Infinity") {
        return Ok(Value::Number(f64::NEG_INFINITY));
    } else {
        trimmed
    };
    for end in (1..=candidate.len()).rev() {
        if !candidate.is_char_boundary(end) {
            continue;
        }
        if let Ok(n) = candidate[..end].parse::<f64>() {
            best = n;
            break;
        }
    }
    Ok(Value::Number(best))
}

/// `decodeURI` / `decodeURIComponent` — the inverse. A malformed escape is a
/// URIError per the spec; the engine has no `URIError` variant of
/// `RuntimeError`, so the error object is built and thrown as a value.
pub fn global_decode_uri(
    heap: &mut Heap,
    args: &[Value],
    _whole_uri: bool,
) -> Result<Value, RuntimeError> {
    let s = args.first().map(|v| v.to_js_string_primitive()).unwrap_or_default();
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return uri_error(heap, "URI malformed");
            }
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            match (hi, lo) {
                (Some(h), Some(l)) => out.push((h * 16 + l) as u8),
                _ => return uri_error(heap, "URI malformed"),
            }
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    match String::from_utf8(out) {
        Ok(text) => Ok(Value::string(&text)),
        Err(_) => uri_error(heap, "URI malformed"),
    }
}

fn uri_error(heap: &mut Heap, message: &str) -> Result<Value, RuntimeError> {
    let err = crate::vm::convert::error_constructor(
        heap,
        crate::vm::convert::ErrorType::URIError,
        &[Value::string(message)],
    )?;
    Err(RuntimeError::Thrown(err))
}
