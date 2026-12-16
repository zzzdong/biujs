//! B9：TypedArray 的 `[[DefineOwnProperty]]` 与描述符字段存在性。
//!
//! 这些断言钉住本批引入的架构点：描述符的**字段存在性**是一等信息
//! （`PartialPropertyDescriptor`），普通对象用"缺失 = 不修改"，而整数索引
//! exotic 对象（TypedArray）用"缺失 = 保持元素当前属性"。

use crate::helpers::{eval_bool, eval_number};

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}

#[test]
fn define_property_with_only_a_value_writes_the_element() {
    // `{value: 1}` 的 writable / enumerable / configurable 都**缺失**，
    // 但元素仍然可写 / 可枚举 / 可配置。
    assert_bool(
        r#"
        var ta = new Uint8Array([42, 42]);
        Reflect.defineProperty(ta, "0", { value: 1 });
        ta[0] === 1
        "#,
        true,
    );
    assert_bool(
        r#"
        var ta = new Uint8Array([42, 42]);
        Reflect.defineProperty(ta, "0", { value: 1 });
        var d = Object.getOwnPropertyDescriptor(ta, "0");
        d.writable === true && d.enumerable === true && d.configurable === true
        "#,
        true,
    );
}

#[test]
fn define_property_rejects_explicitly_false_attributes() {
    // 显式 false 的字段 → 拒绝（返回 false），元素不变。
    for field in ["writable", "enumerable", "configurable"] {
        let script = format!(
            r#"
            var ta = new Uint8Array([42]);
            var ok = Reflect.defineProperty(ta, "0", {{ value: 8, {field}: false }});
            ok === false && ta[0] === 42
            "#
        );
        assert_bool(&script, true);
    }
}

#[test]
fn define_property_rejects_accessor_descriptors() {
    assert_bool(
        r#"
        var ta = new Uint8Array([42]);
        Reflect.defineProperty(ta, "0", { get: function () { return 1; } }) === false &&
          ta[0] === 42
        "#,
        true,
    );
    assert_bool(
        r#"
        var ta = new Uint8Array([42]);
        Reflect.defineProperty(ta, "0", { set: function () {} }) === false && ta[0] === 42
        "#,
        true,
    );
}

#[test]
fn define_property_rejects_out_of_range_and_non_integer_keys() {
    // 越界的整数索引 → false（不是普通属性）。
    assert_bool(
        r#"
        var ta = new Uint8Array([42, 43]);
        Reflect.defineProperty(ta, "2", { value: 8 }) === false
        "#,
        true,
    );
    // 非整数索引 → false。
    assert_bool(
        r#"
        var ta = new Uint8Array([42, 43]);
        Reflect.defineProperty(ta, "0.1", { value: 8 }) === false
        "#,
        true,
    );
    // 负数索引 → false。
    assert_bool(
        r#"
        var ta = new Uint8Array([42, 43]);
        Reflect.defineProperty(ta, "-1", { value: 8 }) === false
        "#,
        true,
    );
}

#[test]
fn reflect_set_writes_through_the_integer_indexed_path() {
    // `Reflect.set` 走 `CreateDataProperty` → `[[DefineOwnProperty]]`；
    // 元素必须真的被写进去（之前完整描述符路径漏了整数索引规则）。
    assert_bool(
        r#"
        var ta = new Float64Array([42, 43]);
        Reflect.set(ta, 0, 7) === true && ta[0] === 7
        "#,
        true,
    );
}

#[test]
fn callbacks_see_values_changed_during_the_iteration() {
    // 回调期间改的元素值，下一次迭代要能读到新值。
    assert_bool(
        r#"
        var ta = new Float64Array([1, 2, 3]);
        var seen = [];
        ta.every(function (v, i) {
          seen.push(v);
          if (i === 0) { ta[1] = 42; }
          return true;
        });
        seen.length === 3 && seen[1] === 42
        "#,
        true,
    );
}

#[test]
fn ordinary_objects_keep_the_missing_field_means_unchanged_rule() {
    // 普通对象的重定义规则：缺失的字段 = 不修改 —— 这条不能被整数索引的
    // "字段存在性"机制带偏。
    assert_bool(
        r#"
        var o = {};
        Object.defineProperty(o, "x", { value: 1, writable: true, enumerable: true, configurable: true });
        Object.defineProperty(o, "x", { value: 2 });
        o.x === 2 &&
          Object.getOwnPropertyDescriptor(o, "x").writable === true &&
          Object.getOwnPropertyDescriptor(o, "x").enumerable === true &&
          Object.getOwnPropertyDescriptor(o, "x").configurable === true
        "#,
        true,
    );
    // accessor 描述符不能与数据字段混用。
    assert_bool(
        r#"
        (function () {
          try { Object.defineProperty({}, "x", { get: function () {}, value: 1 }); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn concrete_constructors_report_length_three() {
    assert_eq!(eval_number("Uint8Array.length"), 3.0);
    assert_eq!(eval_number("Float64Array.length"), 3.0);
    assert_eq!(eval_number("Uint8ClampedArray.length"), 3.0);
}
