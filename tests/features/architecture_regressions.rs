//! 架构改造前的回归探针（handoff §3 的 R1–R7）。
//!
//! 每条断言**规范期望**（含错误类型），不是断言当前行为。P0 阶段只把它们
//! 写成测试并记录当前失败，不修引擎；`#[ignore]` 在对应批次修复后移除。
//! 根因与目标批次见 `docs/ARCH-REFACTOR-2026-12-05.md` §2。

use crate::helpers::{eval_bool, eval_number, eval_string};

/// R1 — 无捕获函数表达式每次求值都必须产生不同对象（P3）。
#[test]
#[ignore = "R1: 无捕获函数表达式按 func_id memo，P3 删除裸函数 ID 后解除"]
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
#[ignore = "R2: block binding 被复制捕获，P2 引入 EnvCell 后解除"]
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
#[ignore = "R3: strictness 只有模块级顶层 directive，P2 strict 前端后解除"]
fn r3_strict_unresolved_assignment_throws_reference_error() {
    assert_eq!(
        eval_string(
            "function f(){ 'use strict'; missing = 1; }
             try { f(); 'no throw'; } catch (e) { e.name }"
        ),
        "ReferenceError"
    );
}

/// R4 — join 必须调用元素自身的 toString（P4）。
#[test]
#[ignore = "R4: join 使用近似 ToString，P4 RuntimeOps 后解除"]
fn r4_join_calls_element_tostring() {
    assert_eq!(
        eval_string("[{ toString(){ return 'x'; } }].join()"),
        "x"
    );
}

/// R5 — 冻结数组的 splice 抛 TypeError 且数组不变（P4）。
#[test]
#[ignore = "R5: 快速变更器绕过完整性检查，P4 单一元素模型后解除"]
fn r5_splice_on_frozen_array_throws_without_mutation() {
    assert_eq!(
        eval_string(
            "var a = [1,2,3]; Object.freeze(a);
             var name = 'no throw';
             try { a.splice(0,1); } catch (e) { name = e.name; }
             name + ':' + a.length + ':' + a.join(',')"
        ),
        "TypeError:3:1,2,3"
    );
}

/// R6 — 全局 accessor 通过裸标识符读取必须执行 getter（P1）。
#[test]
#[ignore = "R6: GlobalEnv 直接读 descriptor.value，P1 对象记录路径后解除"]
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
#[ignore = "R7: GlobalObject 完整性操作为空，P1 后解除"]
fn r7_prevent_extensions_makes_global_non_extensible() {
    assert_eq!(
        eval_bool("Object.preventExtensions(this); Object.isExtensible(this)"),
        false
    );
}
