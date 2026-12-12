//! 架构改造前的回归探针（handoff §3 的 R1–R7）。
//!
//! 每条断言**规范期望**（含错误类型），不是断言当前行为。P0 阶段只把它们
//! 写成测试并记录当前失败，不修引擎；`#[ignore]` 在对应批次修复后移除。
//! 根因与目标批次见 `docs/ARCH-REFACTOR-2026-12-05.md` §2。

use biujs::{Compiler, VM, Value};

use crate::helpers::{eval_bool, eval_number, eval_string};

fn run(vm: &mut VM, source: &str) -> Value {
    let module = Compiler::new().compile(source).expect("compile");
    vm.run(&module).expect("run")
}

fn run_bool(vm: &mut VM, source: &str) -> bool {
    match run(vm, source) {
        Value::Bool(v) => v,
        other => panic!("expected Bool, got {other:?}"),
    }
}

fn run_string(vm: &mut VM, source: &str) -> String {
    match run(vm, source) {
        Value::String(s) => s.to_string(),
        other => panic!("expected String, got {other:?}"),
    }
}

/// R1 — 无捕获函数表达式每次求值都必须产生不同对象（P3）。
#[test]
fn r1_function_expressions_have_fresh_identity() {
    assert_eq!(
        eval_bool("function make(){ return function(){}; } make() === make()"),
        false
    );
    assert_eq!(
        eval_bool("function make(){ return function(){}; } make() !== make()"),
        true
    );
}

/// R2 — 块级闭包共享同一个 binding cell，读取后续写入（P2）。
#[test]
fn r2_block_closure_sees_later_write() {
    assert_eq!(
        eval_number(
            "var f;
             { let x = 0; f = function(){ return x; }; x = 1; }
             f()"
        ),
        1.0
    );
}

/// R3 — strict 不因模块级 directive 推导，函数内部未解析赋值抛 ReferenceError（P2）。
#[test]
fn r3_strict_unresolved_assignment_throws_reference_error() {
    assert_eq!(
        eval_string(
            "function f(){ 'use strict'; missing = 1; }
             try { f(); 'no throw'; } catch (e) { e.name }"
        ),
        "ReferenceError"
    );
}

/// R4 — join 必须走 ES ToString：元素与分隔符都能执行用户 `toString`。
#[test]
fn r4_join_calls_element_tostring() {
    assert_eq!(
        eval_string("[{ toString(){ return 'x'; } }].join()"),
        "x"
    );
    // 字符串提示下 `toString` 先于 `valueOf`，且分隔符也走同一转换。
    assert_eq!(
        eval_string(
            "[{ toString(){ return 's'; }, valueOf(){ return 'v'; } },
              { toString(){ return 't'; } }].join({ toString(){ return '-'; } })"
        ),
        "s-t"
    );
    // Symbol 是 ToString 必须抛 TypeError 的原语，不能变成 "Symbol(...)"。
    assert_eq!(
        eval_string("try { [1].join(Symbol()); 'no throw'; } catch (e) { e.name }"),
        "TypeError"
    );
}

/// R5 — 数组变更必须走单一元素模型：冻结/密封、accessor、洞、稀疏索引都不丢语义。
#[test]
fn r5_splice_honours_descriptors_and_integrity() {
    assert_eq!(
        eval_string(
            "var a = [1,2,3]; Object.freeze(a);
             var name = 'no throw';
             try { a.splice(0,1); } catch (e) { name = e.name; }
             name + ':' + a.length + ':' + a.join(',')"
        ),
        "TypeError:3:1,2,3"
    );
    // 密封元素的 value 仍可写，但不可删除，所以 splice 也必须拒绝。
    assert_eq!(
        eval_string(
            "var a = [1,2]; Object.seal(a);
             var name = 'no throw';
             try { a.splice(0,1); } catch (e) { name = e.name; }
             name + ':' + a.length + ':' + a.join(',')"
        ),
        "TypeError:2:1,2"
    );
    // 重排搬运描述符，而不是 drop_index_property_entries：accessor 跟着下标移动。
    assert_eq!(
        eval_string(
            "var hits = 0; var a = [1,2,3];
             Object.defineProperty(a, '1', {
               get: function(){ hits++; return 9; }, configurable: true, enumerable: true
             });
             var removed = a.splice(0,1);
             var moved = a[0];
             removed.join(',') + ':' + hits + ':' + moved"
        ),
        "1:1:9"
    );
    // 洞仍是洞，不能填成 undefined 元素。
    assert_eq!(
        eval_string(
            "var a = [1,,3]; var removed = a.splice(0,1);
             a.length + ':' + a[0] + ':' + a[1] + ':' + removed.join(',')"
        ),
        "2:undefined:3:1"
    );
    // 大下标走稀疏存储，不再触碰 MAX_DENSE_ELEMENTS 硬错误。
    assert_eq!(
        eval_string("var a = []; a[2000000] = 5; a.length + ':' + a[2000000]"),
        "2000001:5"
    );
}

/// R6 — 全局 accessor 通过裸标识符读取必须执行 getter（P1）。
#[test]
fn r6_global_accessor_runs_on_identifier_lookup() {
    assert_eq!(
        eval_string(
            "var calls = 0;
             Object.defineProperty(this, 'g', {
               get: function(){ calls += 1; return 42; }, configurable: true
             });
             g + ':' + calls"
        ),
        "42:1"
    );
}

/// R7 — preventExtensions(globalThis) 必须真正改变全局对象完整性（P1）。
#[test]
fn r7_prevent_extensions_makes_global_non_extensible() {
    assert_eq!(
        eval_bool("Object.preventExtensions(this); Object.isExtensible(this)"),
        false
    );
}

/// P2 步骤 2.2 — `new.target` 只允许在函数体内；顶层用法是早期错误。
#[test]
fn top_level_new_target_is_an_early_error() {
    let mut compiler = Compiler::new();
    assert!(compiler.compile("new.target").is_err());
    // 函数体内仍合法（普通调用求值为 undefined，构造器调用求值为构造器）。
    assert!(Compiler::new()
        .compile("function f(){ return new.target }")
        .is_ok());
}

/// P2 步骤 2.3 — `for await` 属于 ES2018+，必须编译期拒绝；以前 lowering
/// 只 warn 一句就当普通 `for-of` 跑，是静默降级。
#[test]
fn for_await_is_rejected_instead_of_degraded() {
    let mut compiler = Compiler::new();
    let result = compiler.compile("async function f(){ for await (const x of []) {} }");
    assert!(result.is_err(), "for-await must be an early error");
}

/// P1 步骤 1.7 — 两个 VM 的 realm 必须彼此隔离，且先析构的那个不能把另一个
/// 的 prototype 变成悬垂句柄。TLS `WRAPPER_PROTOTYPES` 时代后创建的 VM 会覆盖
/// 前者的按名索引，这正是本测试要钉住的跨堆 `Gc` 风险。
#[test]
fn two_vms_have_independent_realms() {
    let mut a = VM::new();
    let mut b = VM::new();

    // 各自的内建对象都拿到自己 realm 的原型。
    assert_eq!(
        run_bool(&mut a, "Object.getPrototypeOf([]) === Array.prototype"),
        true
    );
    assert_eq!(
        run_bool(&mut b, "Object.getPrototypeOf([]) === Array.prototype"),
        true
    );

    // B 修改自己的 intrinsics；A 看不到。
    run(&mut b, "Array.prototype.b_only = 'B';");
    assert_eq!(run_bool(&mut b, "'b_only' in Array.prototype"), true);
    assert_eq!(run_bool(&mut a, "'b_only' in Array.prototype"), false);

    // B 析构后 A 仍能构造 wrapper / array，且原型仍属于 A。
    drop(b);
    assert_eq!(
        run_string(
            &mut a,
            "(Object.getPrototypeOf(Object(1)) === Number.prototype) + ':' +
             (Object.getPrototypeOf([]) === Array.prototype) + ':' +
             (Object.getPrototypeOf(function(){}) === Function.prototype)"
        ),
        "true:true:true"
    );

    // A 的修改不会泄漏到之后创建的 VM C。
    run(&mut a, "Array.prototype.a_only = 'A';");
    assert_eq!(run_bool(&mut a, "'a_only' in Array.prototype"), true);
    let mut c = VM::new();
    assert_eq!(run_bool(&mut c, "'a_only' in Array.prototype"), false);
    drop(c);
    drop(a);
}

/// C1 — ToPropertyKey 必须可重入：对象键走 `toString`，Symbol 键原样保留。
#[test]
fn c1_property_keys_use_to_primitive() {
    assert_eq!(
        eval_bool(
            "var k = {toString(){return 'k'}}; var o = {}; o[k] = 1; o.k === 1"
        ),
        true
    );
    assert_eq!(
        eval_bool(
            "var o2 = {}; Object.defineProperty(o2, {toString(){return 'k'}}, {value: 2}); o2.k === 2"
        ),
        true
    );
    assert_eq!(
        eval_bool(
            "var s = Symbol(); var o3 = {}; o3[s] = 3; Object.getOwnPropertySymbols(o3).length === 1"
        ),
        true
    );
}

/// P3 — 删除函数双表示后，身份/new.target/构造器回指仍保持规范语义。
#[test]
fn p3_function_identity_probes() {
    for (source, expected) in [
        ("function make(){ return function(){} } make() === make()", false),
        ("function outer(){ function inner(){} return inner } outer() === outer()", false),
        ("function mkC(){ return class {} } mkC() === mkC()", false),
        ("var f = function g(){ return g }; f() === f", true),
        ("function C(){} C.prototype.constructor === C", true),
        ("function K(){ this.v = new.target } new K().v === K", true),
    ] {
        assert_eq!(eval_bool(source), expected, "probe failed: {source}");
    }
}

/// P6 — 嵌入方可以用自定义 Host 注册宿主全局，走的是同一个 VM 核心。
#[test]
fn p6_custom_host_installs_embedding_globals() {
    use biujs::host::Host;
    use biujs::vm::Heap;
    use biujs::vm::property::{PropertyDescriptor, PropertyKey};
    use biujs::vm::value::Value;
    use std::collections::HashMap;

    struct MarkerHost;
    impl Host for MarkerHost {
        fn install_globals(
            &self,
            heap: &mut Heap,
            globals: &mut HashMap<PropertyKey, PropertyDescriptor>,
        ) {
            globals.insert(
                PropertyKey::intern(heap, "host_marker"),
                PropertyDescriptor::data_descriptor(Value::Number(7.0)),
            );
        }
    }

    let mut compiler = biujs::Compiler::new();
    let module = compiler.compile("host_marker").expect("compile");
    let mut vm = VM::new().with_host(Box::new(MarkerHost));
    assert_eq!(vm.run(&module).expect("run"), Value::Number(7.0));
}
