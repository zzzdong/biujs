# 给新会话的接手提示

你接手的是 `biujs`：Rust 实现的 JavaScript 引擎，目标**严格模式 ES2015**，明确不做
`eval`、类 eval 特性、`with` 和动态 `Function` 编译。

## 先读这些

1. [`PROJECT.md`](PROJECT.md)：项目边界、命令、纪律；
2. [`ARCHITECTURE.md`](ARCHITECTURE.md)：当前实现地图；
3. [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md)：**唯一现行主计划**；
4. [`IMPLEMENTATION-HANDOFF-2026-12-05.md`](IMPLEMENTATION-HANDOFF-2026-12-05.md)：逐步实施手册，动手前必读；
5. [`PLAN.md`](PLAN.md)：批次状态看板；
6. 涉及 GC 或 test262 时再读 [`GC-DESIGN.md`](GC-DESIGN.md)、
   [`es6-conformance-phase2.md`](es6-conformance-phase2.md)。

`docs/archive/` 全部是历史资料，只用于溯源，不要照着其中的“待做项”施工。

## 当前阶段

项目已有 Atom/Shape、mark-sweep GC、ephemeron、NativeEntry 函数身份分派和完整 CI 基础。
当前主要矛盾是同一语义存在多个权威来源，不是缺少某个大功能，也不是文件还不够拆。

最高优先级：

1. P0：修验收链路，建立 suite manifest 和逐 test ID 制品；
2. P1：Realm 所有权，删除 prototype TLS，修复 GlobalEnv；
3. P2：strict frontend + Scope/Binding；
4. P3：统一函数身份、FunctionCode 与 GC 安全；
5. P4/P5：数组与 RuntimeOps/NativeSpec、EH/SSA/字节码 verifier。

具体设计、R1–R7 回归探针和验收标准见主计划。

## 硬约束

- 允许破坏性重写，但不做兼容层和半迁移；
- 架构问题用类型、边界、单一所有者修，不用前缀/名字猜语义；
- 核心类型一次铺开；
- 结构移动与语义变化分开提交；
- 批末统一快验和全量，不要求每批增加几十条用例；
- release `panic=abort`，可恢复错误不得 panic；
- `Gc` 不得跨 Heap/VM/Realm；
- 验证同时看头条、护栏、墙钟、范围和回退；
- 通过率由脚本生成，不手改。

## 快验

```powershell
cargo build --release
cargo test --release --lib
cargo test --release --test features
cargo test --release --test guards
cargo test --release --test bytecode_dump
pwsh -File scripts/phase2-status.ps1
```

## 已知在途事项

整理文档时工作区存在 `tests/test262_runner.rs` 与 `tests/harness_overrides/` 改动。
接手先检查 `git status`，不要覆盖或把它们与引擎结构改造混在一起。
