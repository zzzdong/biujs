//! B2：IteratorClose 与异常完成（审查 §3.2）。
//!
//! 钉住 `target/qa/iter.js` 与 Node 的逐位一致结果，以及 GetMethod / 完成值
//! 优先级等规范细节。

use crate::helpers::{eval_bool, eval_number, eval_string};

#[test]
fn for_of_closes_only_on_abrupt_completion() {
    // break / throw 关闭；continue 与自然耗尽不关闭。
    let script = r#"
      function mk(log) {
        var i = 0;
        return { [Symbol.iterator]() { return {
          next(){ return {value:i++, done:i>3}; },
          return(){ log.push("closed"); return {}; }
        }; } };
      }
      function f(mode) {
        var log = []; var it = mk(log);
        try {
          for (var x of it) {
            if (mode==="break" && x===0) break;
            if (mode==="throw" && x===0) throw new Error("x");
            if (mode==="return" && x===0) return log.length;
            if (mode==="continue") continue;
          }
        } catch(e) {}
        return log.length;
      }
      [f("break"), f("throw"), f("return"), f("continue")].join(",")
    "#;
    assert_eq!(eval_string(script), "1,1,0,0");
}

#[test]
fn return_statement_closes_live_iterator() {
    let script = r#"
      var log = [];
      function g(){
        var n = 0;
        var it = { [Symbol.iterator]() { return {
          next(){ return {value:n++, done:n>2}; },
          return(){ log.push("closed"); return {}; }
        }; } };
        for (var x of it) { if (x === 0) return 7; }
        return 8;
      }
      var r = g();
      r + ":" + log.length
    "#;
    assert_eq!(eval_string(script), "7:1");
}

#[test]
fn return_null_or_undefined_is_no_method() {
    for literal in ["null", "undefined"] {
        let script = format!(
            r#"
              var it = {{ [Symbol.iterator](){{ return {{
                next(){{ return {{value:1, done:false}} }},
                return: {literal}
              }}; }} }};
              try {{ for (var x of it) break; "ok" }} catch (e) {{ e.name }}
            "#
        );
        assert_eq!(
            eval_string(&script),
            "ok",
            "return: {literal} 应按 GetMethod 视为无方法"
        );
    }
}

#[test]
fn return_getter_exception_propagates_on_normal_completion() {
    let script = r#"
      var it = { [Symbol.iterator](){ return {
        next(){ return {value:1, done:false} },
        get return(){ throw new Error("getter"); }
      }; } };
      try { for (var x of it) break; "swallowed" }
      catch (e) { e.message }
    "#;
    assert_eq!(eval_string(script), "getter");
}

#[test]
fn original_throw_wins_over_return_exception() {
    let script = r#"
      var it = { [Symbol.iterator](){ return {
        next(){ return {value:1, done:false} },
        return(){ throw new Error("from-return"); }
      }; } };
      try { for (var x of it) throw new Error("original"); }
      catch (e) { e.message }
    "#;
    assert_eq!(eval_string(script), "original");
}

#[test]
fn break_return_exception_propagates() {
    let script = r#"
      var it = { [Symbol.iterator](){ return {
        next(){ return {value:1, done:false} },
        return(){ throw new Error("from-return"); }
      }; } };
      try { for (var x of it) break; "swallowed" }
      catch (e) { e.message }
    "#;
    assert_eq!(eval_string(script), "from-return");
}

#[test]
fn short_array_pattern_closes_on_binding_exception() {
    let script = r#"
      var log = [];
      var o = { [Symbol.iterator](){ var n=0; return {
        next(){ return {value:n++, done:false} },
        return(){ log.push("closed"); return {}; }
      }; } };
      try { var [a = (function(){ throw new Error("x") })()] = o; } catch(e) {}
      log.length
    "#;
    assert_eq!(
        eval_number(script),
        1.0,
        "解构绑定抛错时 IteratorClose 仍须执行"
    );
}

#[test]
fn native_iterators_are_no_op_on_close() {
    assert!(eval_bool(
        "(function(){ for (var x of [1,2,3]) break; return true })()"
    ));
}
