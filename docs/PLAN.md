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
| P2 | Strict frontend 与 Binding | 已完成（2026-12-06） | 逐函数 strict、块级 cell、BindingId、for 每轮 environment、声明/赋值分离；R2/R3 解除 ignore |
| P3 | 函数身份、FunctionCode、GC | 待开始 | 删除裸函数 ID、局部 pc、根/代次 |
| P4 | 数组、RuntimeOps、NativeSpec | 待开始 | 单一元素模型、唯一规范操作、无 legacy 分派 |
| P5 | EH/SSA、帧几何、字节码验证 | 待开始 | 逐边 phi、verifier、frame-owned continuation |
| P6 | Host 与编译器决策 | 待开始 | 嵌入边界、console/$262 迁出、AST 直出评估 |

## 下一步

1. P2 全部完成：§2.5 删除 copy_fallback，for 头绑定每轮建/复制/回收 cell，
   修复同轮写入可见性与 init 闭包隔离；具名函数表达式名纳入捕获分析。
2. 全量 17925/10655/418（97.72%），无回退、改善 1 条（let closure in next-expression）。
3. 下一步进入 P3：函数身份、FunctionCode 与 GC。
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
