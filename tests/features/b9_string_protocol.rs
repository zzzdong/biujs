//! B9：String 协议方法的求值顺序与 WTF-8 保真。
//!
//! 这些断言钉住的是之前依赖 lossy UTF-8 转换、或把参数转换推迟到匹配循环
//! 内部的可观察行为：`replace` 的非函数替换值必须先于查找转换，String 协议
//! 方法的 `this` / 参数转换必须走可重入的 ToString，且孤立代理位不能丢。

use crate::helpers::{eval_bool, eval_string};

#[test]
fn pad_start_and_pad_end_convert_arguments_in_spec_order() {
    let log = eval_string(
        r#"
        (function () {
          var log = "";
          function observer(name, string, value) {
            return {
              toString: function () { log += "|toString:" + name; return string; },
              valueOf: function () { log += "|valueOf:" + name; return value; }
            };
          }
          var receiver = observer("receiver", {}, "abc");
          var fillString = observer("fillString", {}, "def");
          var maxLength = observer("maxLength", 11, {});
          var result = String.prototype.padStart.call(receiver, maxLength, fillString);
          return result + ":" + log;
        })()
        "#,
    );
    assert_eq!(
        log,
        "defdefdeabc:|toString:receiver|valueOf:receiver|valueOf:maxLength\
         |toString:maxLength|toString:fillString|valueOf:fillString"
    );
}

#[test]
fn replace_converts_non_callable_replacement_before_searching() {
    assert_bool(
        r#"
        var calls = 0;
        var replaceValue = { toString: function () { calls += 1; return "b"; } };
        var out = "".replace("a", replaceValue);
        out === "" && calls === 1
        "#,
        true,
    );
    assert_bool(
        r#"
        var calls = 0;
        var re = /$/;
        var old = re.toString.bind(re);
        re.toString = function () { calls += 1; return old(); };
        "".replace("a", re) === "" && calls === 1
        "#,
        true,
    );
}

#[test]
fn split_uses_sticky_anchored_matching_and_js_empty_classes() {
    assert_bool(r#""x".split(/^/).length === 1 && "x".split(/^/)[0] === "x""#, true);
    assert_bool(r#""x".split(/$/).length === 1 && "x".split(/$/)[0] === "x""#, true);
    assert_bool(r#""x".split(/[]/).length === 1"#, true);
    assert_bool(r#""x".split(/[^]/).join(",") === ",""#, true);
    // Annex B identity escapes in non-unicode mode.
    assert_bool(r#""x".split(/\k<x>/).length === 1"#, true);
    assert_bool(r#""x".split(/\x/).length === 2"#, true);
}

#[test]
fn string_protocol_methods_preserve_lone_surrogates() {
    assert_bool(
        r#""\uD800x".replace("x", "y").charCodeAt(0) === 0xD800"#,
        true,
    );
    assert_bool(
        r#""\uD800,\uDC00".split(",")[1].charCodeAt(0) === 0xDC00"#,
        true,
    );
    assert_bool(
        r#""\uD800".padStart(2, "\uDC00").charCodeAt(0) === 0xDC00"#,
        true,
    );
    assert_bool(
        r#""\uD800".repeat(2).charCodeAt(1) === 0xD800"#,
        true,
    );
    assert_bool(r#""\uD800abc".slice(1) === "abc""#, true);
}

#[test]
fn string_protocol_methods_use_getmethod_and_literal_fallback_semantics() {
    // GetMethod treats null like undefined.  String.match/search then fall
    // back to RegExpCreate, while replace/split use a literal string search.
    assert_bool(
        r#"
        var r = { toString: function () { return "\\d"; } };
        r[Symbol.match] = null;
        "abc".match(r) === null && "ab3c".match(r)[0] === "3"
        "#,
        true,
    );
    assert_bool(r#""a,b,c".replace(",", "X") === "aXb,c""#, true);
    assert_bool(r#""a,b,c".replaceAll(",", "X") === "aXbXc""#, true);
}

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}
