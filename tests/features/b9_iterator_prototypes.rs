//! B9：迭代器/生成器内部原型链、原型方法 brand check 与 WTF-8 拼接。

use crate::helpers::{eval_bool, eval_string};

#[test]
fn iterator_prototypes_are_shared_and_brand_checked() {
    assert_bool(
        r#"
        var arrayIter = [][Symbol.iterator]();
        var ArrayIteratorPrototype = Object.getPrototypeOf(arrayIter);
        var IteratorPrototype = Object.getPrototypeOf(ArrayIteratorPrototype);
        IteratorPrototype[Symbol.iterator] === IteratorPrototype[Symbol.iterator] &&
          !Object.prototype.hasOwnProperty.call(arrayIter, "next") &&
          ArrayIteratorPrototype[Symbol.toStringTag] === "Array Iterator" &&
          IteratorPrototype[Symbol.iterator].call(arrayIter) === arrayIter
        "#,
        true,
    );
    assert_bool(
        r#"
        var throwsTypeError = function (fn) {
          try { fn(); return false; } catch (e) { return e instanceof TypeError; }
        };
        var mapNext = Object.getPrototypeOf(new Map().values()).next;
        var setNext = Object.getPrototypeOf(new Set().values()).next;
        var arrayNext = Object.getPrototypeOf([].values()).next;
        throwsTypeError(function () { mapNext.call({}); }) &&
          throwsTypeError(function () { setNext.call({}); }) &&
          throwsTypeError(function () { arrayNext.call([]); }) &&
          throwsTypeError(function () { mapNext.call(new Set().values()); })
        "#,
        true,
    );
}

#[test]
fn iterator_exhaustion_is_permanent() {
    assert_bool(
        r#"
        var array = [1];
        var iterator = array.values();
        iterator.next();
        iterator.next();
        array.push(2);
        iterator.next().done === true
        "#,
        true,
    );
}

#[test]
fn generator_function_and_prototype_intrinsics() {
    assert_eq!(
        eval_string("Object.getPrototypeOf(function* () {}).constructor.name"),
        "GeneratorFunction"
    );
    assert_bool(
        r#"
        function* g() { yield 1; }
        var Generator = Object.getPrototypeOf(g);
        var GeneratorPrototype = Generator.prototype;
        var iterator = g();
        GeneratorPrototype.constructor === Generator &&
          GeneratorPrototype[Symbol.toStringTag] === "Generator" &&
          Object.getPrototypeOf(iterator) === g.prototype &&
          Object.getPrototypeOf(g.prototype) === GeneratorPrototype &&
          g.next === undefined &&
          GeneratorPrototype.next.call(iterator).done === false
        "#,
        true,
    );
    assert_bool(
        r#"
        (function () {
          try { Object.getPrototypeOf(function* () {}).prototype.next.call({}); return false; }
          catch (e) { return e instanceof TypeError; }
        })()
        "#,
        true,
    );
}

#[test]
fn string_concatenation_preserves_lone_surrogates() {
    assert_bool(
        r#"
        var s = "a" + String.fromCharCode(0xD800);
        s.length === 2 && s.charCodeAt(1) === 0xD800 &&
          (String.fromCharCode(0xD800) + "").charCodeAt(0) === 0xD800
        "#,
        true,
    );
}

fn assert_bool(script: &str, expected: bool) {
    let actual = eval_bool(script);
    assert_eq!(actual, expected, "script: {script}");
}
