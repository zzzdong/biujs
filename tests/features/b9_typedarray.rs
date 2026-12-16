//! B9：TypedArray 构造器的参数转换顺序与元素 ToNumber。
//!
//! 这些断言钉住本批修掉的根因：byteOffset / length 走 VM 侧 ToIndex、
//! array-like 源的 `Get(length)` + 逐元素 `Get`/`ToNumber`、迭代器元素的
//! `ToNumber`、`@@iterator` 存在但不可调用要 TypeError。

use crate::helpers::{eval_bool, eval_number};

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}

#[test]
fn concrete_constructors_have_length_three() {
    assert_eq!(eval_number("Uint8Array.length"), 3.0);
    assert_eq!(eval_number("Float64Array.length"), 3.0);
}

#[test]
fn byte_offset_is_converted_with_to_index() {
    assert_bool(
        r#"
        var ab = new ArrayBuffer(42);
        var sample = new Float64Array(ab, 8);
        sample.byteOffset === 8
        "#,
        true,
    );
    // 负数 / 非整数倍 → RangeError。
    assert_bool(
        r#"
        (function () {
          var ab = new ArrayBuffer(42);
          try { new Float64Array(ab, -1); return false; }
          catch (e) { return e instanceof RangeError; }
        })()
        "#,
        true,
    );
    assert_bool(
        r#"
        (function () {
          var ab = new ArrayBuffer(42);
          try { new Float64Array(ab, 3); return false; }
          catch (e) { return e instanceof RangeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn byte_offset_conversion_runs_user_code() {
    // byteOffset 的 ToNumber 可观察（valueOf 会跑）。
    assert_bool(
        r#"
        var calls = 0;
        var offset = { valueOf: function () { calls += 1; return 8; } };
        var ab = new ArrayBuffer(42);
        var sample = new Float64Array(ab, offset);
        calls === 1 && sample.byteOffset === 8
        "#,
        true,
    );
    // Symbol → TypeError。
    assert_bool(
        r#"
        (function () {
          var ab = new ArrayBuffer(42);
          try { new Float64Array(ab, Symbol("x")); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn array_like_source_reads_length_and_elements_through_get() {
    // length 是 accessor（会执行），元素也要走 [[Get]]。
    assert_bool(
        r#"
        var log = [];
        var source = { get length() { log.push("length"); return 2; } };
        source[0] = 1;
        source[1] = 2;
        var ta = new Uint8Array(source);
        log.join(",") === "length" && ta.length === 2 && ta[0] === 1 && ta[1] === 2
        "#,
        true,
    );
    // length 的 getter 抛错 → 原样传播。
    assert_bool(
        r#"
        (function () {
          var source = { get length() { throw new Error("boom"); } };
          try { new Uint8Array(source); return false; }
          catch (e) { return e.message === "boom"; }
        })()
        "#,
        true,
    );
}

#[test]
fn elements_are_converted_with_to_number() {
    // 元素的 valueOf 会跑，且只跑一次。
    assert_bool(
        r#"
        var calls = 0;
        var source = { 0: { valueOf: function () { calls += 1; return 7; } }, length: 1 };
        var ta = new Uint8Array(source);
        calls === 1 && ta[0] === 7
        "#,
        true,
    );
    // 元素是 Symbol → TypeError。
    assert_bool(
        r#"
        (function () {
          var source = { 0: Symbol("x"), length: 1 };
          try { new Uint8Array(source); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn a_non_callable_iterator_is_a_type_error() {
    assert_bool(
        r#"
        (function () {
          var source = { length: 0, [Symbol.iterator]: 1 };
          try { new Uint8Array(source); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn iterable_elements_are_converted_with_to_number() {
    assert_bool(
        r#"
        var calls = 0;
        var iterable = {
          [Symbol.iterator]: function () {
            var done = false;
            return { next: function () {
              if (done) return { value: undefined, done: true };
              done = true;
              return { value: { valueOf: function () { calls += 1; return 5; } }, done: false };
            } };
          }
        };
        var ta = new Uint8Array(iterable);
        calls === 1 && ta.length === 1 && ta[0] === 5
        "#,
        true,
    );
}
