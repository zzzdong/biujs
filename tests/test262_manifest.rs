//! test262 suite manifest — the single source of truth for suite scope.
//!
//! 范围由目标版本（严格 ES2015）决定，不由引擎当前实现决定（见
//! `docs/es6-conformance-phase2.md` §1）。新增套件必须先在这里登记；
//! `tests/test262_runner.rs` 的 `SUITES` 从本表派生，不再维护第二份清单。
//!
//! 每个目录必须有且只有一个决定，B0 起由
//! `manifest_covers_every_suite_directory` 硬失败兜底：
//! - `Include`：进分母；
//! - `Exclude`：**有意排除**（后版本 / 明确不做），必须写理由；
//! - `Deferred`：范围内但暂未达入册门槛，必须写理由与目标批次；**不进分母**。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Include,
    Exclude,
    Deferred,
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
    Include "language/arguments-object" => "ES5 in scope（B0 补齐覆盖）",
    Include "language/block-scope" => "ES2015 in scope（B0 补齐覆盖）",
    Include "language/computed-property-names" => "ES2015 in scope",
    Include "language/function-code" => "ES5 in scope（B0 补齐覆盖）",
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
    // ── Deferred：ES5/ES2015 范围内，尚未达入册门槛；不进分母 ──
    // 每项必须写理由与目标批次；入册时连同实现/解锁在同一批完成（§5 入册纪律）。
    Deferred "language/asi" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/comments" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/directive-prologue" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/future-reserved-words" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/global-code" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/identifier-resolution" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/keywords" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/line-terminators" => "ES5 范围内，尚未评估入册门槛；B6",
    Deferred "language/punctuators" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/reserved-words" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/source-text" => "ES5 范围内，尚未评估入册门槛；B6",
    Deferred "language/statementList" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/white-space" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/expressions/array" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/expressions/assignmenttargettype" => "ES2015 范围内，尚未评估入册门槛；B9",
    Deferred "language/expressions/compound-assignment" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/expressions/concatenation" => "ES5 范围内，尚未评估入册门槛；B6",
    Deferred "language/expressions/member-expression" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/expressions/relational" => "ES5 范围内，尚未评估入册门槛；B6",
    Deferred "language/expressions/super" => "ES2015 范围内，class 边界未收口；B4",
    Deferred "language/statements/debugger" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "language/statements/labeled" => "ES5 范围内，尚未评估入册门槛；B9",
    Include "language/literals/regexp" => "ES5/ES2015 in scope（B7 翻译层）",
    Deferred "built-ins/ArrayBuffer" => "ES2015 范围内，已实现但覆盖缺口，验收后入册；B9",
    Deferred "built-ins/ArrayIteratorPrototype" => "ES2015 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/DataView" => "ES2015 范围内，已实现但覆盖缺口，验收后入册；B9",
    Deferred "built-ins/Date" => "ES5 范围内，已实现但覆盖缺口，验收后入册；B9",
    Deferred "built-ins/GeneratorFunction" => "ES2015 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/GeneratorPrototype" => "ES2015 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/Infinity" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/MapIteratorPrototype" => "ES2015 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/NaN" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/RegExp" => "B7 翻译层已落地；2 条 generated 用例遍历全 Unicode 空间触发 step-limit，待逐用例跳过机制或预算调整后入册",
    Deferred "built-ins/SetIteratorPrototype" => "ES2015 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/StringIteratorPrototype" => "ES2015 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/ThrowTypeError" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/TypedArrayConstructors" => "ES2015 范围内，已实现但覆盖缺口，验收后入册；B9",
    Deferred "built-ins/Uint8Array" => "ES2015 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/decodeURI" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/decodeURIComponent" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/encodeURI" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/encodeURIComponent" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/global" => "ES5 范围内，尚未评估入册门槛；B9",
    Deferred "built-ins/isFinite" => "ES5 范围内，转换层收口后入册；B1",
    Deferred "built-ins/isNaN" => "ES5 范围内，转换层收口后入册；B1",
    Deferred "built-ins/parseFloat" => "ES5 范围内，转换层收口后入册；B1",
    Deferred "built-ins/parseInt" => "ES5 范围内，转换层收口后入册；B1",
    Deferred "built-ins/undefined" => "ES5 范围内，尚未评估入册门槛；B9",
    // ── Exclude：后版本语法 / 明确不做，整目录不进分母 ──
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
    Exclude "language/eval-code" => "明确不做 eval / 类 eval",
    Exclude "language/export" => "明确不做模块加载",
    Exclude "language/import" => "明确不做模块加载",
    Exclude "language/module-code" => "明确不做模块加载",
    Exclude "language/expressions/async-arrow-function" => "ES2017+",
    Exclude "language/expressions/await" => "ES2017+",
    Exclude "language/expressions/dynamic-import" => "ES2020+",
    Exclude "language/expressions/import.meta" => "ES2020+",
    Exclude "language/expressions/logical-assignment" => "ES2021+",
    Exclude "language/expressions/optional-chaining" => "ES2020+",
    Exclude "language/statements/async-generator" => "ES2018+",
    Exclude "language/statements/await-using" => "ES2024+ (explicit resource management)",
    Exclude "language/statements/using" => "ES2024+ (explicit resource management)",
    Exclude "language/statements/with" => "明确不做 with",
    Exclude "built-ins/AbstractModuleSource" => "明确不做模块加载",
    Exclude "built-ins/AggregateError" => "ES2021+",
    Exclude "built-ins/AsyncDisposableStack" => "ES2024+",
    Exclude "built-ins/AsyncFromSyncIteratorPrototype" => "ES2018+",
    Exclude "built-ins/AsyncFunction" => "ES2017+",
    Exclude "built-ins/AsyncGeneratorFunction" => "ES2018+",
    Exclude "built-ins/AsyncGeneratorPrototype" => "ES2018+",
    Exclude "built-ins/AsyncIteratorPrototype" => "ES2018+",
    Exclude "built-ins/Atomics" => "ES2017+",
    Exclude "built-ins/BigInt" => "ES2020+（明确不做 BigInt）",
    Exclude "built-ins/DisposableStack" => "ES2024+",
    Exclude "built-ins/FinalizationRegistry" => "ES2021+",
    Exclude "built-ins/Iterator" => "ES2025+ (iterator helpers)",
    Exclude "built-ins/RegExpStringIteratorPrototype" => "ES2020+ (String.prototype.matchAll)",
    Exclude "built-ins/ShadowRealm" => "ES2025+（明确不做）",
    Exclude "built-ins/SharedArrayBuffer" => "ES2017+（明确不做）",
    Exclude "built-ins/SuppressedError" => "ES2025+",
    Exclude "built-ins/Temporal" => "ES2025+",
    Exclude "built-ins/WeakRef" => "ES2021+",
    Exclude "built-ins/eval" => "明确不做 eval / 类 eval",
};

/// Included suites in manifest order — the only source for the runner's suite list.
pub fn included() -> Vec<&'static str> {
    MANIFEST
        .iter()
        .filter(|e| e.decision == Decision::Include)
        .map(|e| e.suite)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Decision, MANIFEST, included};
    use std::path::{Path, PathBuf};

    fn test_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/test262/test")
    }

    fn dir_names(path: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(path) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .collect();
        names.sort();
        names
    }

    /// Manifest granularity: `built-ins/<X>` / `language/<X>`, with
    /// `expressions` / `statements` / `literals` expanded one level because the
    /// manifest registers their children individually.
    fn suite_directories(root: &Path) -> Vec<String> {
        let mut dirs = Vec::new();
        for (base, split) in [("built-ins", false), ("language", true)] {
            let base_path = root.join(base);
            for name in dir_names(&base_path) {
                if split && matches!(name.as_str(), "expressions" | "statements" | "literals") {
                    let nested = base_path.join(&name);
                    for child in dir_names(&nested) {
                        dirs.push(format!("{base}/{name}/{child}"));
                    }
                } else {
                    dirs.push(format!("{base}/{name}"));
                }
            }
        }
        dirs.sort();
        dirs
    }

    fn has_decision(dir: &str) -> bool {
        MANIFEST.iter().any(|e| {
            dir == e.suite
                || dir
                    .strip_prefix(e.suite)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// B0: every in-scope directory must have an explicit decision — an
    /// implemented built-in missing from the manifest used to be invisible in
    /// the pass rate (review §6).
    #[test]
    fn manifest_covers_every_suite_directory() {
        let root = test_root();
        if !root.is_dir() {
            eprintln!("test262 submodule not initialised; skipping coverage check");
            return;
        }
        let uncovered: Vec<String> = suite_directories(&root)
            .into_iter()
            .filter(|d| !has_decision(d))
            .collect();
        assert!(
            uncovered.is_empty(),
            "test262 directories without a manifest decision ({}): {uncovered:#?}",
            uncovered.len()
        );
    }

    /// `Deferred` is documentation only: it must never leak into the runner's
    /// denominator (otherwise a deferred suite becomes a wall of failures).
    #[test]
    fn deferred_reasons_name_a_batch_and_stay_out_of_denominator() {
        for entry in MANIFEST.iter().filter(|e| e.decision == Decision::Deferred) {
            assert!(
                (0..=9).any(|b| entry.reason.contains(&format!("B{b}"))),
                "Deferred {} must name a target batch: {}",
                entry.suite,
                entry.reason
            );
        }
        for deferred in ["built-ins/RegExp", "built-ins/Date", "built-ins/parseInt"] {
            assert!(
                !included().contains(&deferred),
                "deferred suite {deferred} must not enter the denominator"
            );
        }
    }
}
