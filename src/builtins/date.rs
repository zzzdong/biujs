//! `Date` (ES 21.4).
//!
//! The everyday surface: the constructor in all its forms, `Date.now/parse/UTC`,
//! the local and UTC component getters, a few setters, and the string forms.
//! Anything locale-dependent (`toLocaleDateString` with a real locale, the
//! timezone *name* in `toString`) is out of reach without a locale database, so
//! those degrade to their spec-shaped defaults.
//!
//! The `[[DateValue]]` slot lives on `vm::object::DateObject`; local time comes
//! from `chrono`, which is the only place the process's timezone is available.

pub use crate::vm::exotic::date::{date_as_function, date_to_string};
pub(crate) use crate::vm::exotic::date::date_value;

use chrono::{Datelike, Local, TimeZone, Timelike, Utc};

use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::native::NativeEntry;
use crate::vm::object::NativeFunctionObject;
use crate::vm::value::Value;





// ── time ↔ components ──────────────────────────────────────────────────────

/// The local (or UTC, when `utc`) calendar fields of a time value, in the order
/// JS getters want them: year, month (0-11), day, weekday (0 = Sunday),
/// hours, minutes, seconds, milliseconds.
fn parts(ms: i64, utc: bool) -> Option<(i32, u32, u32, u32, u32, u32, u32, u32)> {
    let utc_dt = Utc.timestamp_millis_opt(ms).single()?;
    if utc {
        Some((
            utc_dt.year(),
            utc_dt.month() - 1,
            utc_dt.day(),
            utc_dt.weekday().num_days_from_sunday(),
            utc_dt.hour(),
            utc_dt.minute(),
            utc_dt.second(),
            utc_dt.timestamp_subsec_millis(),
        ))
    } else {
        let local = utc_dt.with_timezone(&Local);
        Some((
            local.year(),
            local.month() - 1,
            local.day(),
            local.weekday().num_days_from_sunday(),
            local.hour(),
            local.minute(),
            local.second(),
            local.timestamp_subsec_millis(),
        ))
    }
}

fn component(this: &Value, method: &str, index: usize, utc: bool) -> Result<Value, RuntimeError> {
    let value = date_value(this, method)?;
    if value.is_nan() {
        return Ok(Value::Number(f64::NAN));
    }
    // index 8 is `getTime` / `valueOf`: the whole time value, not a field.
    if index == 8 {
        return Ok(Value::Number(value));
    }
    let ms = value as i64;
    let components = parts(ms, utc).ok_or_else(|| {
        RuntimeError::RangeError("Date: time value out of range".to_string())
    })?;
    let out = match index {
        0 => components.0 as f64,
        1 => components.1 as f64,
        2 => components.2 as f64,
        3 => components.3 as f64,
        4 => components.4 as f64,
        5 => components.5 as f64,
        6 => components.6 as f64,
        _ => components.7 as f64,
    };
    Ok(Value::Number(out))
}

/// `getTimezoneOffset()`: minutes to add to local time to reach UTC — i.e. the
/// negation of the UTC offset (ES 21.4.4.20).
fn timezone_offset(this: &Value) -> Result<Value, RuntimeError> {
    let value = date_value(this, "getTimezoneOffset")?;
    if value.is_nan() {
        return Ok(Value::Number(f64::NAN));
    }
    let utc_dt = Utc.timestamp_millis_opt(value as i64).single();
    let Some(utc_dt) = utc_dt else {
        return Ok(Value::Number(f64::NAN));
    };
    let local = utc_dt.with_timezone(&Local);
    Ok(Value::Number(-(local.offset().local_minus_utc() as f64) / 60.0))
}

/// A calendar component as a `u32`: anything negative or not a number collapses
/// to 0, which is what lets `new Date(2020, -1, 40)` roll over instead of
/// panicking.
pub use crate::vm::exotic::date::date_construct_value;








// ── prototype registration ─────────────────────────────────────────────────

/// `Date.prototype` 的每个方法都自带实现（不再由 `call_prototype_method`
/// 按名字回查）。表里一条就是一个函数对象；`fn` 指针是注册期常量，调用零分派。
pub fn register_date_prototype(proto: &Gc<Object>, heap: &mut Heap) {
    use super::set_prototype_method_impl;

    // Conversions / string forms
    let methods: &[(&str, usize, crate::vm::native::HeapImpl)] = &[
        ("getTime", 0, |_h, t, _a| component(t, "getTime", 8, false)),
        ("valueOf", 0, |_h, t, _a| date_value_of(t)),
        ("toISOString", 0, |_h, t, _a| date_to_iso_string(t)),
        ("toJSON", 0, |_h, t, _a| date_to_json(t)),
        ("toString", 0, |_h, t, _a| date_to_string(t, &[])),
        ("toDateString", 0, |_h, t, _a| date_to_date_string(t)),
        ("toTimeString", 0, |_h, t, _a| date_to_time_string(t)),
        ("toUTCString", 0, |_h, t, _a| date_to_utc_string(t)),
        ("toLocaleString", 0, |_h, t, _a| date_to_string(t, &[])),
        ("toLocaleDateString", 0, |_h, t, _a| date_to_date_string(t)),
        ("toLocaleTimeString", 0, |_h, t, _a| date_to_time_string(t)),
        // Local components
        ("getFullYear", 0, |_h, t, _a| component(t, "getFullYear", 0, false)),
        ("getMonth", 0, |_h, t, _a| component(t, "getMonth", 1, false)),
        ("getDate", 0, |_h, t, _a| component(t, "getDate", 2, false)),
        ("getDay", 0, |_h, t, _a| component(t, "getDay", 3, false)),
        ("getHours", 0, |_h, t, _a| component(t, "getHours", 4, false)),
        ("getMinutes", 0, |_h, t, _a| component(t, "getMinutes", 5, false)),
        ("getSeconds", 0, |_h, t, _a| component(t, "getSeconds", 6, false)),
        ("getMilliseconds", 0, |_h, t, _a| component(t, "getMilliseconds", 7, false)),
        ("getTimezoneOffset", 0, |_h, t, _a| timezone_offset(t)),
        // UTC components
        ("getUTCFullYear", 0, |_h, t, _a| component(t, "getUTCFullYear", 0, true)),
        ("getUTCMonth", 0, |_h, t, _a| component(t, "getUTCMonth", 1, true)),
        ("getUTCDate", 0, |_h, t, _a| component(t, "getUTCDate", 2, true)),
        ("getUTCDay", 0, |_h, t, _a| component(t, "getUTCDay", 3, true)),
        ("getUTCHours", 0, |_h, t, _a| component(t, "getUTCHours", 4, true)),
        ("getUTCMinutes", 0, |_h, t, _a| component(t, "getUTCMinutes", 5, true)),
        ("getUTCSeconds", 0, |_h, t, _a| component(t, "getUTCSeconds", 6, true)),
        ("getUTCMilliseconds", 0, |_h, t, _a| component(t, "getUTCMilliseconds", 7, true)),
        // Setters
    ];
    for (name, length, entry) in methods {
        set_prototype_method_impl(proto, heap, name, NativeEntry::Heap(*entry), *length, name);
    }
    // ES 21.4.4.46：`Date.prototype[Symbol.toPrimitive]` —— hint "default"
    // 按 "string" 处理，这是 Date 独有的 ToPrimitive 重排。描述符
    // {W:false, E:false, C:true}，length 1，name "[Symbol.toPrimitive]"。
    let to_primitive = Value::Object(heap.alloc(Object::NativeFunction(
        NativeFunctionObject::new(
            "[Symbol.toPrimitive]",
            NativeEntry::VmSpecial(crate::vm::native::SpecialOp::DateToPrimitive),
            1,
            "[Symbol.toPrimitive]",
        ),
    )));
    let _ = proto.borrow_mut().define_property(
        heap,
        crate::vm::symbols::to_primitive_symbol_key(),
        crate::vm::PropertyDescriptor {
            value: to_primitive,
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
    // Setters need the VM: each argument's `ToNumber` is observable.
    let setters: &[(&str, usize, crate::vm::native::DateOp)] = &[
        ("setTime", 1, crate::vm::native::DateOp::SetTime),
        (
            "setFullYear",
            3,
            crate::vm::native::DateOp::SetFullYear,
        ),
        ("setMonth", 2, crate::vm::native::DateOp::SetOneComponent { which: 1 }),
        ("setDate", 1, crate::vm::native::DateOp::SetOneComponent { which: 2 }),
        (
            "setHours",
            4,
            crate::vm::native::DateOp::SetParts { start: 3, count: 4, utc: false },
        ),
        (
            "setMinutes",
            3,
            crate::vm::native::DateOp::SetParts { start: 4, count: 3, utc: false },
        ),
        (
            "setSeconds",
            2,
            crate::vm::native::DateOp::SetParts { start: 5, count: 2, utc: false },
        ),
        (
            "setMilliseconds",
            1,
            crate::vm::native::DateOp::SetParts { start: 6, count: 1, utc: false },
        ),
        (
            "setUTCFullYear",
            3,
            crate::vm::native::DateOp::SetParts { start: 0, count: 3, utc: true },
        ),
        (
            "setUTCMonth",
            2,
            crate::vm::native::DateOp::SetParts { start: 1, count: 2, utc: true },
        ),
        (
            "setUTCDate",
            1,
            crate::vm::native::DateOp::SetParts { start: 2, count: 1, utc: true },
        ),
        (
            "setUTCHours",
            4,
            crate::vm::native::DateOp::SetParts { start: 3, count: 4, utc: true },
        ),
        (
            "setUTCMinutes",
            3,
            crate::vm::native::DateOp::SetParts { start: 4, count: 3, utc: true },
        ),
        (
            "setUTCSeconds",
            2,
            crate::vm::native::DateOp::SetParts { start: 5, count: 2, utc: true },
        ),
        (
            "setUTCMilliseconds",
            1,
            crate::vm::native::DateOp::SetParts { start: 6, count: 1, utc: true },
        ),
    ];
    for (name, length, op) in setters {
        set_prototype_method_impl(proto, heap, name, NativeEntry::VmDate(*op), *length, name);
    }
}

pub fn register_date_statics(ctor: &Value, heap: &mut Heap) {
    use super::set_static_method_impl;
    set_static_method_impl(
        ctor,
        "now",
        heap,
        NativeEntry::VmDate(crate::vm::native::DateOp::Now),
        0,
        "now",
    );
    set_static_method_impl(
        ctor,
        "parse",
        heap,
        NativeEntry::VmDate(crate::vm::native::DateOp::Parse),
        1,
        "parse",
    );
    set_static_method_impl(
        ctor,
        "UTC",
        heap,
        NativeEntry::VmDate(crate::vm::native::DateOp::Utc),
        7,
        "UTC",
    );
}

// ── instance behaviour ─────────────────────────────────────────────────────

pub fn date_value_of(this: &Value) -> Result<Value, RuntimeError> {
    Ok(Value::Number(date_value(this, "valueOf")?))
}

pub fn date_to_iso_string(this: &Value) -> Result<Value, RuntimeError> {
    let value = date_value(this, "toISOString")?;
    if value.is_nan() {
        return Err(RuntimeError::RangeError(
            "Invalid time value".to_string(),
        ));
    }
    let dt = Utc.timestamp_millis_opt(value as i64).single();
    let Some(dt) = dt else {
        return Err(RuntimeError::RangeError("Invalid time value".to_string()));
    };
    Ok(Value::string(&dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()))
}

/// `toJSON` answers `null` for an invalid date instead of throwing (ES
/// 21.4.4.35 step 4) — that is what makes `JSON.stringify(new Date('x'))` work.
pub fn date_to_json(this: &Value) -> Result<Value, RuntimeError> {
    let value = date_value(this, "toJSON")?;
    if value.is_nan() {
        return Ok(Value::Null);
    }
    date_to_iso_string(this)
}



pub fn date_to_date_string(this: &Value) -> Result<Value, RuntimeError> {
    let value = date_value(this, "toDateString")?;
    if value.is_nan() {
        return Ok(Value::string("Invalid Date"));
    }
    let Some(utc_dt) = Utc.timestamp_millis_opt(value as i64).single() else {
        return Ok(Value::string("Invalid Date"));
    };
    Ok(Value::string(
        &utc_dt
            .with_timezone(&Local)
            .format("%a %b %d %Y")
            .to_string(),
    ))
}

pub fn date_to_time_string(this: &Value) -> Result<Value, RuntimeError> {
    let value = date_value(this, "toTimeString")?;
    if value.is_nan() {
        return Ok(Value::string("Invalid Date"));
    }
    let Some(utc_dt) = Utc.timestamp_millis_opt(value as i64).single() else {
        return Ok(Value::string("Invalid Date"));
    };
    Ok(Value::string(
        &utc_dt
            .with_timezone(&Local)
            .format("%H:%M:%S GMT%z")
            .to_string(),
    ))
}

pub fn date_to_utc_string(this: &Value) -> Result<Value, RuntimeError> {
    let value = date_value(this, "toUTCString")?;
    if value.is_nan() {
        return Ok(Value::string("Invalid Date"));
    }
    let Some(utc_dt) = Utc.timestamp_millis_opt(value as i64).single() else {
        return Ok(Value::string("Invalid Date"));
    };
    Ok(Value::string(
        &utc_dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string(),
    ))
}





