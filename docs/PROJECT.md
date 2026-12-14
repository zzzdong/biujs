# biujs 项目说明

> 现状更新：2026-12-12。项目数字以 `docs/phase2-status.tsv` 为唯一快照来源；
> 现行施工计划见 [`ARCH-REFACTOR-2026-12-12.md`](ARCH-REFACTOR-2026-12-12.md)
> （依据 [`REVIEW-2026-12-12.md`](REVIEW-2026-12-12.md)）。

## 1. 项目边界

`biujs` 是 Rust 实现的 JavaScript 引擎，目标是**严格模式 ES2015（ES6）**。

- 库 + CLI（`biujs`，feature `cli`，默认开启）；
- edition 2024；
- 解析与语义分析使用 oxc 0.132，不自研 parser；
- CFG 使用 petgraph；
- 明确不做：`eval`、类 eval 特性、`with`、动态 `Function` 编译；
- ES2016+ 特性即使已顺手实现，也不进入 ES6 承诺分母；
- 当前不承诺模块加载、Intl、BigInt、SharedArrayBuffer/Atomics 等后版本或独立特性。

## 2. 当前实现

"入册状态"取自 [`test262_manifest.rs`](../tests/test262_manifest.rs)：
**Include** = 进分母；**Deferred** = ES5/ES2015 范围内但暂未达入册门槛；
"—" = 引擎内部能力，无独立 suite。

| 能力 | 入册状态 |
|---|---|
| 函数、类、原型链、闭包、生成器、Promise | Include（`language/statements/class` 等） |
| 对象、数组、字符串、Symbol、JSON、Math | Include（`built-ins/Object` 等） |
| Map/Set/WeakMap/WeakSet、Proxy/Reflect | Include（均已在 manifest） |
| Date、RegExp | Include（B7/B9 复核后入册） |
| ArrayBuffer、TypedArray、DataView | Include（`built-ins/TypedArray`、`TypedArrayConstructors`、`ArrayBuffer`、`DataView` 均入册） |
| 迭代器/生成器内部原型（`%ArrayIteratorPrototype%`、`%GeneratorFunction%` 等） | Include（B9 原型链收口） |
| `%ThrowTypeError%` | Include（B9 内部函数与 arguments.callee 收口） |
| Atom 驻留属性键、Shape slots + dictionary fallback | — |
| 分块非移动堆、`Gc<T>` 句柄、mark-sweep、free list、ephemeron | — |
| IR/SSA/CFG、逐边 phi、verifier、EH 侧表、寄存器式 VM | — |
| `NativeSpec` 函数对象身份分派 | — |
| timeout / step-limit / memory 三档护栏与字节码 golden | — |

主要未完成项见 [`ARCH-REFACTOR-2026-12-12.md`](ARCH-REFACTOR-2026-12-12.md)
的 B0–B9：转换层单入口、迭代器关闭、`slice`/class/catch 语义、字符串 WTF-8、
RegExp 翻译层、精确数字格式化与剩余内建语义。P0–P6 已收口，不再作为施工入口。

详细证据与验收口径见主计划。

## 3. 验证基线

当前 `docs/phase2-status.tsv` 快照：

<!-- doc-numbers -->**95.66%**（21478 / 执行 22452；跳过 13453；2026-12-15 基线，TEST262_MEMORY_MB=384）<!-- /doc-numbers -->。

快照头部记录护栏配置：timeout 0、step-limit 0、memory 3。

> 该快照由 `phase2-status.ps1 -Update` 从最近一次全量实测生成（2026-12-07）。
> 新口径落地后必须重新生成快照；不得手改通过率或把快照数字说成未实测的结果。

测试数量随代码变化，不在本文硬编码；以测试命令输出为准。

## 4. 常用命令

```powershell
cargo build --release
cargo run --release -- file.js
cargo run --release

cargo test --release --lib
cargo test --release --test features
cargo test --release --test guards
cargo test --release --test bytecode_dump

pwsh -File scripts/phase2-status.ps1
pwsh -File scripts/phase2-status.ps1 -Quick
pwsh -File scripts/phase2-status.ps1 -Update
```

定向 test262：

```powershell
$env:TEST262_SUITES = 'built-ins/Array,built-ins/Object'
cargo test --release --test test262_runner

cargo test --release --test test262_runner test262_at_pinned_revision
```

首次需要初始化 submodule：

```powershell
git submodule update --init
```

pin 记录在 `tests/test262.pin`。不要手改 submodule 内容或随手升 pin。

## 5. 必须遵守的纪律

1. **崩溃优先于失败**。release 是 `panic = "abort"`；可恢复错误必须进入错误通道。
2. **每步路径只读一次环境配置**。调试开关不能放进逐步热路径。
3. **先归因再改**。按根因聚合失败，优先修影响面大且架构正确的根因。
4. **实现、解锁、入册同批**。范围由 ES 版本决定，不由实现决定。
5. **核心类型一次铺开**。不做半迁移，不加兼容 fallback。
6. **结构移动与语义变化分开提交**。纯移动单独跑全量。
7. **验证同时看头条、护栏、墙钟与范围**。全量还必须检查逐套件/逐 test ID 回退。
8. **通过率不手改**。由 `scripts/doc-numbers.sh` 从快照生成。
9. **`Gc` 不得活过所属 Heap/VM**，不得跨 VM/Realm 使用。
10. **一个功能一个提交**。提交信息写清动机、影响面和验证结果。

## 6. 文档地图

| 文档 | 用途 |
|---|---|
| 本文 | 项目边界、当前状态、命令与纪律 |
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | 当前实现地图与已知结构债 |
| [`ARCH-REFACTOR-2026-12-12.md`](ARCH-REFACTOR-2026-12-12.md) | **唯一现行主计划**（B0–B9）：翻译层、WTF-8、转换单入口与验收 |
| [`REVIEW-2026-12-12.md`](REVIEW-2026-12-12.md) | 本轮外部审查结论与逐条证据 |
| [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md) | 已完成的 P0–P6 目标设计，仅用于溯源 |
| [`PLAN.md`](PLAN.md) | 主计划索引与当前批次看板 |
| [`GC-DESIGN.md`](GC-DESIGN.md) | 当前 GC 实现、不变量与后续改造 |
| [`es6-conformance-phase2.md`](es6-conformance-phase2.md) | 当前 test262 口径、范围与验证协议 |
| [`HANDOFF-PROMPT.md`](HANDOFF-PROMPT.md) | 新会话接手入口 |
| [`IMPLEMENTATION-HANDOFF-2026-12-05.md`](IMPLEMENTATION-HANDOFF-2026-12-05.md) | 面向执行者的逐步实施、验证与停止条件 |
| `docs/archive/` | 历史计划、审查、实施日志，只用于溯源 |

历史文档中的数字、行号和“待做项”不代表当前状态，不应直接照着施工。
