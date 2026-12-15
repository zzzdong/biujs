//! B9：Date 的可观察转换顺序、getter 语义与 TimeClip。
//!
//! 这些断言钉住之前整族失败的行为：分量 setter 的 ToNumber 次数与顺序、
//! 接收者校验先于实参转换、[[DateValue]] 先读后转换、缺省实参 = NaN、
//! 以及超范围结果的 TimeClip（NaN，不是 RangeError）。

use crate::helpers::{eval_bool, eval_number, eval_string};

#[test]
fn get_time_returns_the_whole_time_value() {
    // 之前 `getTime` 只返回毫秒分量（index 8 落到 components.7）。
    assert_eq!(eval_number("new Date(1467331200543).getTime()"), 1467331200543.0);
    assert_eq!(eval_number("new Date(1467331200543).valueOf()"), 1467331200543.0);
    assert_eq!(
        eval_number("new Date(2016, 6, 1).getTime()"),
        eval_number("new Date(2016, 6, 1).valueOf()")
    );
}

#[test]
fn setters_convert_arguments_in_spec_order_and_count() {
    // ES 21.4.4.x：每个实参恰好 ToNumber 一次，顺序从左到右。
    assert_bool(
        r#"
        var log = "";
        function probe(name, value) {
          return { valueOf: function () { log += name; return value; } };
        }
        var d = new Date(2016, 6, 1, 12, 30, 30, 500);
        d.setHours(probe("h", 13), probe("m", 45), probe("s", 0), probe("ms", 0));
        log === "hmsms"
        "#,
        true,
    );
    // 缺省实参 = ToNumber(undefined) = NaN ⇒ 整个结果 NaN。
    assert_bool("Number.isNaN(new Date(2016, 6).setHours())", true);
    assert_bool("Number.isNaN(new Date(2016, 6).setMinutes())", true);
    assert_bool("Number.isNaN(new Date(2016, 6).setSeconds())", true);
    assert_bool("Number.isNaN(new Date(2016, 6).setMilliseconds())", true);
    assert_bool("Number.isNaN(new Date(2016, 6).setMonth())", true);
}

#[test]
fn receiver_validation_precedes_argument_coercion() {
    // this-value-non-date / this-value-non-object：第 1 步 thisTimeValue 先抛，
    // 带抛错 valueOf 的实参不能先被转换。
    assert_bool(
        r#"
        var converted = false;
        var arg = { valueOf: function () { converted = true; return 0; } };
        var thrown = false;
        try { Date.prototype.setHours.call({}, arg); } catch (e) { thrown = e instanceof TypeError; }
        thrown && !converted
        "#,
        true,
    );
    assert_bool(
        r#"
        var converted = false;
        var arg = { valueOf: function () { converted = true; return 0; } };
        var thrown = false;
        try { Date.prototype.setDate.call(null, arg); } catch (e) { thrown = e instanceof TypeError; }
        thrown && !converted
        "#,
        true,
    );
}

#[test]
fn date_value_is_read_before_arguments_are_converted() {
    // date-value-read-before-tonumber：valueOf 内部改写 [[DateValue]]
    // 不影响本次结果（第 3 步读 t，第 4 步起才转换）。
    assert_bool(
        r#"
        var dt = new Date(0);
        var value = { valueOf: function () { dt.setTime(NaN); return 1; } };
        var result = dt.setHours(value);
        !Number.isNaN(result) && result === dt.getTime() && dt.getHours() === 1
        "#,
        true,
    );
    assert_bool(
        r#"
        var dt = new Date(0);
        var value = { valueOf: function () { dt.setTime(NaN); return 1; } };
        var result = dt.setMilliseconds(value);
        !Number.isNaN(result) && result === dt.getTime()
        "#,
        true,
    );
}

#[test]
fn component_boundaries_roll_over_instead_of_clamping() {
    // setDate(0) 是上个月最后一天、setMonth(12) 是次年一月、setHours(25) 是次日。
    assert_eq!(
        eval_number("new Date(2016, 6, 1).setDate(0)"),
        eval_number("new Date(2016, 5, 30).getTime()")
    );
    assert_eq!(
        eval_number("new Date(2016, 6).setMonth(12)"),
        eval_number("new Date(2017, 0).getTime()")
    );
    assert_eq!(
        eval_number("new Date(2016, 6, 1, 10).setHours(25)"),
        eval_number("new Date(2016, 6, 2, 1).getTime()")
    );
}

#[test]
fn constructor_components_roll_over_and_time_clips() {
    assert_eq!(
        eval_number("new Date(2016, 5, 31).getTime()"),
        eval_number("new Date(2016, 6, 1).getTime()")
    );
    // TimeClip：±8.64e15 之外是 NaN。
    assert_bool("Number.isNaN(new Date(8.64e15 + 1).getTime())", true);
    assert_bool("Number.isNaN(new Date(8.64e15).setHours(24))", true);
    assert_eq!(eval_number("new Date(8.64e15).getTime()"), 8.64e15);
}

#[test]
fn date_length_and_parse_use_reentrant_tostring() {
    assert_eq!(eval_number("Date.length"), 7.0);
    assert_eq!(eval_number("Date.parse.length"), 1.0);
    assert_eq!(eval_number("Date.UTC.length"), 7.0);
    // Date.parse 的参数 ToString 可跑用户代码。
    assert_bool(
        r#"
        var seen = "";
        var value = { toString: function () { seen += "t"; return "1970-01-01T00:00:00.001Z"; } };
        Date.parse(value) === 1 && seen === "t"
        "#,
        true,
    );
    assert_eq!(eval_string("new Date(0).toISOString()"), "1970-01-01T00:00:00.000Z");
}

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}
