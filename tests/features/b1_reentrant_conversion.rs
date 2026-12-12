//! B1：不可重入转换必须走 RuntimeOps。
//!
//! 这些断言钉住审查 §3.1 的探针：对象参数必须执行用户 `valueOf` / `toString`，
//! 而不是被 `_primitive` 分支静默降级成 `NaN` / `"[object Object]"`。

use crate::helpers::{eval_bool, eval_number};

#[test]
fn math_methods_run_user_value_of() {
    assert_eq!(
        eval_number("Math.max({valueOf(){return 5}}, 2)"),
        5.0,
        "Math.max 必须执行参数 valueOf"
    );
    assert_eq!(
        eval_number("Math.min({valueOf(){return 3}}, 1)"),
        1.0,
        "Math.min 必须执行参数 valueOf"
    );
    assert_eq!(
        eval_number("Math.hypot({valueOf(){return 3}}, 4)"),
        5.0,
        "Math.hypot 必须执行参数 valueOf"
    );
    assert_eq!(
        eval_number("Math.abs({valueOf(){return -7}})"),
        7.0,
        "一元 Math 方法必须执行参数 valueOf"
    );
}

#[test]
fn global_parsers_run_user_to_string_and_value_of() {
    assert_eq!(
        eval_number("parseInt({toString(){return '42'}})"),
        42.0,
        "parseInt 必须执行参数 toString"
    );
    assert_eq!(
        eval_number("parseFloat({toString(){return '3.5'}})"),
        3.5,
        "parseFloat 必须执行参数 toString"
    );
    assert_eq!(
        eval_number("parseInt({toString(){return 'ff'}}, {valueOf(){return 16}})"),
        255.0,
        "parseInt 的 radix 也必须执行 valueOf"
    );
}

#[test]
fn global_nan_predicates_run_user_value_of() {
    assert!(!eval_bool("isNaN({valueOf(){return 5}})"));
    assert!(eval_bool("isNaN({valueOf(){return 'nope'}})"));
    assert!(eval_bool("isFinite({valueOf(){return 1.5}})"));
    assert!(!eval_bool("isFinite({valueOf(){return 'x'}})"));
}

#[test]
fn parse_functions_share_identity_with_number_constructor() {
    assert!(eval_bool("Number.parseInt === parseInt"));
    assert!(eval_bool("Number.parseFloat === parseFloat"));
    // 规范上这两个**不是**同一个函数：Number 版本不做 ToNumber。
    assert!(!eval_bool("Number.isNaN === isNaN"));
    assert!(!eval_bool("Number.isFinite === isFinite"));
}

#[test]
fn symbol_conversion_keeps_spec_boundary() {
    // ES2015：显式 String(Symbol) 合法；只有隐式拼接抛 TypeError。
    assert_eq!(
        crate::helpers::eval_string("String(Symbol('x'))"),
        "Symbol(x)"
    );
    assert!(eval_bool("(() => { try { Number(Symbol('x')); return false } catch (e) { return e instanceof TypeError } })()"));
}
