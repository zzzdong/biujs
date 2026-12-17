//! B9：`TypedArray.from` / `of` 的 `@@species` 与元素转换语义。
//!
//! 这些断言钉住本批修掉的根因：实例由 `@@species` 决定、元素写入前要走
//! 可重入的 `ToNumber`（`Symbol` 抛 TypeError、用户的 `valueOf` 会跑）、
//! 自定义构造器返回的结果必须是长度足够的 TypedArray。

use crate::helpers::{eval_bool, eval_number};

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}

#[test]
fn from_uses_the_species_constructor() {
    assert_bool(
        r#"
        class MyArray extends Uint8Array {}
        var result = Uint8Array.from.call(MyArray, [1, 2, 3]);
        result instanceof MyArray && result.length === 3 && result[0] === 1
        "#,
        true,
    );
    // `@@species` 为 undefined / null → 用 `this` 本身。
    assert_bool(
        r#"
        class MyArray extends Uint8Array {
          static get [Symbol.species]() { return undefined; }
        }
        var result = Uint8Array.from.call(MyArray, [1, 2]);
        result instanceof MyArray
        "#,
        true,
    );
}

#[test]
fn from_rejects_a_species_that_is_not_a_constructor() {
    assert_bool(
        r#"
        (function () {
          class MyArray extends Uint8Array {
            static get [Symbol.species]() { return 1; }
          }
          try { Uint8Array.from.call(MyArray, [1]); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn from_rejects_a_result_that_is_not_a_typed_array() {
    assert_bool(
        r#"
        (function () {
          function Fake() { return {}; }
          Fake[Symbol.species] = Fake;
          try { Uint8Array.from.call(Fake, [1]); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn from_rejects_a_result_that_is_too_short() {
    assert_bool(
        r#"
        (function () {
          function Short() { return new Uint8Array(0); }
          Short[Symbol.species] = Short;
          try { Uint8Array.from.call(Short, [1, 2, 3]); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn from_converts_elements_with_to_number() {
    // 元素的 valueOf 会跑，且只跑一次。
    assert_bool(
        r#"
        var calls = 0;
        var source = { 0: { valueOf: function () { calls += 1; return 7; } }, length: 1 };
        var ta = Uint8Array.from(source);
        calls === 1 && ta[0] === 7
        "#,
        true,
    );
    // 元素是 Symbol → TypeError。
    assert_bool(
        r#"
        (function () {
          try { Uint8Array.from([Symbol("x")]); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn from_propagates_a_throwing_length() {
    assert_bool(
        r#"
        (function () {
          var source = { length: { valueOf: function () { throw new Error("boom"); } } };
          try { Uint8Array.from(source); return false; }
          catch (e) { return e.message === "boom"; }
        })()
        "#,
        true,
    );
}

#[test]
fn of_converts_elements_with_to_number() {
    assert_bool(
        r#"
        var calls = 0;
        var ta = Uint8Array.of({ valueOf: function () { calls += 1; return 3; } });
        calls === 1 && ta[0] === 3
        "#,
        true,
    );
    assert_bool(
        r#"
        (function () {
          try { Uint8Array.of(Symbol("x")); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn of_uses_the_species_constructor() {
    assert_bool(
        r#"
        class MyArray extends Uint8Array {}
        var result = Uint8Array.of.call(MyArray, 1, 2);
        result instanceof MyArray && result.length === 2
        "#,
        true,
    );
}

#[test]
fn from_and_of_keep_the_array_length() {
    assert_eq!(eval_number("Uint8Array.from([1, 2, 3]).length"), 3.0);
    assert_eq!(eval_number("Uint8Array.of(1, 2).length"), 2.0);
}
