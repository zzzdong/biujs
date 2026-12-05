//! test262 suite manifest — the single source of truth for suite scope.
//!
//! 范围由目标版本（严格 ES2015）决定，不由引擎当前实现决定（见
//! `docs/es6-conformance-phase2.md` §1）。新增套件必须先在这里登记；
//! `tests/test262_runner.rs` 的 `SUITES` 从本表派生，不再维护第二份清单。
//!
//! `decision = Exclude` 的条目把“有意不进分母”的目录写清楚，避免以后有人
//! 把这些目录当成漏登记的 suite 再加回来。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Include,
    Exclude,
}

#[derive(Clone, Copy, Debug)]
pub struct SuiteEntry {
    pub suite: &'static str,
    pub decision: Decision,
    pub reason: &'static str,
}

macro_rules! manifest {
    ($( $decision:ident $suite:literal => $reason:literal ),* $(,)?) => {
        &[
            $( SuiteEntry { suite: $suite, decision: Decision::$decision, reason: $reason } ),*
        ]
    };
}

pub const MANIFEST: &[SuiteEntry] = manifest! {
    // ── ES2015 / ES5 semantics in scope ──
    Include "language/statements/for-of" => "ES2015 in scope",
    Include "language/statements/generators" => "ES2015 in scope",
    Include "language/expressions/generators" => "ES2015 in scope",
    Include "language/expressions/yield" => "ES2015 in scope",
    Include "language/statements/for-in" => "ES5 in scope",
    Include "language/destructuring" => "ES2015 in scope",
    Include "language/rest-parameters" => "ES2015 in scope",
    // ── Expressions: operators ──
    Include "language/expressions/addition" => "ES5 in scope",
    Include "language/expressions/assignment" => "ES5 in scope",
    Include "language/expressions/bitwise-and" => "ES5 in scope",
    Include "language/expressions/bitwise-not" => "ES5 in scope",
    Include "language/expressions/bitwise-or" => "ES5 in scope",
    Include "language/expressions/bitwise-xor" => "ES5 in scope",
    Include "language/expressions/call" => "ES5 in scope",
    Include "language/expressions/class" => "ES2015 in scope",
    Include "language/expressions/comma" => "ES5 in scope",
    Include "language/expressions/conditional" => "ES5 in scope",
    Include "language/expressions/delete" => "ES5 in scope",
    Include "language/expressions/division" => "ES5 in scope",
    Include "language/expressions/does-not-equals" => "ES5 in scope",
    Include "language/expressions/equals" => "ES5 in scope",
    Include "language/expressions/function" => "ES5 in scope",
    Include "language/expressions/greater-than" => "ES5 in scope",
    Include "language/expressions/greater-than-or-equal" => "ES5 in scope",
    Include "language/expressions/grouping" => "ES5 in scope",
    Include "language/expressions/in" => "ES5 in scope",
    Include "language/expressions/instanceof" => "ES5 in scope",
    Include "language/expressions/left-shift" => "ES5 in scope",
    Include "language/expressions/less-than" => "ES5 in scope",
    Include "language/expressions/less-than-or-equal" => "ES5 in scope",
    Include "language/expressions/logical-and" => "ES5 in scope",
    Include "language/expressions/logical-not" => "ES5 in scope",
    Include "language/expressions/logical-or" => "ES5 in scope",
    Include "language/expressions/modulus" => "ES5 in scope",
    Include "language/expressions/multiplication" => "ES5 in scope",
    Include "language/expressions/new" => "ES5 in scope",
    Include "language/expressions/new.target" => "ES2015 in scope",
    Include "language/expressions/object" => "ES5 in scope",
    Include "language/expressions/postfix-decrement" => "ES5 in scope",
    Include "language/expressions/postfix-increment" => "ES5 in scope",
    Include "language/expressions/prefix-decrement" => "ES5 in scope",
    Include "language/expressions/prefix-increment" => "ES5 in scope",
    Include "language/expressions/property-accessors" => "ES5 in scope",
    Include "language/expressions/right-shift" => "ES5 in scope",
    Include "language/expressions/strict-does-not-equals" => "ES5 in scope",
    Include "language/expressions/strict-equals" => "ES5 in scope",
    Include "language/expressions/subtraction" => "ES5 in scope",
    Include "language/expressions/tagged-template" => "ES2015 in scope",
    Include "language/expressions/template-literal" => "ES2015 in scope",
    Include "language/expressions/this" => "ES5 in scope",
    Include "language/expressions/typeof" => "ES5 in scope",
    Include "language/expressions/unary-minus" => "ES5 in scope",
    Include "language/expressions/unary-plus" => "ES5 in scope",
    Include "language/expressions/unsigned-right-shift" => "ES5 in scope",
    Include "language/expressions/void" => "ES5 in scope",
    Include "language/expressions/arrow-function" => "ES2015 in scope",
    // ── Statements ──
    Include "language/statements/block" => "ES5 in scope",
    Include "language/statements/break" => "ES5 in scope",
    Include "language/statements/class" => "ES2015 in scope",
    Include "language/statements/const" => "ES2015 in scope",
    Include "language/statements/continue" => "ES5 in scope",
    Include "language/statements/do-while" => "ES5 in scope",
    Include "language/statements/empty" => "ES5 in scope",
    Include "language/statements/expression" => "ES5 in scope",
    Include "language/statements/for" => "ES5 in scope",
    Include "language/statements/function" => "ES5 in scope",
    Include "language/statements/if" => "ES5 in scope",
    Include "language/statements/let" => "ES2015 in scope",
    Include "language/statements/return" => "ES5 in scope",
    Include "language/statements/switch" => "ES5 in scope",
    Include "language/statements/throw" => "ES5 in scope",
    Include "language/statements/try" => "ES5 in scope",
    Include "language/statements/variable" => "ES5 in scope",
    Include "language/statements/while" => "ES5 in scope",
    // ── Literals ──
    Include "language/literals/boolean" => "ES5 in scope",
    Include "language/literals/null" => "ES5 in scope",
    Include "language/literals/numeric" => "ES5 in scope",
    Include "language/literals/string" => "ES5 in scope",
    // ── Other language areas ──
    Include "language/computed-property-names" => "ES2015 in scope",
    Include "language/identifiers" => "ES5 in scope",
    Include "language/types" => "ES5 in scope",
    // ── Built-ins ──
    Include "built-ins/Array" => "ES5/ES2015 in scope",
    Include "built-ins/Boolean" => "ES5 in scope",
    Include "built-ins/Error" => "ES5 in scope",
    Include "built-ins/Function" => "ES5 in scope",
    Include "built-ins/JSON" => "ES5 in scope",
    Include "built-ins/Map" => "ES2015 in scope",
    Include "built-ins/Set" => "ES2015 in scope",
    Include "built-ins/WeakMap" => "ES2015 in scope",
    Include "built-ins/WeakSet" => "ES2015 in scope",
    Include "built-ins/TypedArray" => "ES2015 in scope",
    Include "built-ins/Math" => "ES5 in scope",
    Include "built-ins/NativeErrors" => "ES5 in scope",
    Include "built-ins/Number" => "ES5 in scope",
    Include "built-ins/Object" => "ES5/ES2015 in scope",
    Include "built-ins/Promise" => "ES2015 in scope",
    Include "built-ins/Reflect" => "ES2015 in scope",
    Include "built-ins/Proxy" => "ES2015 in scope",
    Include "built-ins/String" => "ES5/ES2015 in scope",
    Include "built-ins/Symbol" => "ES2015 in scope",
    // ── 有意排除：后版本语法，整目录不进分母 ──
    Exclude "language/expressions/exponentiation" => "ES2016+ (`**`)",
    Exclude "language/expressions/coalesce" => "ES2020+ (`??`)",
    // 旧 SUITES 里登记过这两个目录，但 pinned test262 中不存在；过去缺失目录
    // 静默返回 0/0/0，是 P0 要堵住的覆盖空洞。登记为排除项防止被误加回来。
    Exclude "language/expressions/complement" => "目录在 pinned test262 中不存在（历史空壳套件）",
    Exclude "language/expressions/member" => "目录在 pinned test262 中不存在（历史空壳套件）",
    // 父套件递归遍历子目录，同时登记会让同一 test ID 出现两次、通过率虚高：
    // assignment/destructuring 8 条、String/Symbol.iterator 6 条、Array/Symbol.iterator 1 条。
    Exclude "language/expressions/assignment/destructuring" => "父套件 language/expressions/assignment 递归包含",
    Exclude "built-ins/String/prototype/Symbol.iterator" => "父套件 built-ins/String 递归包含",
    Exclude "built-ins/Array/prototype/Symbol.iterator" => "父套件 built-ins/Array 递归包含",
    Exclude "language/statements/async-function" => "ES2017+",
    Exclude "language/expressions/async-function" => "ES2017+",
    Exclude "language/expressions/async-generator" => "ES2018+",
    Exclude "language/statements/for-await-of" => "ES2018+",
    Exclude "language/literals/bigint" => "ES2020+",
};

/// Included suites in manifest order — the only source for the runner's suite list.
pub fn included() -> Vec<&'static str> {
    MANIFEST
        .iter()
        .filter(|e| e.decision == Decision::Include)
        .map(|e| e.suite)
        .collect()
}
