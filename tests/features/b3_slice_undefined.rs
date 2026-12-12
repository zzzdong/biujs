//! B3：`slice` 的显式 `undefined` 与省略参数同义（审查 §3.3）。
//!
//! `args.len() < 2` 会把显式传入的 `undefined` 交给 ToNumber → 0，得到空串 /
//! 空数组；ES 21.1.3.25 / 22.1.3.22 要求直接取 `len`。

use crate::helpers::{eval_string, eval_js};
use biujs::Value;

#[test]
fn array_slice_explicit_undefined_end_is_length() {
    assert_eq!(
        eval_string("JSON.stringify([1,2,3,4].slice(2, undefined))"),
        "[3,4]"
    );
    assert_eq!(
        eval_string("JSON.stringify([1,2,3,4].slice(2))"),
        "[3,4]",
        "省略参数必须保持原语义"
    );
}

#[test]
fn string_slice_explicit_undefined_end_is_length() {
    assert_eq!(eval_string("'abcd'.slice(2, undefined)"), "cd");
    assert_eq!(eval_string("'abcd'.slice(2)"), "cd");
}

#[test]
fn generic_array_slice_keeps_explicit_undefined_semantics() {
    // 类数组路径本来就是对的，钉住它避免快路径/慢路径再次分叉。
    assert_eq!(
        eval_string("JSON.stringify(Array.prototype.slice.call({0:'a',1:'b',length:2}, 1, undefined))"),
        "[\"b\"]"
    );
}

#[test]
fn substring_still_treats_undefined_as_length() {
    assert_eq!(eval_string("'abcd'.substring(2, undefined)"), "cd");
}

#[test]
fn explicit_zero_end_still_means_zero() {
    // 修复不能把合法的 0 也当成缺省。
    assert_eq!(eval_string("JSON.stringify([1,2,3].slice(1, 0))"), "[]");
    assert_eq!(eval_string("'abc'.slice(1, 0)"), "");
    let Value::String(_) = eval_js("'a'").expect("eval") else {
        panic!("eval_js 应返回字符串");
    };
}
