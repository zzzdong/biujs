# 当前计划看板

> 唯一施工计划是 [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md)。
> 逐步操作、验证和停止条件见 [`IMPLEMENTATION-HANDOFF-2026-12-05.md`](IMPLEMENTATION-HANDOFF-2026-12-05.md)。
> 本文只维护批次状态，不重复设计细节。旧 `PLAN.md` 已归档为
> `docs/archive/PLAN-history.md`。

## 批次状态

| 批次 | 主题 | 状态 | 主要验收 |
|---|---|---|---|
| P0 | 验收基线可信化 | 已完成（2026-12-05） | 官方 harness、suite manifest、逐 test ID 制品与比较器、R1–R7；全量 17920/10655/423，无逐 ID 回退 |
| P1 | Realm 与全局环境 | 已完成（2026-12-05） | TLS 原型表删除（Realm 入 Heap）、R6/R7 修复、双 VM 隔离；全量 17921/10655/422，无回退 |
| P2 | Strict frontend 与 Binding | 进行中（2.1 + R3 完成） | 逐函数 strict（FnFlags）；待做 R2 / ScopeTree/BindingId |
| P3 | 函数身份、FunctionCode、GC | 待开始 | 删除裸函数 ID、局部 pc、根/代次 |
| P4 | 数组、RuntimeOps、NativeSpec | 待开始 | 单一元素模型、唯一规范操作、无 legacy 分派 |
| P5 | EH/SSA、帧几何、字节码验证 | 待开始 | 逐边 phi、verifier、frame-owned continuation |
| P6 | Host 与编译器决策 | 待开始 | 嵌入边界、console/$262 迁出、AST 直出评估 |

## 下一步

1. P2 步骤 2.1 已落地：strict 属于函数（自身 directive 或继承），`Module.strict`
   已删除；R3 解除 ignore。全量 17921/10655/422 无回退。
2. 继续 P2 剩余：R2（块级闭包共享 cell）需 ScopeTree/BindingId 与 per-iteration
   environment；另有早期错误遍历与 lowering `Result` 化。
3. 每批继续以 `docs/test262-baseline.jsonl` 为逐 test ID 基线，`compare-test262.py` 判回退。

## 每批验收

```powershell
cargo build --release
cargo test --release --lib
cargo test --release --test features
cargo test --release --test guards
cargo test --release --test bytecode_dump
pwsh -File scripts/phase2-status.ps1
```

P0 后增加逐 test ID 比较。每批同时看头条、护栏、墙钟、范围与回退；架构纯重构不要求
通过数增长，但不得隐藏回退或削弱断言。

## 维护规则

- 完成一批后更新状态、验收结果和提交号；
- 通过率由 `scripts/doc-numbers.sh` 从快照生成；
- 不在看板复制旧批次日志；
- 历史实施记录见 `docs/archive/`。
