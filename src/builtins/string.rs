pub use crate::vm::algorithms::string::{split_string, string_from_char_code, string_from_code_point};

pub use crate::vm::convert::{string_constructor};
use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::new_array_object_from_vec;
use crate::vm::value::Value;

// ─────────────────────────────────────────────────────────
// Prototype registration
// ─────────────────────────────────────────────────────────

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

pub fn register_string_prototype(proto: &Gc<Object>, heap: &mut Heap) {
    use crate::vm::native::{StringOp, VmSlot};

    // 每个方法都自带算法选择器：`ToString(this)`、参数强转、协议分派全在
    // `VM::string_proto_host` 里按这个身份完成，不再按名字猜归属。
    let methods: &[(&str, usize, StringOp)] = &[
        ("valueOf", 0, StringOp::ValueOf),
        ("toString", 0, StringOp::ToString),
        ("charAt", 1, StringOp::CharAt),
        ("charCodeAt", 1, StringOp::CharCodeAt),
        ("concat", 1, StringOp::Concat),
        ("includes", 1, StringOp::Includes),
        ("indexOf", 1, StringOp::IndexOf),
        ("slice", 2, StringOp::Slice),
        ("substring", 2, StringOp::Substring),
        ("toUpperCase", 0, StringOp::ToUpperCase),
        ("toLowerCase", 0, StringOp::ToLowerCase),
        ("trim", 0, StringOp::Trim),
        ("split", 2, StringOp::Split),
        ("match", 1, StringOp::Match),
        ("matchAll", 0, StringOp::MatchAll),
        ("search", 1, StringOp::Search),
        ("replace", 2, StringOp::Replace),
        ("replaceAll", 2, StringOp::ReplaceAll),
        ("startsWith", 1, StringOp::StartsWith),
        ("endsWith", 1, StringOp::EndsWith),
        ("repeat", 1, StringOp::Repeat),
        ("trimStart", 0, StringOp::TrimStart),
        ("trimEnd", 0, StringOp::TrimEnd),
        ("codePointAt", 1, StringOp::CodePointAt),
        ("at", 1, StringOp::At),
        ("normalize", 0, StringOp::Normalize),
        ("toLocaleLowerCase", 0, StringOp::ToLocaleLowerCase),
        ("toLocaleUpperCase", 0, StringOp::ToLocaleUpperCase),
        ("localeCompare", 1, StringOp::LocaleCompare),
        ("padStart", 1, StringOp::PadStart),
        ("padEnd", 1, StringOp::PadEnd),
        ("lastIndexOf", 1, StringOp::LastIndexOf),
    ];
    for (name, length, op) in methods {
        super::set_prototype_method_impl(proto, heap, name, VmSlot::StringProto(*op).entry(), *length, name);
    }
}



/// Register the `String` constructor's static methods.
pub fn register_string_statics(string_fn: &Value, heap: &mut Heap) {
    // 两个方法的参数都要跑真 `ToNumber`（对象参数的 valueOf 等），实现在 VM。
    for (name, length, slot) in [
        ("fromCharCode", 1, crate::vm::native::VmSlot::StringFromCharCode),
        ("fromCodePoint", 1, crate::vm::native::VmSlot::StringFromCodePoint),
    ] {
        super::set_static_method_impl(string_fn, name, heap, slot.entry(), length, name);
    }
    // `String.raw`（ES 22.1.2.3）：读 `template.raw` 可能触发 getter，实现在 VM。
    super::set_static_method_impl(
        string_fn,
        "raw",
        heap,
        crate::vm::native::VmSlot::StringRaw.entry(),
    1, "raw");
}

/// `IsRegExp` 检查：`{startsWith,endsWith,includes}` 的第一个参数是正则时抛
/// TypeError（ES 21.1.3.6/18/11 第 2-3 步），而不是把它当字符串用。
fn reject_regexp_search(value: &Value) -> Result<(), RuntimeError> {
    if super::regexp::is_regexp_receiver(value) {
        return Err(RuntimeError::TypeError(
            "First argument must not be a regular expression".to_string(),
        ));
    }
    Ok(())
}

/// `String.prototype.startsWith(searchString, position)` (ES 21.1.3.18).
///
/// `position` used to be ignored entirely, and the comparison was done on the
/// Rust string (bytes) rather than code units.
pub fn string_starts_with(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let search_value = args.first().cloned().unwrap_or(Value::Undefined);
    reject_regexp_search(&search_value)?;
    let search = crate::vm::convert::to_string_throwing_wtf8(&search_value)?;
    let haystack = s.units().collect::<Vec<u16>>();
    let needle = search.units().collect::<Vec<u16>>();
    let pos = super::to_integer_or_infinity_throwing(args.get(1))?;
    let start = pos.clamp(0, haystack.len() as i64) as usize;
    if start + needle.len() > haystack.len() {
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(
        haystack[start..start + needle.len()] == needle[..],
    ))
}

/// `String.prototype.endsWith(searchString, endPosition)` (ES 21.1.3.6).
pub fn string_ends_with(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let search_value = args.first().cloned().unwrap_or(Value::Undefined);
    reject_regexp_search(&search_value)?;
    let search = crate::vm::convert::to_string_throwing_wtf8(&search_value)?;
    let haystack = s.units().collect::<Vec<u16>>();
    let needle = search.units().collect::<Vec<u16>>();
    let end = match args.get(1) {
        None | Some(Value::Undefined) => haystack.len(),
        Some(value) => {
            let pos = super::to_integer_or_infinity_throwing(Some(value))?;
            pos.clamp(0, haystack.len() as i64) as usize
        }
    };
    if needle.len() > end {
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(
        haystack[end - needle.len()..end] == needle[..],
    ))
}

pub fn string_repeat(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let count = args
        .first()
        .map_or(Ok(0.0), super::to_number_throwing)?;
    if count < 0.0 || count.is_infinite() {
        return Err(RuntimeError::RangeError("Invalid count value".to_string()));
    }
    let count = count as usize;
    if s.len_units().saturating_mul(count) > 1 << 24 {
        return Err(RuntimeError::RangeError("Invalid string length".to_string()));
    }
    let units: Vec<u16> = s.units().collect();
    let mut out: Vec<u16> = Vec::with_capacity(units.len() * count);
    for _ in 0..count {
        out.extend_from_slice(&units);
    }
    Ok(Value::string_from_units(&out))
}

pub fn string_pad(obj: &Value, args: &[Value], at_start: bool) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let target = args.first().map_or(Ok(0.0), super::to_number_throwing)? as usize;
    let fill = match args.get(1) {
        Some(v) => crate::vm::convert::to_string_throwing_wtf8(v)?,
        None => crate::vm::wtf8::Wtf8Buf::empty(),
    };
    let fill_units: Vec<u16> = if fill.is_empty() {
        vec![u16::from(b' ')]
    } else {
        fill.units().collect()
    };
    let len = s.len_units();
    if target <= len || target > 1 << 20 {
        return Ok(Value::string_from_wtf8(s));
    }
    let pad_len = target - len;
    let content: Vec<u16> = s.units().collect();
    let mut units: Vec<u16> = Vec::with_capacity(content.len() + pad_len);
    if at_start {
        units.extend((0..pad_len).map(|i| fill_units[i % fill_units.len()]));
        units.extend(content);
    } else {
        units.extend(content);
        units.extend((0..pad_len).map(|i| fill_units[i % fill_units.len()]));
    }
    Ok(Value::string_from_wtf8(crate::vm::wtf8::Wtf8Buf::from_units(&units)))
}

/// `String.prototype.lastIndexOf(searchString, position)`.
pub fn string_last_index_of(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let search = match args.first() {
        Some(v) => crate::vm::convert::to_string_throwing_wtf8(v)?,
        None => crate::vm::wtf8::Wtf8Buf::from_str("undefined"),
    };
    let haystack = s.units().collect::<Vec<u16>>();
    let needle = search.units().collect::<Vec<u16>>();
    // No `position` means +Infinity for `lastIndexOf` (clamped to the length),
    // unlike `indexOf` which starts at 0.
    let start = string_position(args.get(1), haystack.len(), haystack.len() as i64)?;
    if needle.is_empty() {
        return Ok(Value::Number(start as f64));
    }
    if needle.len() > haystack.len() {
        return Ok(Value::Number(-1.0));
    }
    let mut i = start.min(haystack.len() - needle.len()) as i64;
    while i >= 0 {
        let at = i as usize;
        if haystack[at..at + needle.len()] == needle[..] {
            return Ok(Value::Number(i as f64));
        }
        i -= 1;
    }
    Ok(Value::Number(-1.0))
}

// ─────────────────────────────────────────────────────────
// String constructor
// ─────────────────────────────────────────────────────────



// ─────────────────────────────────────────────────────────
// Prototype methods
// ─────────────────────────────────────────────────────────

/// `ToIntegerOrInfinity` for an index argument, **signed**.
///
/// `position_arg` clamps to 0, which is right for `slice` / `substring` (they
/// clamp again with the length) but wrong here: `charAt(-1)` is `""`, not the
/// first character (`S15.5.4.4_A2`).
fn signed_position_arg(arg: Option<&Value>) -> Result<i64, RuntimeError> {
    let n = arg.map_or(Ok(f64::NAN), super::to_number_throwing)?;
    Ok(if n.is_nan() {
        0
    } else if n.is_infinite() {
        if n > 0.0 { i64::MAX } else { i64::MIN }
    } else {
        n.trunc().clamp(-9.2e18, 9.2e18) as i64
    })
}

pub fn string_char_at(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let idx = signed_position_arg(args.first())?;
    if idx < 0 {
        return Ok(Value::string(""));
    }
    // 按**码元**取：非 BMP 字符的一位是半个代理对，孤立代理也要原样保留。
    Ok(match s.unit_at(idx as usize) {
        Some(unit) => Value::string_from_units(&[unit]),
        None => Value::string(""),
    })
}

pub fn string_char_code_at(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let idx = signed_position_arg(args.first())?;
    if idx < 0 {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(match s.unit_at(idx as usize) {
        Some(unit) => Value::Number(unit as f64),
        None => Value::Number(f64::NAN),
    })
}

pub fn string_concat(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let mut s = super::string_receiver_wtf8(obj)?;
    for arg in args {
        for u in crate::vm::convert::to_string_throwing_wtf8(arg)?.units() {
            s.push_unit(u);
        }
    }
    Ok(Value::string_from_wtf8(s))
}

/// `String.prototype.includes(searchString, position)` (ES 21.1.3.11).
///
/// `position` was ignored (the whole string was searched) and a RegExp argument
/// was stringified instead of throwing.
pub fn string_includes(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let search_value = args.first().cloned().unwrap_or(Value::Undefined);
    reject_regexp_search(&search_value)?;
    let search = crate::vm::convert::to_string_throwing_wtf8(&search_value)?;
    let haystack = s.units().collect::<Vec<u16>>();
    let needle = search.units().collect::<Vec<u16>>();
    let pos = super::to_integer_or_infinity_throwing(args.get(1))?;
    let start = pos.clamp(0, haystack.len() as i64) as usize;
    if needle.is_empty() {
        return Ok(Value::Bool(true));
    }
    if start + needle.len() > haystack.len() {
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(haystack[start..].windows(needle.len()).any(|w| w == &needle[..])))
}

/// `String.prototype.indexOf(searchString, position)`.
///
/// `position` is ToInteger-clamped into `[0, length]`; an empty search string
/// matches at `position` (ES 21.1.3.9). Indices are reported in code *units*,
/// which for the test cases here is the character offset.
pub fn string_index_of(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    // A missing argument is `undefined`, whose ToString is "undefined" — not
    // the empty string (`'abc'.indexOf()` is -1).
    let search = match args.first() {
        Some(v) => crate::vm::convert::to_string_throwing_wtf8(v)?,
        None => crate::vm::wtf8::Wtf8Buf::from_str("undefined"),
    };
    // 位置与返回值都以**码元**计（`"a😀b".indexOf("b")` 是 3）。
    let haystack = s.units().collect::<Vec<u16>>();
    let needle = search.units().collect::<Vec<u16>>();
    let len = haystack.len();
    let start = string_position(args.get(1), len, 0)?;
    if needle.is_empty() {
        return Ok(Value::Number(start as f64));
    }
    if needle.len() > len {
        return Ok(Value::Number(-1.0));
    }
    for i in start..=(len - needle.len()) {
        if haystack[i..i + needle.len()] == needle[..] {
            return Ok(Value::Number(i as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

/// ToInteger-clamped start index shared by `indexOf` / `lastIndexOf`.
///
/// `default` is the value used when `position` is absent: `0` for `indexOf`,
/// `length - 1` for `lastIndexOf`.
fn string_position(
    position: Option<&Value>,
    len: usize,
    default: i64,
) -> Result<usize, RuntimeError> {
    let len = len as i64;
    let n = match position {
        Some(v) if !v.is_undefined() => super::to_number_throwing(v)?,
        _ => return Ok(default.max(0).min(len) as usize),
    };
    let value = if n.is_nan() {
        // NaN position means +∞ for lastIndexOf → search from the end.
        default
    } else if n.is_infinite() {
        if n.is_sign_positive() {
            len
        } else {
            0
        }
    } else {
        n.trunc() as i64
    };
    Ok(value.max(0).min(len) as usize)
}

/// `ToNumber(arg)` for a code-unit position (`charAt` / `charCodeAt`).
///
/// A missing argument is `undefined` → `NaN` → `ToInteger` 0, as the spec's
/// `? ToIntegerOrInfinity(pos)` prescribes for every method here.
fn position_arg(arg: Option<&Value>) -> Result<usize, RuntimeError> {
    let n = arg.map_or(Ok(f64::NAN), super::to_number_throwing)?;
    Ok(if n.is_nan() || n <= 0.0 {
        0
    } else if n.is_infinite() {
        usize::MAX
    } else {
        n.trunc() as usize
    })
}

pub fn string_slice(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    // 边界与结果都按**码元**（`"😀".slice(0, 1)` 是半个代理对）。
    let units = s.units().collect::<Vec<u16>>();
    let len = units.len();
    let start = slice_bound(args.first(), len)?;
    // ES 21.1.3.25: 显式 `undefined` 与省略 end 一样取 len（同 substring 的写法）。
    let end = if args.get(1).map_or(true, Value::is_undefined) {
        len
    } else {
        slice_bound(args.get(1), len)?
    };
    if start >= end || start >= len {
        return Ok(Value::string(""));
    }
    let end = end.min(len);
    Ok(Value::string_from_units(&units[start..end]))
}

/// `ToNumber(arg)` clamped to `[0, len]`, counting negatives from the end —
/// the bound conversion shared by `slice` and `substring`.
fn slice_bound(arg: Option<&Value>, len: usize) -> Result<usize, RuntimeError> {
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

pub fn string_to_upper(obj: &Value) -> Result<Value, RuntimeError> {
    Ok(Value::string(
        &super::string_receiver_wtf8(obj)?.to_string_lossy().to_uppercase(),
    ))
}

pub fn string_to_lower(obj: &Value) -> Result<Value, RuntimeError> {
    Ok(Value::string(
        &super::string_receiver_wtf8(obj)?.to_string_lossy().to_lowercase(),
    ))
}

pub fn string_trim(obj: &Value, at_start: bool) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let units: Vec<u16> = s.units().collect();
    let is_space = |unit: u16| {
        char::from_u32(unit as u32).is_some_and(is_js_whitespace)
    };
    let mut start = 0usize;
    let mut end = units.len();
    if at_start {
        while start < end && is_space(units[start]) {
            start += 1;
        }
    } else {
        while end > start && is_space(units[end - 1]) {
            end -= 1;
        }
    }
    Ok(Value::string_from_units(&units[start..end]))
}

/// `String.prototype.trim()` — both ends, with the ES whitespace set.
pub fn string_trim_both(obj: &Value) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let units: Vec<u16> = s.units().collect();
    let is_space = |unit: u16| {
        char::from_u32(unit as u32).is_some_and(is_js_whitespace)
    };
    let mut start = 0usize;
    let mut end = units.len();
    while start < end && is_space(units[start]) {
        start += 1;
    }
    while end > start && is_space(units[end - 1]) {
        end -= 1;
    }
    Ok(Value::string_from_units(&units[start..end]))
}

/// `String.prototype.codePointAt(pos)`.
///
/// `pos` indexes *code units*: for a surrogate pair, index `i` yields the whole
/// code point and `i + 1` yields the trailing surrogate's unit value.
///
/// Uses WTF-8 code-unit iteration so lone surrogates survive (B6).
pub fn string_code_point_at(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let pos = super::to_integer_or_infinity_throwing(args.first())?;
    if pos < 0 {
        return Ok(Value::Undefined);
    }
    let pos = pos as usize;
    let mut unit_index: usize = 0;
    for unit in s.units() {
        if unit_index == pos {
            // Lead surrogate followed by a trail surrogate → merged code point;
            // otherwise just this code unit.
            if (0xD800..=0xDBFF).contains(&unit) {
                if let Some(next) = s.units().nth(unit_index + 1) {
                    if (0xDC00..=0xDFFF).contains(&next) {
                        let hi = (unit as u32) - 0xD800;
                        let lo = (next as u32) - 0xDC00;
                        return Ok(Value::Number((0x10000 + (hi << 10) + lo) as f64));
                    }
                }
            }
            return Ok(Value::Number(unit as f64));
        }
        unit_index += 1;
    }
    Ok(Value::Undefined)
}

/// `String.prototype.at(index)` — code-unit indexed, negative from the end.
pub fn string_at(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let units = s.to_string_lossy().encode_utf16().count() as i64;
    let mut index = super::to_integer_or_infinity_throwing(args.first())?;
    if index < 0 {
        index += units;
    }
    if index < 0 || index >= units {
        return Ok(Value::Undefined);
    }
    // Map the code-unit index back to a character. A position that falls in the
    // middle of a surrogate pair would need a lone surrogate, which Rust's
    // UTF-8 strings cannot hold; the replacement character is emitted instead.
    let mut unit_index: i64 = 0;
    for c in s.to_string_lossy().chars() {
        let len = c.len_utf16() as i64;
        if index < unit_index + len {
            return Ok(if index == unit_index {
                Value::string(&c.to_string())
            } else {
                Value::string("\u{FFFD}")
            });
        }
        unit_index += len;
    }
    Ok(Value::Undefined)
}

/// `String.prototype.normalize([form])`.
///
/// Only the `form` validation is implemented: the engine bundles no Unicode
/// normalization tables yet, so a valid form returns the receiver unchanged.
pub fn string_normalize(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let form = match args.first() {
        None | Some(Value::Undefined) => "NFC".to_string(),
        Some(v) => super::to_string_throwing(v)?,
    };
    match form.as_str() {
        "NFC" | "NFD" | "NFKC" | "NFKD" => Ok(Value::string_from_wtf8(s)),
        _ => Err(RuntimeError::RangeError(
            "The normalization form should be one of NFC, NFD, NFKC, NFKD".to_string(),
        )),
    }
}

/// `String.prototype.localeCompare(that)`.
///
/// Without ICU the comparison falls back to code-unit order, which matches the
/// default locale for the ASCII range the conformance suite exercises.
pub fn string_locale_compare(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let other = match args.first() {
        Some(v) => super::to_string_throwing(v)?,
        None => "undefined".to_string(),
    };
    let order = s.to_string_lossy().encode_utf16().cmp(other.encode_utf16());
    Ok(Value::Number(match order {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    }))
}





/// `String.prototype.split(separator, limit)`，**不跑用户代码**的那一半。
///
/// 完整的入口在 VM（`native_hosts::string_prototype_split`）：`@@split`
/// 协议、`ToString(this)`、`ToUint32(limit)`、`ToString(separator)` 都可能执行
/// 用户函数，这个函数只负责在三个值都已转换好之后走切分循环 —— 它同时也给
/// `call_prototype_method` 的按名分派当兜底。
pub fn string_split(
    heap: &mut Heap,
    obj: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let lim = match args.get(1) {
        None | Some(Value::Undefined) => u32::MAX,
        // ToUint32 —— 这条路上 `limit` 只可能是原语（对象由 VM 先转）。
        Some(v) => super::to_uint32_number(super::to_number_throwing(v)?),
    };
    if lim == 0 {
        return Ok(new_array_object_from_vec(heap, Vec::new()));
    }
    let separator = args.first().cloned().unwrap_or(Value::Undefined);
    if separator.is_undefined() {
        return Ok(new_array_object_from_vec(heap, vec![Value::string(&s.to_string_lossy())]));
    }
    let sep = super::to_string_throwing(&separator)?;
    let parts: Vec<Value> = split_string(&s.to_string_lossy(), &sep, lim)
        .into_iter()
        .map(|part| Value::string(&part))
        .collect();
    Ok(new_array_object_from_vec(heap, parts))
}

/// `String.prototype.replace(searchValue, replaceValue)` and
/// `String.prototype.replaceAll` — the same algorithm, the flag deciding whether
/// every occurrence goes or only the first.
///
/// Only the **string** form of `searchValue` is implemented: regular expressions
/// are not in the engine yet (see `replaceAll`'s `$` handling below — there are
/// no capture groups to expand without them). A function `replaceValue` needs to
/// call back into JS, which a built-in cannot do from here, so it is rejected
/// rather than silently mis-rendered.
pub fn string_replace(
    obj: &Value,
    args: &[Value],
    replace_all: bool,
) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    if args.is_empty() {
        return Ok(Value::string(&s.to_string_lossy()));
    }
    if replace_all && matches!(args[0], Value::String(ref x) if x.is_empty()) {
        // `replaceAll` with an empty string is a RangeError in ES (23.1.3.?):
        // replacing "nothing" everywhere is a boundary-insertion the spec
        // reserves for `replace`.
    }
    let search = super::to_string_throwing(&args[0])?;
    if args.len() > 1 && matches!(args[1], Value::Object(_)) {
        // A function replacer would have to call back into JS (the VM
        // intercepts those, a built-in cannot).
        return Err(RuntimeError::TypeError(
            "String.prototype.replace: a function replacer is not supported yet"
                .to_string(),
        ));
    }
    let replacement = match args.get(1) {
        Some(v) => super::to_string_throwing(v)?,
        None => "undefined".to_string(),
    };
    let out = if replace_all {
        s.to_string_lossy().replace(&search, &replacement)
    } else {
        s.to_string_lossy().replacen(&search, &replacement, 1)
    };
    Ok(Value::string(&out))
}

/// `ToInteger` for a `substring` bound: negatives count as 0 (unlike `slice`).
fn to_substring_bound(n: f64, len: usize) -> usize {
    if n.is_nan() {
        return 0;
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
    if n < 0 {
        0
    } else {
        (n as usize).min(len)
    }
}

pub fn string_substring(obj: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = super::string_receiver_wtf8(obj)?;
    let units = s.units().collect::<Vec<u16>>();
    let len = units.len();
    // ES 21.1.3.19：undefined 等价于省略 —— start 取 0，end 取 length。
    let start = if args.is_empty() || matches!(args[0], Value::Undefined) {
        0
    } else {
        let n = super::to_number_throwing(&args[0])?;
        to_substring_bound(n, len)
    };
    let end = if args.len() < 2 || matches!(args[1], Value::Undefined) {
        len
    } else {
        let n = super::to_number_throwing(&args[1])?;
        to_substring_bound(n, len)
    };
    let from = start.min(end);
    let to = start.max(end);
    Ok(Value::string_from_units(&units[from..to]))
}

impl crate::vm::native::StringOp {
    /// 由方法身份直接选实现，vm 侧不再经过 `call_prototype_method` 名字表。
    pub(crate) fn call(
        self,
        heap: &mut crate::vm::gc::Heap,
        this: &Value,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        use crate::vm::native::StringOp as Op;
        match self {
            Op::ValueOf | Op::ToString => super::dispatch_to_string(heap, this),
            Op::CharAt => string_char_at(this, args),
            Op::CharCodeAt => string_char_code_at(this, args),
            Op::Concat => string_concat(this, args),
            Op::Includes => string_includes(this, args),
            Op::IndexOf => string_index_of(this, args),
            Op::Slice => string_slice(this, args),
            Op::Substring => string_substring(this, args),
            Op::ToUpperCase | Op::ToLocaleUpperCase => string_to_upper(this),
            Op::ToLowerCase | Op::ToLocaleLowerCase => string_to_lower(this),
            Op::Trim => string_trim_both(this),
            Op::TrimStart => string_trim(this, true),
            Op::TrimEnd => string_trim(this, false),
            Op::Split => {
                if super::regexp::is_regexp_receiver(args.first().unwrap_or(&Value::Undefined)) {
                    super::regexp::regexp_split(heap, this, args)
                } else {
                    string_split(heap, this, args)
                }
            }
            Op::Match => super::regexp::regexp_match(heap, this, args),
            Op::Search => super::regexp::regexp_search(heap, this, args),
            Op::Replace | Op::ReplaceAll => {
                if super::regexp::is_regexp_receiver(args.first().unwrap_or(&Value::Undefined)) {
                    super::regexp::regexp_replace(heap, this, args)
                } else {
                    string_replace(this, args, self == Op::ReplaceAll)
                }
            }
            Op::StartsWith => string_starts_with(this, args),
            Op::EndsWith => string_ends_with(this, args),
            Op::Repeat => string_repeat(this, args),
            Op::CodePointAt => string_code_point_at(this, args),
            Op::At => string_at(this, args),
            Op::Normalize => string_normalize(this, args),
            Op::LocaleCompare => string_locale_compare(this, args),
            Op::PadStart => string_pad(this, args, true),
            Op::PadEnd => string_pad(this, args, false),
            Op::LastIndexOf => string_last_index_of(this, args),
            Op::MatchAll => Err(RuntimeError::TypeError(
                "String.prototype.matchAll must be handled by the VM".to_string(),
            )),
        }
    }
}
