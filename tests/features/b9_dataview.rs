//! B9：DataView 的参数转换顺序、字节序与 detached 语义。
//!
//! 这些断言钉住本批修掉的根因：littleEndian 是**第二个**实参、字节序按
//! `isLittleEndian` 选择（大端用 `from_be_bytes`）、ToNumber 先于 detached
//! 检查、取原型必须走 `[[Get]]`（accessor 会执行）、越界检查先于取原型。

use crate::helpers::{eval_bool, eval_number};

/// Run JS with the test262 host so `$262.detachArrayBuffer` is available.
fn eval_bool_test262(script: &str) -> bool {
    match crate::helpers::eval_js_test262(script) {
        Ok(biujs::Value::Bool(b)) => b,
        Ok(other) => panic!("Expected Bool, got {}", crate::helpers::describe(&other)),
        Err(e) => panic!("{e}"),
    }
}

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}

fn assert_bool_test262(script: &str, expected: bool) {
    let actual = eval_bool_test262(script);
    assert_eq!(actual, expected, "script: {script}");
}

#[test]
fn data_view_length_and_to_string_tag() {
    assert_eq!(eval_number("DataView.length"), 1.0);
    assert_bool(
        "DataView.prototype[Symbol.toStringTag] === 'DataView'",
        true,
    );
}

#[test]
fn byte_order_follows_the_little_endian_flag() {
    // littleEndian 是**第二个**实参（之前误取索引 2，大端模式被读成小端）。
    assert_bool(
        r#"
        var buffer = new ArrayBuffer(8);
        var sample = new DataView(buffer, 0);
        sample.setUint8(0, 127);
        sample.setUint8(1, 255);
        sample.setUint8(2, 255);
        sample.setUint8(3, 255);
        sample.getInt16(0, false) === 32767 && sample.getInt16(0, true) === -129
        "#,
        true,
    );
    assert_bool(
        r#"
        var buffer = new ArrayBuffer(8);
        var sample = new DataView(buffer, 0);
        sample.setFloat64(0, 1.5, false);
        sample.getFloat64(0, false) === 1.5 && sample.getFloat64(0, true) !== 1.5
        "#,
        true,
    );
}

#[test]
fn constructor_arguments_are_converted_before_detached_check() {
    // detached-buffer：ToNumber(byteOffset) 先跑（次数可观察），然后才 TypeError。
    assert_bool_test262(
        r#"
        var calls = 0;
        var offset = { valueOf: function () { calls += 1; return 0; } };
        var ab = new ArrayBuffer(8);
        $262.detachArrayBuffer(ab);
        var threw = false;
        try { new DataView(ab, offset); } catch (e) { threw = e instanceof TypeError; }
        threw && calls === 1
        "#,
        true,
    );
}

#[test]
fn getter_converts_the_offset_before_the_detached_check() {
    // getFloat32：ToIndex 越界 → RangeError；detached → TypeError（顺序敏感）。
    assert_bool_test262(
        r#"
        var buffer = new ArrayBuffer(6);
        var sample = new DataView(buffer, 0);
        $262.detachArrayBuffer(buffer);
        var range = false;
        try { sample.getFloat32(-1); } catch (e) { range = e instanceof RangeError; }
        var type = false;
        try { sample.getFloat32(0); } catch (e) { type = e instanceof TypeError; }
        range && type
        "#,
        true,
    );
}

#[test]
fn setter_converts_the_value_before_the_detached_check() {
    assert_bool_test262(
        r#"
        var buffer = new ArrayBuffer(8);
        var sample = new DataView(buffer, 0);
        var v = { valueOf: function () { throw new Error("converted"); } };
        $262.detachArrayBuffer(buffer);
        var converted = false;
        try { sample.setFloat32(0, v); } catch (e) { converted = e.message === "converted"; }
        converted
        "#,
        true,
    );
}

#[test]
fn range_check_happens_after_the_value_conversion() {
    assert_bool(
        r#"
        var dv = new DataView(new ArrayBuffer(8), 0);
        var poisoned = { valueOf: function () { throw new Error("converted"); } };
        var converted = false;
        try { dv.setFloat32(100, poisoned); } catch (e) { converted = e.message === "converted"; }
        converted
        "#,
        true,
    );
}

#[test]
fn prototype_lookup_uses_get_and_can_detach() {
    // GetPrototypeFromConstructor 走 [[Get]]（accessor 会执行），所以一个会在
    // getter 里 detach 的原型必须让构造失败。
    assert_bool_test262(
        r#"
        var buffer = new ArrayBuffer(8);
        var newTarget = function() {}.bind(null);
        Object.defineProperty(newTarget, "prototype", {
          get() { $262.detachArrayBuffer(buffer); return DataView.prototype; }
        });
        var threw = false;
        try { Reflect.construct(DataView, [buffer, 0], newTarget); }
        catch (e) { threw = e instanceof TypeError; }
        threw
        "#,
        true,
    );
}

#[test]
fn byte_offset_is_validated_before_the_prototype_lookup() {
    assert_bool(
        r#"
        var newTarget = Object.defineProperty(function(){}.bind(), "prototype", {
          get() { throw new Error("must not run"); }
        });
        var ab = new ArrayBuffer(0);
        var range = false;
        try { Reflect.construct(DataView, [ab, 10], newTarget); }
        catch (e) { range = e instanceof RangeError; }
        range
        "#,
        true,
    );
}

#[test]
fn the_buffer_getter_survives_detachment() {
    assert_bool_test262(
        r#"
        var buffer = new ArrayBuffer(8);
        var sample = new DataView(buffer, 0);
        $262.detachArrayBuffer(sample.buffer);
        sample.buffer === buffer
        "#,
        true,
    );
}
