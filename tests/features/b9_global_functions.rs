//! B9：全局 parseInt / parseFloat / URI 函数的转换与码元语义。

use crate::helpers::{eval_bool, eval_number, eval_string};

#[test]
fn parse_int_uses_to_int32_radix_and_js_whitespace() {
    assert_eq!(eval_number("parseInt('11', 4294967298)"), 3.0);
    assert_eq!(eval_number("parseInt('11', 4294967296)"), 11.0);
    assert_eq!(eval_number("parseInt('11', NaN)"), 11.0);
    assert_eq!(eval_number("parseInt('11', undefined)"), 11.0);
    assert_eq!(eval_number("parseInt('\\uFEFF11')"), 11.0);
    assert!(eval_bool("Number.isNaN(parseInt('\\u008511'))"));
}

#[test]
fn parse_float_rejects_lowercase_infinity() {
    assert!(eval_bool("Number.isNaN(parseFloat('infinity'))"));
    assert!(eval_bool("parseFloat('Infinity') === Infinity"));
    assert_eq!(eval_number("parseFloat('1e2x')"), 100.0);
    assert!(eval_bool("Number.isNaN(parseFloat('.x'))"));
    assert_eq!(eval_number("parseFloat('\\uFEFF3.5')"), 3.5);
}

#[test]
fn uri_lengths_and_argument_coercion() {
    assert_eq!(eval_number("encodeURI.length"), 1.0);
    assert_eq!(eval_number("decodeURI.length"), 1.0);
    assert_eq!(eval_string("encodeURI({toString: function () { return '^'; }})"), "%5E");
    assert_eq!(
        eval_string("decodeURI({toString: function () { return '%5E'; }})"),
        "^"
    );
}

#[test]
fn uri_encoding_and_decoding_semantics() {
    assert_eq!(eval_string("encodeURI(';,/?:@&=+$#')"), ";,/?:@&=+$#");
    assert_eq!(eval_string("decodeURI('%3B')"), "%3B");
    assert_eq!(eval_string("decodeURI('%2f%2F')"), "%2f%2F");
    assert_eq!(eval_string("decodeURI('%D0%AE')"), "Ю");
    assert_eq!(eval_string("decodeURI('%23%20')"), "%23 ");
    assert_eq!(eval_string("decodeURIComponent('%23%2F')"), "#/");
    assert_eq!(eval_number("decodeURI(String.fromCharCode(0xD800)).charCodeAt(0)"), 0xD800 as f64);
    assert_bool(
        "(function () { try { encodeURI(String.fromCharCode(0xD800)); return false; } \
         catch (e) { return e instanceof URIError; } })()",
        true,
    );
    assert_bool(
        "(function () { try { decodeURI('%C0%AF'); return false; } \
         catch (e) { return e instanceof URIError; } })()",
        true,
    );
}

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}
