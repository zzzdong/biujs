//! B9：赋值引用的可观察求值顺序。
//!
//! 简单赋值把 RequireObjectCoercible / ToPropertyKey 推迟到 PutValue（RHS 之后）；
//! 复合赋值先做 GetValue(lref)，所以两处转换都在 RHS 之前完成。

use crate::helpers::{eval_bool, eval_number, eval_string};

#[test]
fn compound_assignment_resolves_reference_before_rhs() {
    assert_bool(
        r#"
        var log = "";
        var base = null;
        var prop = { toString: function () { log += "key"; return "x"; } };
        var threw = false;
        try { base[prop] *= (log += "rhs", 1); } catch (e) { threw = e instanceof TypeError; }
        threw && log === ""
        "#,
        true,
    );
    assert_bool(
        r#"
        function DummyError() {}
        var log = "";
        var base = {};
        var prop = { toString: function () { log += "key"; throw new DummyError(); } };
        var threw = false;
        try { base[prop] *= (log += "rhs", 1); } catch (e) { threw = e instanceof DummyError; }
        threw && log === "key"
        "#,
        true,
    );
    let log = eval_string(
        r#"
        (function () {
          var log = "";
          var base = { x: 1 };
          var prop = { toString: function () { log += "key"; return "x"; } };
          var value = base[prop] *= (log += "rhs", 2);
          return value + ":" + base.x + ":" + log;
        })()
        "#,
    );
    assert_eq!(log, "2:2:keyrhs");
}

#[test]
fn simple_assignment_defers_key_conversion_until_put() {
    assert_bool(
        r#"
        var log = "";
        var base = {};
        var prop = { toString: function () { log += "key"; return "x"; } };
        base[prop] = (log += "rhs", 1);
        log === "rhskey" && base.x === 1
        "#,
        true,
    );
    assert_eq!(
        eval_number(
            r#"
            (function () {
              var base = null, count = 0;
              try { base.x = count += 1; } catch (e) { if (!(e instanceof TypeError)) return -1; }
              return count;
            })()
            "#
        ),
        1.0
    );
}

#[test]
fn computed_property_keys_do_not_depend_on_object_helpers() {
    assert_bool(
        r#"
        var log = "";
        var key = { toString: function () { log += "k"; return "x"; } };
        var o = {};
        o[key] = 1;
        Object.__toPropertyKey__ = function () { return "bad"; };
        Object.__requireObjectCoercible__ = function () { throw new Error("helper"); };
        var sym = Symbol("s");
        o[sym] = 2;
        o.x === 1 && o[sym] === 2 && log === "k"
        "#,
        true,
    );
}

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}
