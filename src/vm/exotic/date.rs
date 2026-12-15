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
    // None = 实参未提供（与"提供了 NaN"严格区分：`Date.UTC(1970)` 的 month
    // 缺省为一月，`Date.UTC(1970, NaN)` 却是 NaN）。
    let numbers: Vec<Component> = (0..7)
        .map(|i| args.get(i).map(|v| v.to_number_primitive()))
        .collect();
    time_from_numbers(&numbers, utc)
}

/// 单个日历分量：`None` = 实参未提供，`Some(NaN/±∞)` = 提供了非法值。
pub(crate) type Component = Option<f64>;

/// Howard Hinnant 的 `days_from_civil`：公历日期 → 距 1970-01-01 的天数。
///
/// 纯整数算术，对任意 `i64` 年份精确 —— `Date.UTC(275760, 8, 13)`（ES 时间值
/// 上界）超出 chrono 的 ±262143 年，必须自算。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let mp = (m + 9).rem_euclid(12); // 三月起算的月份 [0, 11]
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe - 719468
}

/// 本地时区在给定**时刻**的 UTC 偏移（毫秒）。
///
/// chrono 的日期域是 ±262143 年；探测点钳到其内 —— 固定偏移时区（含
/// UTC+8）不受影响，DST 时区只对 ES 域两端（275760 年）不精确。
fn local_offset_at(ms: i64) -> i64 {
    let probe = ms.clamp(-8_000_000_000_000_000, 8_000_000_000_000_000);
    match Utc.timestamp_millis_opt(probe).single() {
        // `Local.offset_from_utc_datetime` 给出该 UTC 时刻的本地偏移。
        Some(dt) => (Local.offset_from_utc_datetime(&dt.naive_utc()).local_minus_utc() as i64) * 1000,
        None => 0,
    }
}

/// [`days_from_civil`] 的逆：距 1970-01-01 的天数 → (year, month 1-based, day)。
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = mp + if mp < 10 { 3 } else { -9 }; // [1, 12]
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

/// `MakeDay` + `MakeTime` + `MakeDate` + `TimeClip`（ES 21.4.1.2/3/4/28）。
///
/// 分量允许越界（`setDate(0)` 是上月末、`setMonth(12)` 是次年一月），所以
/// **不能**用 `with_ymd_and_hms`（day 0 / 13 月直接失败）。规范里这三步是
/// **纯 IEEE 浮点算术**（`fp-evaluation-order` 用 2.1e11 天 + −2^64 ms 的
/// 灾难性抵消钉住求值顺序），因此：
///
/// 1. 每个分量先 `ToInteger`（截断，ES 7.1.4）；
/// 2. 月份进位走整数除法（`ym = y + floor(m/12)`）；
/// 3. 月初的日号由 [`days_from_civil`] 精确给出（任意年份）；
/// 4. `MakeDay`/`MakeDate` 按 float 完成 —— 巨大 `dt` 与 `time` 的抵消是
///    可观察行为，不允许提前 NaN 或钳制；
/// 5. 只有 [`time_clip`] 在最后收口：|t| > 8.64e15 → NaN。
pub(crate) fn time_from_numbers(numbers: &[Component], utc: bool) -> f64 {
    // year 没有缺省：`Date.UTC()` 缺 year 直接 NaN（`UTC/no-arg`）。
    let Some(year_raw) = numbers.first().copied().flatten() else {
        return f64::NAN;
    };
    if !year_raw.is_finite() {
        return f64::NAN;
    }
    let mut year = year_raw.trunc();
    // ES 21.4.1.1：0–99 的年份按 1900 偏移（`-0` 与 `+0` 都算 0）。
    if (0.0..100.0).contains(&year) {
        year += 1900.0;
    }
    let comp = |i: usize, default: f64| -> f64 {
        match numbers.get(i).copied().flatten() {
            Some(v) => v.trunc(),
            None => default,
        }
    };
    let month = comp(1, 0.0); // 缺省 = 一月（0-based）
    let day = comp(2, 1.0); // 缺省 = 1 号
    let hours = comp(3, 0.0);
    let minutes = comp(4, 0.0);
    let seconds = comp(5, 0.0);
    let ms = comp(6, 0.0);
    // MakeDay step 7（参数出域 → 找不到 t）与 MakeTime step 1（非有限 → NaN）：
    // `±∞ as i64` 会饱和成合法下标，把 `Date.UTC(2016, Infinity)` 静默变成
    // 一月，必须显式拦。
    if !(month.is_finite() && day.is_finite())
        || !(hours.is_finite() && minutes.is_finite() && seconds.is_finite() && ms.is_finite())
    {
        return f64::NAN;
    }
    let year_i = year as i64;
    let month_i = month as i64;
    let year_total = year_i + month_i.div_euclid(12);
    let month_index = month_i.rem_euclid(12); // 0..11
    // `YearFromTime` 的取值域是 ±275760；之外"找不到 t" → NaN。
    if !(-275_760..=275_760).contains(&year_total) {
        return f64::NAN;
    }
    // MakeDay step 7–8：月初日号 + (dt − 1)，全部是 float。
    let first_day = days_from_civil(year_total, month_index + 1, 1) as f64;
    let day_number = (first_day + day) - 1.0;
    // MakeTime step 6：分组与规范一致（ECMAScript `+` 左结合）。
    let within_day = ((hours * 3_600_000.0 + minutes * 60_000.0) + seconds * 1000.0) + ms;
    // MakeDate：day × msPerDay + time。
    let wall = day_number * 86_400_000.0 + within_day;
    if utc {
        time_clip(wall)
    } else {
        // 本地分量：wall 是"本地墙钟按 UTC 语义"的值，减去当时的本地偏移。
        time_clip(wall - local_offset_at(wall as i64) as f64)
    }
}

/// `Date.UTC` 的分量版（静态方法由 VM 驱动转换）。
pub(crate) fn utc_from_numbers(numbers: &[Component]) -> f64 {
    time_from_numbers(numbers, true)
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
                    time_clip(n)
                }
            }
        },
        // Two or more: calendar components.
        _ => time_from_components(args, false),
    }
}

/// ES 21.4.1.28 `TimeClip`：非有限或 |time| > 8.64e15 一律 NaN；最后一步
/// `ToIntegerOrInfinity` 把 -0 归一成 +0（`TimeClip_negative_zero` 钉住）。
pub(crate) fn time_clip(time: f64) -> f64 {
    if !time.is_finite() || time.abs() > 8.64e15 {
        return f64::NAN;
    }
    time + 0.0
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
    if !is_date_receiver(this) {
        return Err(RuntimeError::TypeError(format!(
            "Date.prototype.{method} called on an incompatible receiver"
        )));
    }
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

/// ES `thisTimeValue` 的第 1 步：接收者必须真的带 [[DateValue]] 内部槽。
pub fn is_date_receiver(value: &Value) -> bool {
    matches!(value, Value::Object(obj) if obj.borrow().kind() == crate::vm::property::ObjectKind::Date)
}

/// ES `LocalTime` / `UTCTime` 分量（[year, month0, day, weekday, hour, min,
/// sec, ms]）。
///
/// 纯整数实现（[`civil_from_days`]），对 chrono 年域之外的 ES 极端日期
/// （如 275760-09-13 = 8.64e15）也精确 —— 以前这里静默回退到 1970，把
/// `new-value-time-clip` 一族算成小日期。
pub(crate) fn parts(ms: i64, utc: bool) -> Option<(i32, u32, u32, u32, u32, u32, u32, u32)> {
    let offset = if utc { 0 } else { local_offset_at(ms) };
    let local_ms = ms.checked_add(offset)?;
    let days = local_ms.div_euclid(86_400_000);
    let within = local_ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let year = i32::try_from(year).ok()?;
    // 1970-01-01 是星期四（4）。
    let weekday = (days + 4).rem_euclid(7) as u32;
    Some((
        year,
        (month - 1) as u32,
        day as u32,
        weekday,
        (within / 3_600_000) as u32,
        ((within % 3_600_000) / 60_000) as u32,
        ((within % 60_000) / 1000) as u32,
        (within % 1000) as u32,
    ))
}

/// `setTime` 的写入部分（转换由 VM 宿主完成）。
pub(crate) fn date_set_time_number(this: &Value, time: f64) -> Result<Value, RuntimeError> {
    let mut date = as_date(this, "setTime")?;
    date.time_value = time;
    Ok(Value::Number(time))
}

/// `setFullYear(year[, month[, date]])` 的写入部分。
pub(crate) fn date_set_full_year_numbers(
    this: &Value,
    numbers: &[Component],
    current: f64,
) -> Result<Value, RuntimeError> {
    let mut date = as_date(this, "setFullYear")?;
    if current.is_nan() {
        return Ok(Value::Number(f64::NAN));
    }
    let (_, cur_month, cur_day, _, hour, min, sec, ms) =
        parts(current as i64, false).unwrap_or((1970, 0, 1, 0, 0, 0, 0, 0));
    // year 未提供 = ToNumber(undefined) = NaN（time_from_numbers 的 year-None
    // 规则处理）；month / date 未提供 = 保留当前分量。
    let month = numbers
        .get(1)
        .copied()
        .flatten()
        .unwrap_or(cur_month as f64);
    let day = numbers.get(2).copied().flatten().unwrap_or(cur_day as f64);
    let new = time_from_numbers(
        &[
            numbers.first().copied().flatten(),
            Some(month),
            Some(day),
            Some(hour as f64),
            Some(min as f64),
            Some(sec as f64),
            Some(ms as f64),
        ],
        false,
    );
    date.time_value = new;
    Ok(Value::Number(new))
}

/// `setDate` / `setMonth` 的写入部分。
pub(crate) fn date_set_one_component_numbers(
    this: &Value,
    method: &str,
    numbers: &[Component],
    current: f64,
    which: usize,
) -> Result<Value, RuntimeError> {
    let mut date = as_date(this, method)?;
    if current.is_nan() {
        return Ok(Value::Number(f64::NAN));
    }
    let parts_now = parts(current as i64, false).unwrap_or((1970, 0, 1, 0, 0, 0, 0, 0));
    // setMonth(month[, date])：date 未提供 = 保留当前日。
    // setDate(date)：date 未提供已在宿主按 NaN 处理（规范无缺省）。
    let (month, day) = if which == 1 {
        (
            numbers.first().copied().flatten(),
            numbers
                .get(1)
                .copied()
                .flatten()
                .or(Some(parts_now.2 as f64)),
        )
    } else {
        (
            Some(parts_now.1 as f64),
            numbers.first().copied().flatten(),
        )
    };
    let new = time_from_components(
        &[
            Value::Number(parts_now.0 as f64),
            month.map(Value::Number).unwrap_or(Value::Undefined),
            day.map(Value::Number).unwrap_or(Value::Undefined),
            Value::Number(parts_now.4 as f64),
            Value::Number(parts_now.5 as f64),
            Value::Number(parts_now.6 as f64),
            Value::Number(parts_now.7 as f64),
        ],
        false,
    );
    date.time_value = new;
    Ok(Value::Number(new))
}

/// `setHours` / `setMinutes` / … 的写入部分。
pub(crate) fn date_set_parts_numbers(
    this: &Value,
    method: &str,
    numbers: &[Component],
    current: f64,
    start: usize,
    utc: bool,
) -> Result<Value, RuntimeError> {
    let mut date = as_date(this, method)?;
    if current.is_nan() {
        return Ok(Value::Number(f64::NAN));
    }
    let (year, month, day, _, hour, min, sec, ms) =
        parts(current as i64, utc).unwrap_or((1970, 0, 1, 0, 0, 0, 0, 0));
    // 未提供的分量保留当前值（MinFromTime(t) 等）；提供的按 ToNumber 生效。
    let mut components: Vec<Component> = [
        Some(year as f64),
        Some(month as f64),
        Some(day as f64),
        Some(hour as f64),
        Some(min as f64),
        Some(sec as f64),
        Some(ms as f64),
    ]
    .to_vec();
    for (offset, value) in numbers.iter().enumerate() {
        // None = 未提供 = 保留当前分量（MinFromTime(t) 等）。
        components[start + offset] = value.map(Some).unwrap_or(components[start + offset]);
    }
    let new = time_from_numbers(&components, utc);
    date.time_value = new;
    Ok(Value::Number(new))
}

/// `Date.parse` 的字符串部分（ToString 由 VM 宿主完成）。
pub(crate) fn date_parse_text(text: &str) -> f64 {
    parse_date_string(text).unwrap_or(f64::NAN)
}

pub(crate) fn date_value(this: &Value, method: &str) -> Result<f64, RuntimeError> {
    Ok(as_date(this, method)?.time_value)
}

/// `Date.prototype.valueOf`：[[DateValue]] 原样返回。
pub(crate) fn date_value_of(this: &Value) -> Result<Value, RuntimeError> {
    Ok(Value::Number(date_value(this, "valueOf")?))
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
