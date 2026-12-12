//! B5：catch 参数与块内 let 进入闭包捕获集（审查 §3.5）。

use crate::helpers::{eval_number, eval_string};

#[test]
fn catch_parameter_is_captured_by_closure() {
    assert_eq!(
        eval_number(
            r#"(function(){
              var f;
              try { throw 1 } catch (e) { f = function(){ return e } }
              return f();
            })()"#
        ),
        1.0
    );
}

#[test]
fn catch_block_let_is_captured_by_closure() {
    assert_eq!(
        eval_number(
            r#"(function(){
              var f;
              try { throw 2 } catch (q) { let inner = 3; f = function(){ return q + inner } }
              return f();
            })()"#
        ),
        5.0
    );
}

#[test]
fn closure_observes_writes_to_catch_parameter() {
    assert_eq!(
        eval_number(
            r#"(function(){
              var f;
              try { throw 1 } catch (e) { e = 9; f = function(){ return e } }
              return f();
            })()"#
        ),
        9.0,
        "捕获的是 cell，不是创建闭包时的快照"
    );
}

#[test]
fn catch_binding_does_not_escape_its_scope() {
    assert_eq!(
        eval_string(
            r#"(function(){
              try { throw 'x' } catch (e) { var inside = e }
              try { return e } catch (err) { return err.name }
            })()"#
        ),
        "ReferenceError"
    );
}
