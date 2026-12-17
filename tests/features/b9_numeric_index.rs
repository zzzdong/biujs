//! B9：数值索引键的判定与整数索引 exotic 对象的 `[[Get]]` / `[[Set]]`。
//!
//! 这些断言钉住本批的两个架构点：
//!
//! * `PropertyKey` 在构造时就把"是不是数值索引"（`CanonicalNumericIndexString`）
//!   编码进键里（`NumericIndex` 变体），所以判定**不需要堆** —— 整数索引
//!   exotic 对象（TypedArray）的内部方法拿不到堆也能判。
//! * `[[Get]]` / `[[HasProperty]]` / `[[Set]]` 对数值索引键**不查原型链**
//!   （原型上的 getter / setter 因此不可达），而 `[[GetOwnProperty]]` 只把
//!   有效整数索引当自有属性。

use crate::helpers::{eval_bool, eval_number};

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}

#[test]
fn numeric_index_keys_are_recognised() {
    // `"1.0"` 是数值索引（`CanonicalNumericIndexString` = 1）但不是数组索引；
    // `"0.1"` 是数值索引但不是有效整数索引；`"x"` 不是数值索引。
    assert_bool(
        r#"
        var ta = new Uint8Array([1, 2]);
        // "1.0" → 元素 1（数值索引 1）
        ta["1.0"] === 2
        "#,
        true,
    );
    assert_bool(
        r#"
        var ta = new Uint8Array([1, 2]);
        // "0.1" 不是有效整数索引 → undefined
        ta["0.1"] === undefined
        "#,
        true,
    );
    assert_bool(
        r#"
        var ta = new Uint8Array([1, 2]);
        ta["x"] === undefined
        "#,
        true,
    );
}

#[test]
fn numeric_index_reads_do_not_reach_the_prototype_getter() {
    assert_bool(
        r#"
        var reached = false;
        Object.defineProperty(Uint8Array.prototype, "1.1", {
          get: function () { reached = true; return 42; },
          configurable: true
        });
        var ta = new Uint8Array([1, 2]);
        var v = ta["1.1"];
        delete Uint8Array.prototype["1.1"];
        v === undefined && reached === false
        "#,
        true,
    );
    assert_bool(
        r#"
        var reached = false;
        Object.defineProperty(Uint8Array.prototype, "5", {
          get: function () { reached = true; return 42; },
          configurable: true
        });
        var ta = new Uint8Array([1, 2]);
        var v = ta["5"];
        delete Uint8Array.prototype["5"];
        v === undefined && reached === false
        "#,
        true,
    );
}

#[test]
fn numeric_index_writes_do_not_reach_the_prototype_setter() {
    assert_bool(
        r#"
        var reached = false;
        Object.defineProperty(Uint8Array.prototype, "1.1", {
          set: function () { reached = true; },
          configurable: true
        });
        var ta = new Uint8Array([1, 2]);
        ta["1.1"] = 9;
        delete Uint8Array.prototype["1.1"];
        reached === false
        "#,
        true,
    );
}

#[test]
fn has_property_on_a_numeric_index_ignores_the_prototype_chain() {
    assert_bool(
        r#"
        Object.defineProperty(Uint8Array.prototype, "1.1", {
          value: 42,
          configurable: true
        });
        var ta = new Uint8Array([1, 2]);
        var has = ("1.1" in ta);
        delete Uint8Array.prototype["1.1"];
        has === false
        "#,
        true,
    );
}

#[test]
fn get_own_property_only_sees_valid_integer_indices() {
    assert_bool(
        r#"
        var ta = new Uint8Array([1, 2]);
        Object.getOwnPropertyDescriptor(ta, "0") !== undefined &&
          // "1.0" 是数值索引 1 → 有效整数索引 → 是自有属性
          Object.getOwnPropertyDescriptor(ta, "1.0") !== undefined &&
          Object.getOwnPropertyDescriptor(ta, "1.0").value === 2 &&
          Object.getOwnPropertyDescriptor(ta, "0.1") === undefined &&
          Object.getOwnPropertyDescriptor(ta, "5") === undefined
        "#,
        true,
    );
}

#[test]
fn ordinary_objects_keep_their_string_keys() {
    // 数值索引变体只影响整数索引 exotic 对象；普通对象上 "1.0" 就是
    // 一个普通字符串键。
    assert_bool(
        r#"
        var o = {};
        o["1.0"] = 7;
        o["1.0"] === 7 && Object.keys(o)[0] === "1.0"
        "#,
        true,
    );
    assert_eq!(eval_number("(function () { var o = {}; o['1.0'] = 7; return o['1.0']; })()"), 7.0);
}

#[test]
fn reflect_set_answers_false_when_the_receiver_refuses() {
    // 步骤 2 在 receiver 上定义属性失败 → `Reflect.set` 答 false（不抛）。
    assert_bool(
        r#"
        var target = new Uint8Array([0]);
        var receiver = Object.preventExtensions({});
        Reflect.set(target, 0, 5, receiver) === false
        "#,
        true,
    );
    // receiver 是普通对象 → 属性被创建。
    assert_bool(
        r#"
        var target = new Uint8Array([0]);
        var receiver = {};
        Reflect.set(target, 0, 5, receiver) === true && receiver[0] === 5 && target[0] === 0
        "#,
        true,
    );
}
