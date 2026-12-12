# test262 一致性与验证规范

> 当前口径（2026-12-05）。9 月以来的 B0–B46 实施日志已归档为
> `docs/archive/es6-conformance-phase2-history.md`，只用于溯源。

## 1. 承诺面

目标是**严格模式 ES2015**：

- 只报告 ES2015 范围内的通过率；
- ES2016+ feature 标签统一进入 `OUT_OF_SCOPE_FEATURES`，即使已经实现；
- 纯后版本语法套件不进入 `SUITES`；
- `eval`、`with`、动态 `Function` 明确不做；
- 范围由规范版本决定，不由当前实现决定。

## 2. 唯一快照来源

`docs/phase2-status.tsv` 是逐套件聚合快照，头部记录：

- 最近更新日期；
- timeout / step-limit / memory 护栏；
- 对应环境变量预算。

README 与 PROJECT 的通过率由 `scripts/doc-numbers.sh` 生成，不手改。

当前快照：

<!-- doc-numbers -->**97.73%**（18225 / 执行 18649；跳过 10974；2026-12-12 基线，TEST262_MEMORY_MB=384）<!-- /doc-numbers -->。

> 快照是最近记录基线，不代表每个新提交都已实测。P0 将引入逐 test ID 制品，补足当前
> 聚合快照无法发现状态互换的缺口。

## 3. 入册与解锁

一个范围内特性的完整交付必须同批包含：

1. 实现；
2. 从 `IN_SCOPE_PENDING` 或相应门控移除特性；
3. 套件不在 `SUITES` 时加入；
4. 定向运行，通过率至少达到 50%；
5. 更新快照与必要文档。

只入册不实现会把未完成项倒进失败池；只实现不入册会让进度不可见。

标签匹配使用 `starts_with`/`contains`，增删前必须检查整张表，避免名称子串误匹配。

## 4. 套件治理

`tests/test262_manifest.rs` 是唯一 suite 清单，`tests/test262_runner.rs` 从它派生执行集合。
每条记录纳入/排除理由；重复、缺失目录、空套件、父子重叠（会让同一 test ID 计数两次）
均由 `manifest_is_consistent` 硬失败。

以下情况必须硬失败，不得静默返回空结果：

- suite 目录缺失；
- suite 为空；
- filter 未匹配；
- suite 重复；
- 分片非零退出；
- 结果摘要缺失。

## 5. Harness 纪律

- 优先使用 test262 官方 harness；
- 不替换官方断言逻辑来提高通过率；
- 引擎缺少能力时按 test ID 显式 skip，并记录原因；
- P0 已删除 `nativeFunctionMatcher.js` 的 ASCII 替代，官方 harness 生效；官方 harness
  可被引擎直接编译，无需按 test ID skip。

## 6. 运行方式

```powershell
git submodule update --init

$env:TEST262_SUITES = 'built-ins/Array,built-ins/Object'
cargo test --release --test test262_runner

cargo test --release --test test262_runner test262_at_pinned_revision
pwsh -File scripts/phase2-status.ps1
```

失败归因：

```powershell
$env:TEST262_FAILURES = '100000'
cargo test --release --test test262_runner -- --nocapture
```

pin 固定在 `tests/test262.pin`。升 pin 必须同批重跑全量、更新快照和文档，不随手升级。

## 7. 护栏

每条用例可受以下预算约束：

- `TEST262_TIMEOUT_MS`：墙钟；
- `TEST262_STEP_LIMIT`：指令数；
- `TEST262_MEMORY_MB`：进程级增量内存。

比较必须在相同预算下进行。任何通过数变化都要同时检查护栏分类，不能把 timeout/memory
误判成语义回退或修复。

release 是 `panic=abort`，`catch_unwind` 不能隔离引擎内部的 panic（它只会让整个分片
abort）。runner 的策略是**按进程中止设计**（P0 §0.7）：每条用例结果在每个 suite 结束后
增量写入 `TEST262_ARTIFACT_PATH`，分片脚本把"没有 `TOTAL` 摘要"当作硬失败；`catch_unwind`
仅保护 runner 自身的 panic，不声称能隔离引擎崩溃。

## 8. 回退判据

同时检查：

- passed/skipped/failed/executed；
- 三档护栏计数；
- 墙钟；
- suite 与 test ID 集合；
- 范围收缩；
- 逐 test ID 状态迁移。

P0 已落地按 test ID 比较：runner 输出 JSON Lines 制品（`TEST262_ARTIFACT_PATH`），
`docs/test262-baseline.jsonl` 是基线，`scripts/compare-test262.py` 判断状态迁移。
禁止一个失败变通过与一个通过变失败互相抵消后仍判为无回退；`--self-test` 钉住该规则。

## 9. 与架构改造的关系

主计划 P0 先修验收链路，再开始引擎结构迁移。P0 前可以继续使用现有脚本，但必须保存
完整失败明细；P0 后以机器可读制品为验收依据。

完整批次与验收见 [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md)。
