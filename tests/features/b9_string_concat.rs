//! B9：字符串 `+` 拼接的 WTF-8 语义与字节级快路径。
//!
//! 拼接优化把两段 WTF-8 直接按字节接起来（`append_wtf8`），所以必须钉住
//! 代理位的边界情况：高位代理 + 低位代理要**合并**成一个码点，不能变成
//! 两个孤立代理。

use crate::helpers::{eval_bool, eval_number};

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}

#[test]
fn lone_surrogates_survive_concatenation() {
    assert_bool(
        r#"
        var s = String.fromCharCode(0xD800) + "x";
        s.length === 2 && s.charCodeAt(0) === 0xD800 && s.charCodeAt(1) === 0x78
        "#,
        true,
    );
    assert_bool(
        r#"
        var s = "x" + String.fromCharCode(0xDC00);
        s.length === 2 && s.charCodeAt(0) === 0x78 && s.charCodeAt(1) === 0xDC00
        "#,
        true,
    );
}

#[test]
fn surrogate_pairs_are_not_split_by_concatenation() {
    // `String.fromCharCode` 不合并代理对（它只是逐码元追加），所以两个孤立
    // 代理拼接后仍是两个码元 —— 这是规范行为，不是 bug。
    assert_bool(
        r#"
        var s = String.fromCharCode(0xD83D) + String.fromCharCode(0xDE00);
        s.length === 2 && s.charCodeAt(0) === 0xD83D && s.charCodeAt(1) === 0xDE00
        "#,
        true,
    );
    // 字面量里的代理对（两个码元）+ 低位代理：三个码元都在，不能被"吃掉"。
    assert_bool(
        r#"
        var pair = "\uD83D\uDE00";
        var s = pair + String.fromCharCode(0xDC00);
        s.length === 3 && s.charCodeAt(0) === 0xD83D && s.charCodeAt(1) === 0xDE00 &&
          s.charCodeAt(2) === 0xDC00
        "#,
        true,
    );
    // 完整代理对（两码元）+ 低位代理的**合并**边界：低位代理仍是独立码元。
    assert_bool(
        r#"
        var s = String.fromCharCode(0xD83D) + String.fromCharCode(0xDC00);
        s.length === 2 && s.charCodeAt(0) === 0xD83D && s.charCodeAt(1) === 0xDC00
        "#,
        true,
    );
}

#[test]
fn concatenation_with_non_strings_follows_to_primitive() {
    assert_bool(
        r#"
        var calls = 0;
        var o = { valueOf: function () { calls += 1; return 3; } };
        var s = "n=" + o;
        calls === 1 && s === "n=3"
        "#,
        true,
    );
    assert_bool(
        r#"
        (function () {
          try { return "x" + Symbol("s") === false; } catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn repeated_concatenation_keeps_content() {
    let value = eval_number(
        r#"
        (function () {
          var s = "";
          for (var i = 0; i < 100; i++) { s = s + "ab"; }
          return s.length;
        })()
        "#,
    );
    assert_eq!(value, 200.0);
}
