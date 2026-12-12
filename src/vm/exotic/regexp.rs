//! RegExp exotic 对象的构造（无用户代码）。

use std::cell::RefMut;

use crate::RuntimeError;
use crate::vm::convert::{next_char_boundary, string_receiver, to_number_throwing, to_uint32_number, wrapper_prototype};
use crate::vm::gc::{Heap, Object};
use crate::vm::object::{ArrayObject, JSObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

/// Normalise flags: drop duplicates, keep the source order, reject anything
/// outside the ES set (ES 22.2.1.1 step 6 would throw; we throw too).
fn normalise_flags(flags: &str) -> Result<String, RuntimeError> {
    let mut out = String::new();
    for c in flags.chars() {
        if !matches!(c, 'd' | 'g' | 'i' | 'm' | 's' | 'u' | 'v' | 'y') {
            return Err(RuntimeError::SyntaxError(format!(
                "Invalid regular expression flags: {flags}"
            )));
        }
        if !out.contains(c) {
            out.push(c);
        }
    }
    Ok(out)
}

/// `new RegExp(pattern[, flags])`, and `RegExp(...)` without `new`.
///
/// A `RegExp` argument is copied (with the flags defaulting to the argument's),
/// which is the ES behaviour and what makes `new RegExp(re, 'g')` work.
pub fn regexp_construct_value(heap: &mut Heap, args: &[Value], proto: Option<Value>) -> Result<Value, RuntimeError> {
    let (source, flags) = match args.first() {
        // `new RegExp(undefined)` / `RegExpCreate(undefined)` is the empty
        // pattern (`/(?:)/`), not the literal text "undefined".
        None | Some(Value::Undefined) => (
            String::new(),
            match args.get(1) {
                Some(f) if !f.is_undefined() => normalise_flags(&f.to_js_string_primitive())?,
                _ => String::new(),
            },
        ),
        Some(Value::Object(obj))
            if obj.borrow().kind() == crate::vm::property::ObjectKind::RegExp =>
        {
            let (source, own_flags) = {
                let borrowed = obj.borrow();
                let re = borrowed.as_regexp()
                    .expect("ObjectKind::RegExp implies RegExpObject");
                (re.source.clone(), re.flags.clone())
            };
            // ES 22.2.1.1: with a RegExp argument, `flags` must be undefined.
            let flags = match args.get(1) {
                Some(v) if !v.is_undefined() => normalise_flags(&v.to_js_string_primitive())?,
                _ => own_flags,
            };
            (source, flags)
        }
        Some(v) => (
            v.to_js_string_primitive(),
            match args.get(1) {
                Some(f) if !f.is_undefined() => normalise_flags(&f.to_js_string_primitive())?,
                _ => String::new(),
            },
        ),
    };
    // `RegExpCreate` uses `%RegExp.prototype%` when no explicit prototype is
    // given (ES 22.2.1.1 step 4 / `OrdinaryCreateFromConstructor` default). A
    // regexp with a null `[[Prototype]]` has no `test` / `exec` / `@@match` at
    // all — `"abc".match("b")` builds one through this path and then dispatches
    // `@@match` on it, which found nothing.
    let proto = match proto {
        Some(Value::Object(p)) => Some(p),
        _ => wrapper_prototype(heap, "RegExp"),
    };
    Ok(Value::Object(heap.alloc(Object::RegExp(
        crate::vm::object::RegExpObject::new(source, flags, proto),
    ))))
}

/// ES 22.2.5：`source` / `flags` / `global` / … 是 `RegExp.prototype` 上的
/// accessor，`get` 读取接收者的 [[OriginalSource]] / [[OriginalFlags]]。
/// `RegExp.prototype` 自身是空正则（source `"(?:)"`、flags `""`）。
pub fn regexp_prototype_getter(this: &Value, prop: &str) -> Result<Value, RuntimeError> {
    let (source, flags) = match this {
        Value::Object(obj_ref) => {
            let borrowed = obj_ref.borrow();
            match borrowed.as_regexp() {
                Some(re) => (re.source.clone(), re.flags.clone()),
                None => ("(?:)".to_string(), String::new()),
            }
        }
        _ => ("(?:)".to_string(), String::new()),
    };
    let has_flag = |c: char| Value::Bool(flags.contains(c));
    Ok(match prop {
        "source" => Value::string(&source),
        "flags" => Value::string(&flags),
        "global" => has_flag('g'),
        "ignoreCase" => has_flag('i'),
        "multiline" => has_flag('m'),
        "sticky" => has_flag('y'),
        "unicode" => has_flag('u'),
        "dotAll" => has_flag('s'),
        _ => {
            return Err(RuntimeError::InternalError(format!(
                "unknown RegExp prototype getter: {prop}"
            )))
        }
    })
}

/// True when `this` is a `RegExp` instance.
pub fn is_regexp_receiver(this: &Value) -> bool {
    matches!(this, Value::Object(obj)
        if obj.borrow().kind() == crate::vm::property::ObjectKind::RegExp)
}

pub(crate) fn as_regexp<'a>(
    this: &'a Value,
    method: &str,
) -> Result<RefMut<'a, crate::vm::object::RegExpObject>, RuntimeError> {
    let Value::Object(obj_ref) = this else {
        return Err(RuntimeError::TypeError(format!(
            "RegExp.prototype.{method} called on a non-object"
        )));
    };
    let borrowed = obj_ref.borrow_mut();
    if borrowed.kind() != crate::vm::property::ObjectKind::RegExp {
        return Err(RuntimeError::TypeError(format!(
            "RegExp.prototype.{method} called on an incompatible receiver"
        )));
    }
    Ok(RefMut::map(borrowed, |obj| {
        obj.as_regexp_mut()
            .expect("ObjectKind::RegExp implies RegExpObject")
    }))
}

/// The match array for one set of captures: the groups, plus `index` / `input`.
pub(crate) fn match_array(heap: &mut Heap, captures: &regex::Captures, text: &str) -> Value {
    let mut elements: Vec<Value> = Vec::new();
    for i in 0..captures.len() {
        elements.push(match captures.get(i) {
            Some(m) => Value::string(m.as_str()),
            None => Value::Undefined,
        });
    }
    let mut array = ArrayObject::from_vec(elements);
    let index = captures.get(0).map(|m| m.start()).unwrap_or(0) as f64;
    // Same shape `exec` produces, including `groups` being present and
    // `undefined` when the pattern has no named groups.
    for (key, value) in [
        ("index", Value::Number(index)),
        ("input", Value::string(text)),
        ("groups", Value::Undefined),
    ] {
        let prop_key = PropertyKey::intern(heap, key);
        let _ = array.define_property(heap, prop_key,
            PropertyDescriptor {
                value,
                writable: true,
                enumerable: true,
                configurable: true,
                getter: None,
                setter: None,
            },
        );
    }
    Value::Object(heap.alloc(Object::Array(array)))
}

/// Every match of a global pattern over `text`, as match arrays (ES 22.2.5.8).
///
/// Serves both entry points, which are the same algorithm with the arguments
/// swapped: `String.prototype.matchAll(re)` (receiver is the string) and
/// `RegExp.prototype[Symbol.matchAll](s)` (receiver is the regexp).
///
/// The matches are collected eagerly and the VM turns them into an iterator. The
/// spec's iterator is lazy and advances a *clone* of the regexp, so a snapshot
/// is observationally equivalent for every use except mutating the pattern
/// mid-iteration.
pub fn match_all_matches(
    heap: &mut Heap,
    this: &Value,
    args: &[Value],
    regexp_proto: Option<Value>,
) -> Result<Vec<Value>, RuntimeError> {
    let (regexp_val, text) = if is_regexp_receiver(this) {
        (
            this.clone(),
            args.first().map(|v| v.to_js_string_primitive()).unwrap_or_default(),
        )
    } else {
        let text = this.to_js_string_primitive();
        let pattern = args.first().cloned().unwrap_or(Value::Undefined);
        // A non-RegExp argument is coerced with a fresh `g` (step 2): the whole
        // point of `matchAll` is *all* matches, so the flag is added for the
        // caller instead of rejecting the argument.
        let re = if is_regexp_receiver(&pattern) {
            pattern
        } else {
            regexp_construct_value(heap, &[pattern, Value::string("g")], regexp_proto)?
        };
        (re, text)
    };
    let re = as_regexp(&regexp_val, "matchAll")?;
    if !re.is_global() {
        return Err(RuntimeError::TypeError(
            "String.prototype.matchAll called with a non-global RegExp argument".to_string(),
        ));
    }
    let matcher = match re.compiled.clone() {
        Some(m) => m,
        None => {
            return Err(RuntimeError::TypeError(format!(
                "RegExp.prototype.matchAll: pattern {:?} is not supported by this engine",
                re.source
            )))
        }
    };
    // The iteration runs on a *clone* (step 3), so the receiver's own
    // `lastIndex` is left where it was.
    let mut from = re.last_index.max(0.0) as usize;
    let mut out: Vec<Value> = Vec::new();
    while from <= text.len() {
        let Some(captures) = matcher.captures_at(text.as_str(), from) else {
            break;
        };
        let whole = captures.get(0).expect("a match implies group 0");
        out.push(match_array(heap, &captures, &text));
        // An empty match would never advance, so the spec steps `lastIndex` by
        // one code unit in that case (step 6.a.ii).
        from = if whole.end() == whole.start() {
            whole.end() + 1
        } else {
            whole.end()
        };
    }
    Ok(out)
}

/// The matcher and flags of `value`, coercing a non-RegExp the way the spec does
/// (`"abc".match("b")` builds `new RegExp("b")`).
fn matcher_for(heap: &mut Heap, value: &Value) -> Result<(regex::Regex, String), RuntimeError> {
    if is_regexp_receiver(value) {
        let Value::Object(obj_ref) = value else {
            return Err(RuntimeError::TypeError("not a RegExp".to_string()));
        };
        let borrowed = obj_ref.borrow();
        let obj = borrowed.as_regexp()
            .expect("ObjectKind::RegExp implies RegExpObject");
        let Some(compiled) = obj.compiled.clone() else {
            return Err(RuntimeError::TypeError(format!(
                "pattern {:?} is not supported by this engine",
                obj.source
            )));
        };
        Ok((compiled, obj.flags.clone()))
    } else {
        let source = value.to_js_string_primitive();
        let built = regexp_construct_value(heap, &[Value::string(&source)], None)?;
        matcher_for(heap, &built)
    }
}

/// `String.prototype.match(regexp)`: every match for `g`, otherwise the capture
/// array (`0` plus the groups, with `index` and `input`).
pub fn regexp_match(
    heap: &mut Heap,
    this: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let text = string_receiver(this)?;
    let arg = args.first().unwrap_or(&Value::Undefined);
    let (matcher, flags) = matcher_for(heap, arg)?;
    let mut array = ArrayObject::new();
    if flags.contains('g') {
        for m in matcher.find_iter(text.as_str()) {
            array.push(Value::string(m.as_str()))?;
        }
        return Ok(Value::Object(heap.alloc(Object::Array(array))));
    }
    let Some(captures) = matcher.captures(text.as_str()) else {
        return Ok(Value::Null);
    };
    let whole = captures.get(0).expect("a match implies group 0");
    for i in 0..captures.len() {
        array.push(match captures.get(i) {
            Some(m) => Value::string(m.as_str()),
            None => Value::Undefined,
        })?;
    }
    let _ = array.define_property(heap, PropertyKey::well_known("index").expect("well-known name"),
        PropertyDescriptor {
            value: Value::Number(whole.start() as f64),
            writable: true,
            enumerable: true,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
    let _ = array.define_property(heap, PropertyKey::well_known("input").expect("well-known name"),
        PropertyDescriptor {
            value: Value::string(&text),
            writable: true,
            enumerable: true,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
    Ok(Value::Object(heap.alloc(Object::Array(array))))
}

/// `String.prototype.search(regexp)`: the index of the first match, or -1.
/// It ignores `lastIndex` and does not advance it (ES 22.2.5.9).
pub fn regexp_search(
    heap: &mut Heap,
    this: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let text = string_receiver(this)?;
    let arg = args.first().unwrap_or(&Value::Undefined);
    let (matcher, _) = matcher_for(heap, arg)?;
    Ok(Value::Number(
        matcher
            .find(text.as_str())
            .map(|m| m.start() as f64)
            .unwrap_or(-1.0),
    ))
}

/// `String.prototype.split(separator[, limit])` with a RegExp separator.
/// `RegExp.prototype[@@split](string, limit)` (ES 22.2.5.11) — the half that
/// `String.prototype.split` delegates to when the separator is a RegExp.
///
/// The loop is the spec's, not the `regex` crate's `split`: three of its
/// properties are observable and only the explicit walk gets them right
///
/// * **capture groups are spliced into the result**
///   (`"a1b2".split(/(\d)/)` → `["a","1","b","2",""]`),
/// * a **zero-width match at the previous split point** is skipped instead of
///   producing a leading empty piece (`"x".split(/^/)` → `["x"]`, not
///   `["","x"]`; `"hello".split(/(?:)/)` → five letters, matching the
///   `AdvanceStringIndex` step),
/// * `limit` counts the spliced pieces too, and is `ToUint32`, so `-1` means
///   "no limit" rather than "none".
pub fn regexp_split(
    heap: &mut Heap,
    this: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let text = string_receiver(this)?;
    let (matcher, _) = matcher_for(heap, args.first().unwrap_or(&Value::Undefined))?;
    let lim = match args.get(1) {
        None | Some(Value::Undefined) => u32::MAX,
        Some(v) => to_uint32_number(to_number_throwing(v)?),
    };
    let mut out: Vec<Value> = Vec::new();
    if lim == 0 {
        return Ok(Value::Object(
            heap.alloc(Object::Array(ArrayObject::from_vec(out))),
        ));
    }
    let size = text.len();
    let mut p = 0usize; // 上一段的起点
    let mut q = 0usize; // 从这里开始找下一个匹配
    while q < size {
        // `captures_at` 给的是"不早于 q 的最左匹配"，等价于规范里 q 逐位前进
        // 找到的那个 —— 但它是 O(1) 次扫描而不是 O(n) 次（按位前进在长串上
        // 是 O(n²)，实测把全量墙钟拉高一个数量级）。
        let Some(caps) = matcher.captures_at(&text, q) else {
            break;
        };
        let whole = caps.get(0).expect("a match implies group 0");
        let start = whole.start();
        let e = whole.end();
        if e == p {
            // 零宽匹配且落在上次切分点：前进一个字符再试（22.2.5.11 第 14.d.iii 步）。
            q = next_char_boundary(&text, q);
            continue;
        }
        out.push(Value::string(&text[p..start]));
        if out.len() as u32 >= lim {
            return Ok(Value::Object(
                heap.alloc(Object::Array(ArrayObject::from_vec(out))),
            ));
        }
        // 捕获组原样插在分隔符的位置上；未参与匹配的组是 `undefined`。
        for i in 1..caps.len() {
            out.push(match caps.get(i) {
                Some(m) => Value::string(m.as_str()),
                None => Value::Undefined,
            });
            if out.len() as u32 >= lim {
                return Ok(Value::Object(
                    heap.alloc(Object::Array(ArrayObject::from_vec(out))),
                ));
            }
        }
        p = e;
        q = p;
    }
    out.push(Value::string(&text[p..]));
    Ok(Value::Object(
        heap.alloc(Object::Array(ArrayObject::from_vec(out))),
    ))
}

/// `String.prototype.replace(searchValue, replaceValue)` with a RegExp,
/// including the `$$` / `$&` / `` $` `` / `$'` / `$n` substitutions.
pub fn regexp_replace(
    heap: &mut Heap,
    this: &Value,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let text = string_receiver(this)?;
    let (matcher, flags) = matcher_for(heap, args.first().unwrap_or(&Value::Undefined))?;
    if args.len() > 1 && matches!(args[1], Value::Object(_)) {
        return Err(RuntimeError::TypeError(
            "String.prototype.replace: a function replacer is not supported yet".to_string(),
        ));
    }
    let replacement = match args.get(1) {
        Some(v) => v.to_js_string_primitive(),
        None => "undefined".to_string(),
    };
    let mut out = String::new();
    let mut last = 0usize;
    let mut done = false;
    for captures in matcher.captures_iter(text.as_str()) {
        if done {
            break;
        }
        let whole = captures.get(0).expect("a match implies group 0");
        out.push_str(&text[last..whole.start()]);
        out.push_str(&expand_replacement(
            &replacement,
            &captures,
            &text,
            whole.start(),
            whole.end(),
        ));
        last = whole.end();
        // Without `g` only the first match is replaced.
        if !flags.contains('g') {
            done = true;
        }
    }
    out.push_str(&text[last..]);
    Ok(Value::string(&out))
}

/// The `$` substitutions of `Symbol.replace` (ES 22.2.5.8 step 15).
fn expand_replacement(
    template: &str,
    captures: &regex::Captures<'_>,
    input: &str,
    start: usize,
    end: usize,
) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    // `regex::Captures::len()` 把 group 0 也算进去。
    let group_count = captures.len().saturating_sub(1);
    let push_group = |out: &mut String, n: usize| {
        // 未参与匹配的组贡献空串（ES 21.1.3.14 第 12.c.v 步）—— 不 push 就是空串。
        if let Some(m) = captures.get(n) {
            out.push_str(m.as_str());
        }
    };
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c != '$' {
            out.push(c);
            i += 1;
            continue;
        }
        let Some(&next) = chars.get(i + 1) else {
            out.push('$');
            i += 1;
            continue;
        };
        match next {
            '$' => {
                out.push('$');
                i += 2;
            }
            '&' => {
                out.push_str(&input[start..end]);
                i += 2;
            }
            '`' => {
                out.push_str(&input[..start]);
                i += 2;
            }
            '\'' => {
                out.push_str(&input[end..]);
                i += 2;
            }
            d if d.is_ascii_digit() => {
                // `$nn`：两位优先，但**只有** `1 <= nn <= 组数` 才吃两位 ——
                // 否则退回一位（`"uid=31".replace(/(uid=)(\d+)/, "$11")` 是
                // group 1 + 字面 "1"，不是 group 11），再不行就是字面量
                // （`$0` 从来不是组，`"$0"` 原样保留）。
                let two = chars
                    .get(i + 2)
                    .copied()
                    .filter(char::is_ascii_digit)
                    .map(|second| {
                        (d.to_digit(10).unwrap() * 10 + second.to_digit(10).unwrap()) as usize
                    })
                    .filter(|n| (1..=group_count).contains(n));
                if let Some(n) = two {
                    push_group(&mut out, n);
                    i += 3;
                    continue;
                }
                let one = d.to_digit(10).unwrap() as usize;
                if (1..=group_count).contains(&one) {
                    push_group(&mut out, one);
                    i += 2;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}
