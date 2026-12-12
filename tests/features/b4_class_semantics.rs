//! B4：class 绑定、`prototype` 描述符与 `extends null`（审查 §3.4）。

use crate::helpers::{eval_bool, eval_string};

#[test]
fn class_declaration_binding_is_mutable() {
    assert!(eval_bool(
        "(function(){ class C{}; C = null; return C === null })()"
    ));
    assert!(eval_bool(
        "(function(){ class C{}; var old = C; C = 1; return C === 1 && typeof old === 'function' })()"
    ));
}

#[test]
fn class_declaration_keeps_tdz() {
    // 可变绑定不等于提前初始化：声明前引用仍是 ReferenceError。
    assert_eq!(
        eval_string("(function(){ try { C; return 'ok' } catch (e) { return e.name } class C{} })()"),
        "ReferenceError"
    );
}

#[test]
fn class_prototype_descriptor_is_not_writable() {
    assert!(!eval_bool(
        "Object.getOwnPropertyDescriptor(class D{}, 'prototype').writable"
    ));
    assert!(eval_bool(
        "Object.getOwnPropertyDescriptor(function F(){}, 'prototype').writable"
    ));
}

#[test]
fn extends_null_is_legal_and_wires_null_prototype() {
    assert!(eval_bool("(function(){ class E extends null {}; return true })()"));
    assert!(eval_bool(
        "(function(){ class E extends null {}; return Object.getPrototypeOf(E) === null })()"
    ));
    assert!(eval_bool(
        "(function(){ class E extends null {}; return Object.getPrototypeOf(E.prototype) === null })()"
    ));
}

#[test]
fn extends_normal_parent_still_works() {
    assert!(eval_bool(
        r#"(function(){ class B {}; class D extends B {}
            var d = new D(); return d instanceof D && d instanceof B &&
              Object.getPrototypeOf(D) === B })()"#
    ));
}
