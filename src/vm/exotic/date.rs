//! Date exotic 对象的构造（[[DateValue]] 计算，无用户代码）。

use std::cell::RefMut;

use crate::RuntimeError;
use crate::vm::gc::{Heap, Object};
use crate::vm::object::DateObject;
use crate::vm::value::Value;
use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};

/// Build a time value from calendar components, interpreting them as local time
/// (or UTC). Out-of-range combinations answer `NaN` rather than panicking.
pub(crate) fn time_from_components(args: &[Value], utc: bool) -> f64 {
    let num = |i: usize| -> f64 {
        args.get(i).map(|v| v.to_number_primitive()).unwrap_or(f64::NAN)
    };
    let year_f = num(0);
    if year_f.is_nan() {
        return f64::NAN;
    }
    let mut year = year_f as i64;
    // ES 21.4.1.1: a year between 0 and 99 is offset by 1900.
    if (0..100).contains(&year) {
        year += 1900;
    }
    if !(i32::MIN as i64..=i32::MAX as i64).contains(&year) {
        return f64::NAN;
    }
    // Months are 0-based on the way in; every other field passes through.
    let month = component_u32(if num(1).is_nan() { 1.0 } else { num(1) + 1.0 });
    let day = component_u32(if num(2).is_nan() { 1.0 } else { num(2) });
    let hour = component_u32(if num(3).is_nan() { 0.0 } else { num(3) });
    let minute = component_u32(if num(4).is_nan() { 0.0 } else { num(4) });
    let second = component_u32(if num(5).is_nan() { 0.0 } else { num(5) });
    let ms = component_u32(if num(6).is_nan() { 0.0 } else { num(6) });

    // `Utc` and `Local` are different `TimeZone` impls, so the two branches
    // cannot share a binding: collapse to the time value first.
    let millis = if utc {
        Utc.with_ymd_and_hms(year as i32, month, day, hour, minute, second)
            .single()
            .map(|dt| dt.timestamp_millis())
    } else {
        Local.with_ymd_and_hms(year as i32, month, day, hour, minute, second)
            .single()
            .map(|dt| dt.timestamp_millis())
    };
    match millis {
        Some(m) => m as f64 + ms as f64,
        None => f64::NAN,
    }
}

/// `MakeTime`-style parse of the date *string* forms the constructor and
/// `Date.parse` accept (ES 21.4.1.15, restricted to the everyday shapes):
/// RFC 3339 with an offset, a date-time without one (local), and a date-only
/// form (UTC).
pub(crate) fn parse_date_string(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(text) {
        return Some(dt.timestamp_millis() as f64);
    }
    // Date-time without an offset: local time.
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f") {
        if let Some(local) = Local.from_local_datetime(&naive).single() {
            return Some(local.timestamp_millis() as f64);
        }
    }
    // Date-only: UTC midnight (ES 21.4.1.15 step 4).
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        if let Some(naive) = date.and_hms_opt(0, 0, 0) {
            return Some(Utc.from_utc_datetime(&naive).timestamp_millis() as f64);
        }
    }
    // `2020-01-01T00:00` and `2020-01` are accepted by every host in practice.
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M") {
        if let Some(local) = Local.from_local_datetime(&naive).single() {
            return Some(local.timestamp_millis() as f64);
        }
    }
    None
}

/// Turn the constructor's argument list into a `[[DateValue]]`.
pub(crate) fn date_value_from_args(args: &[Value]) -> f64 {
    match args.first() {
        None => Utc::now().timestamp_millis() as f64,
        // One value: a number is a time value, anything else is parsed as a
        // date string (ES 21.4.2.1). A Date object is ToPrimitive'd by the VM
        // before it reaches here; a Number object arrives as a number.
        Some(first) if args.len() == 1 => match first {
            Value::Object(obj) if obj.borrow().kind() == crate::vm::property::ObjectKind::Date => {
                obj.borrow().as_date()
                    .map(|d| d.time_value)
                    .unwrap_or(f64::NAN)
            }
            _ => {
                let n = first.to_number_primitive();
                if n.is_nan() {
                    match parse_date_string(&first.to_js_string_primitive()) {
                        Some(v) => v,
                        None => f64::NAN,
                    }
                } else {
                    n
                }
            }
        },
        // Two or more: calendar components.
        _ => time_from_components(args, false),
    }
}

// ── constructor & statics ──────────────────────────────────────────────────

/// `new Date(...)` — builds the object. `Date()` *without* `new` returns a
/// string, so it cannot share this path (the VM routes `new` here).
pub fn date_construct_value(
    heap: &mut Heap,
    args: &[Value],
    proto: Option<Value>,
) -> Result<Value, RuntimeError> {
    let time_value = date_value_from_args(args);
    let proto = match proto {
        Some(Value::Object(p)) => Some(p),
        _ => None,
    };
    Ok(Value::Object(heap.alloc(Object::Date(DateObject::new(
        time_value, proto,
    )))))
}

/// A calendar component as a `u32`: anything negative or not a number collapses
/// to 0, which is what lets `new Date(2020, -1, 40)` roll over instead of
/// panicking.
pub(crate) fn component_u32(value: f64) -> u32 {
    if value.is_nan() || value < 0.0 {
        0
    } else {
        value as u32
    }
}

/// Downcast a receiver to `DateObject`, raising the TypeError the spec asks for
/// when a Date method is applied to something else.
pub(crate) fn as_date<'a>(this: &'a Value, method: &str) -> Result<RefMut<'a, DateObject>, RuntimeError> {
    let Value::Object(obj_ref) = this else {
        return Err(RuntimeError::TypeError(format!(
            "Date.prototype.{method} called on a non-object"
        )));
    };
    let borrowed = obj_ref.borrow_mut();
    if borrowed.kind() != crate::vm::property::ObjectKind::Date {
        return Err(RuntimeError::TypeError(format!(
            "Date.prototype.{method} called on an incompatible receiver"
        )));
    }
    Ok(RefMut::map(borrowed, |obj| {
        obj.as_date_mut()
            .expect("ObjectKind::Date implies DateObject")
    }))
}

pub(crate) fn date_value(this: &Value, method: &str) -> Result<f64, RuntimeError> {
    Ok(as_date(this, method)?.time_value)
}

/// `Date.prototype.toString`: `Mon Sep 28 2026 12:00:00 GMT+0800`. The trailing
/// timezone *name* node prints (`(China Standard Time)`) needs a locale
/// database this engine does not carry.
pub fn date_to_string(this: &Value, _args: &[Value]) -> Result<Value, RuntimeError> {
    let value = date_value(this, "toString")?;
    if value.is_nan() {
        return Ok(Value::string("Invalid Date"));
    }
    let Some(utc_dt) = Utc.timestamp_millis_opt(value as i64).single() else {
        return Ok(Value::string("Invalid Date"));
    };
    let local = utc_dt.with_timezone(&Local);
    Ok(Value::string(
        &local.format("%a %b %d %Y %H:%M:%S GMT%z").to_string(),
    ))
}

/// `Date()` called as a function: same string as `new Date().toString()`.
pub fn date_as_function(heap: &mut Heap, _args: &[Value]) -> Result<Value, RuntimeError> {
    let now = Value::Object(heap.alloc(Object::Date(DateObject::new(
        Utc::now().timestamp_millis() as f64,
        None,
    ))));
    date_to_string(&now, &[])
}
