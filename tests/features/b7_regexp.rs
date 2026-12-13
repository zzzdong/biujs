//! B7：RegExp JS→Rust 翻译层（主计划 §9）。

use crate::helpers::{eval_bool, eval_js, eval_string};

#[test]
fn acceptance_probe() {
    assert!(eval_bool("/./.test(\"a\")"));
    assert!(eval_bool("/[^a]/.test(\"b\")"));
    assert!(eval_bool("/\\D/.test(\"x\")"));
    assert!(!eval_bool("/\\d/.test(\"٥\")"));
    assert!(eval_bool("/\\s/.test(\"\\uFEFF\")"));
    assert!(eval_bool("/^b$/m.test(\"a\\nb\")"));
    assert_eq!(
        eval_string("(function(){ try { new RegExp('['); return 'no' } catch (e) { return e.name } })()"),
        "SyntaxError"
    );
}

#[test]
fn dot_and_dot_all() {
    assert!(!eval_bool("/./.test(\"\\n\")"));
    assert!(eval_bool("/./s.test(\"\\n\")"));
}

#[test]
fn ascii_shorthands() {
    assert!(eval_bool("/\\w/.test(\"A\")"));
    assert!(!eval_bool("/\\w/.test(\"é\")"));
    assert!(eval_bool("/\\W/.test(\"é\")"));
    assert!(eval_bool("/\\S/.test(\"x\")"));
}

#[test]
fn unsupported_syntax_throws_syntax_error() {
    for pattern in [r"\1", r"(?=a)", r"(?<n>a)", r"\p{L}", r"\uD800"] {
        let script = format!(
            "(function(){{ try {{ new RegExp({:?}); return 'no' }} catch (e) {{ return e.name }} }})()",
            pattern
        );
        assert_eq!(eval_string(&script), "SyntaxError", "pattern={pattern}");
    }
}

#[test]
fn regexp_literal_early_error() {
    // 字面量在编译期被拒绝，整个脚本都不执行。
    assert!(
        eval_js("var marker = 1; /(?=a)/;").is_err(),
        "不支持的语法应触发 Early Error"
    );
    // 同样的模式走构造器是在运行时抛 SyntaxError。
    assert_eq!(
        eval_string("(function(){ try { new RegExp('(?<=a)'); return 'no' } catch (e) { return e.name } })()"),
        "SyntaxError"
    );
}

#[test]
fn global_and_sticky_still_work() {
    assert_eq!(
        eval_string("'a1b2'.match(/\\d/g).join(',')"),
        "1,2"
    );
    assert!(eval_bool("(function(){ var re=/a/g; re.lastIndex=2; return !re.test('ba') && re.lastIndex===0 })()"));
}

#[test]
fn escapes_are_normalised() {
    assert!(eval_bool("/\\x41/.test('A')"));
    assert!(eval_bool("/\\u0061/.test('a')"));
    assert!(eval_bool("/\\cA/.test('\\x01')"));
    assert!(eval_bool("/\\0/.test('\\x00')"));
}
