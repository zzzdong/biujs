# AGENTS.md

给在本仓库工作的 AI 代理（以及新接手的人）的操作手册。项目背景、现状数字、任务计划
**不在这里复述**，看 `docs/` 下的主文档。

## 0. 项目一句话

用 Rust 写的 JavaScript 引擎，目标**严格模式 ES6**；解析器用 oxc（不自研）；明确
**不做** `eval` / 类 eval 特性 / `with`。库 + 一个 CLI（`biujs`，feature `cli`，默认开）。

## 1. 当前阶段原则（2026-11-12 起，优先于其他所有偏好）

项目处于 **v0.1-alpha 早期**，目标是**干净的架构**，不是"能跑就行"。以下五条是硬约束：

1. **允许破坏性变更**。存档兼容、内部 API、模块边界都还没有外部承诺。设计不对就重写，
   不做兼容层、不留半迁移状态（与 §5 第 7 条同一条精神）。
2. **架构问题优先用架构修**。撞到"这个语义塞进这个循环很别扭"时，先改结构（类型、
   分派表、调用边界、trait/枚举布局），再改语义。if-else 打补丁只允许用来**临时**定位
   失败原因，不允许进提交。
3. **批量改造 + 统一验证**。同类失败通常共享一个根因（同一个 dispatch 缺口、同一处
   `ToPropertyKey`、同一条 prototype 链、同一种 Early Error 漏检）。先按根因聚类、一次
   改一批，批次结束再用**一次**三级快验 + 全量收口。不要"改一条跑一次全量"，但也不把
   "必须换来几十条用例"当作准入门槛：只要修复语义、完善 ES6 或改进架构，即使只增加
   个位数用例也值得实施。批内每改完一个根因至少保证 `cargo build --release` 通过。
4. **先归因，再动手**。开工前聚合失败原因（`TEST262_FAILURES=100000
   TEST262_SUITES=<suite>`，或全量带 `TEST262_FAILURES` 跑一次落盘），按
   「一个根因 → 多少条用例」排序，优先修影响面最大且架构上正确的那个。没搞清根因就
   动手，通常只是把失败挪个位置。
5. **方向正确就不要因测试回退而放弃**。改造方向对、架构更干净时，大量回退是
   "配套没做全"或"修复点选错"的信号，不是回退方向的理由：先定位被破坏的不变量
   （如 `Operand::Symbol` 的重复读取必须共享对象，于是"每次读取都新建"是错的点，
   正确修复点是 `MakeFuncObj` 处），补齐配套后继续推进。P3 §3.3 曾因在错误层面
   新建对象回退 962 条；坚持方向、把修复移到正确层面后，逐 test ID 逐位一致且
   R1 解除 ignore。只有当证据表明**方向本身**错误时才回退。

## 2. 动手前先读

| 顺序 | 文件 | 读它做什么 |
|---|---|---|
| 1 | `docs/PROJECT.md` | 项目边界、当前数字、怎么跑、必须遵守的纪律 |
| 2 | `docs/ARCHITECTURE.md` | 当前架构（照实现写）与已知结构性弱点 |
| 3 | `docs/ARCH-REFACTOR-2026-12-12.md` | **唯一现行主计划**（B0–B9）：翻译层、WTF-8、转换单入口与验收 |
| 4 | `docs/REVIEW-2026-12-12.md` | 本轮审查结论与逐条证据（先读它才知道 B0–B9 为什么存在） |
| 5 | `docs/PLAN.md` | 当前批次状态看板 |
| 6 | `docs/ARCH-REFACTOR-2026-12-05.md` | 已完成的 P0–P6 目标设计，仅用于溯源 |
| 7 | `docs/IMPLEMENTATION-HANDOFF-2026-12-05.md` | 已完成的 P0–P6 逐步实施记录，仅用于溯源 |

test262 口径、入册规则、快照纪律在 `docs/es6-conformance-phase2.md`；
GC 设计在 `docs/GC-DESIGN.md`。`docs/archive/` 是历史日志，**只用于溯源，不要照着施工**。
2026-10-24 的历史审查已归档到 `docs/archive/ARCH-REVIEW-2026-10-24.md`，不再作为施工入口。

## 3. 常用命令

```sh
cargo build --release                    # 构建
cargo run --release -- file.js           # 跑一个脚本
cargo run --release                      # REPL（从 stdin 读）
BIUJS_DUMP=1 ./target/release/biujs f.js # 打印字节码

# 三级快验（改完先跑这三条）
cargo test --release --lib               # 单元
cargo test --release --test features     # feature 断言
cargo test --release --test guards       # 护栏
cargo test --release --test bytecode_dump  # 字节码 golden（UPDATE_GOLDEN=1 重生成）

# 全量 + 与基线逐套件对比（推荐，约 7–8 分钟）
./scripts/phase2-status.sh
./scripts/phase2-status.sh --quick       # 跳全量，只跑单元 + feature
./scripts/phase2-status.sh --update      # 完成一批后刷新基线快照（并同步 README/PROJECT 的数字）
bash scripts/doc-numbers.sh              # 单独重算 README / PROJECT 的通过率（数字不手改）
```

Windows 上用 PowerShell 版（不依赖 bash / Git Bash，功能等价）：

```powershell
pwsh -File scripts/phase2-status.ps1           # 三级 + 全量 + 逐套件对比
pwsh -File scripts/phase2-status.ps1 -Quick    # 只跑三级
pwsh -File scripts/phase2-status.ps1 -Update   # 刷新基线快照并同步文档数字
```

test262 是 git submodule（约 245 MB），首次需要：

```sh
git submodule update --init
cargo test --release --test test262_runner                          # 全量
TEST262_SUITES=Map,Set cargo test --release --test test262_runner   # 定向
cargo test --release --test test262_runner test262_at_pinned_revision  # 校验 pin
```

pin 版本记录在 `tests/test262.pin`（当前 `7e115f4`）。**不要手改 submodule 内容，
不要随手升 pin**；升 pin 的流程在 `docs/es6-conformance-phase2.md` §6.7。

`phase2-status.sh` 会自己加内存上限（单片 `ulimit` 4 GB）并分 4 片串行跑。
若手动跑全量，注意分片是独立进程；并行（`TEST262_JOBS`）实测更慢且护栏分类会漂，
默认保持 1。

## 4. 仓库结构

```
src/
  main.rs             CLI + REPL
  lib.rs              库入口（Compiler / VM / Value）
  bytecode.rs         指令集与 Module/CodeBlock
  compiler/           oxc 解析 → 语义 → lowering → IR/SSA/CFG → frame slots → codegen
  vm/                 寄存器式 VM
    mod.rs            State / Frame / 环境 / 调用 / 异常 / 生成器
    exec.rs           安全点 / step / 指令分派 / 调用驱动
    gc.rs             Heap + Gc<T> + Trace + mark-sweep + Root
    native.rs         NativeEntry / VmSlot / NativeState
    native_hosts.rs   需要 VM 的内建宿主实现
    proxy.rs          Proxy 对象与静态 trap
    atom.rs / shape.rs 属性名驻留与对象形状
    object.rs / value.rs / property.rs / prototype.rs / iterator.rs / trace.rs / utf16.rs
  builtins/           内建注册与算法实现
  host/ module/       宿主与模块边界（尚未完成）
tests/
  features.rs         聚合 tests/features/*.rs（新增 feature 测试要在它里面登记）
  guards.rs           护栏（timeout / step / memory）
  test262_runner.rs   test262 驱动器（SUITES / 特性门控 / 三档预算）
  test262/            固定 revision 的 submodule
scripts/phase2-status.sh   全量 + 逐套件回退检测
scripts/doc-numbers.sh     README / PROJECT 的通过率由基线快照生成（`--update` 会自动调用）
scripts/warning-baseline.txt  编译警告数基线（CI 门禁）
.github/workflows/ci.yml  push/PR 跑 build + 三级 + golden + 警告基线；全量是周度 scheduled
docs/                  项目文档与基线快照
```

## 5. 硬性纪律（都是事故换来的）

1. **崩溃优先于失败**。一条用例把进程带崩会带走整个分片的结果，比它单纯失败严重得多。
   任何"无界尺寸 → 大分配"的路径必须先变成 `RangeError`
   （`new ArrayBuffer(n)` / `new TA(n)` / `new TA({length:n})` / `ArraySpeciesCreate` 已这样处理）。
2. **release 是 `panic = "abort"`**。引擎里能返回 `Err` 就不要 `panic`；测试里也不要用
   `unwrap` 去赌一个本可恢复的错误。
3. **每步路径上的东西只读一次**。历史上在 `step()` 里每步读一次环境变量，造成 29% 墙钟
   回归、护栏漂移，而通过数完全没变。热路径里不要反复读 env / 全局注册表。
4. **验证必须同时看三个数**：头条（passed / skipped / failed）、护栏三计数、墙钟。
   只看头条会漏掉"通过数不变但护栏或耗时变坏"的回归。全量还必须看
   **逐套件无回退**（`phase2-status.sh` 的退出码就是判据）——
   判据是**失败数不增**，不是通过数不减：范围收缩会让通过数与执行数一起下降
   （见 5c），脚本把那种情形单独标成"范围收缩"。
5. **实现 + 解锁 + 入册三件事同批**。`test262_runner.rs` 有两套特性名单：
   `OUT_OF_SCOPE_FEATURES`（范围外，永久跳过）与 `IN_SCOPE_PENDING`（范围内但未实现）。
   落实现时从 `IN_SCOPE_PENDING` 摘掉特性标签；套件不在 `SUITES` 里就同时加进去，并
   更新 `docs/phase2-status.tsv` 快照。只做实现，进度不会体现在任何数字上；只入册不
   实现，等于往池里倒垃圾（实测 +1552 条纯失败、通过数零增长）。入册前先定向跑，通过率
   **≥ 50%** 才留下。注意标签匹配是 `starts_with` 或 `contains` 的宽松匹配，增删标签前
   对照整张表检查（`"Array.prototype.flatMap".contains("Map")` 为真，历史上踩过）。
5c. **test262 范围由版本决定，不由实现决定**（2026-11-13）。目标是 ES2015，
   所以 `OUT_OF_SCOPE_FEATURES` 按版本分组地收下**所有** ES2016+ 的 feature 标签，
   即使引擎已经顺手实现了该特性（`class-fields-public` / `object-spread` /
   `change-array-by-copy` / `set-methods` …）——"实现了"不等于"进了 ES6 承诺面"，
   把它算进通过率会让数字既不干净也不可比。纯后版本的语法套件直接不进 `SUITES`。
   新特性落地时先问一句"它在哪个版本"，再决定是摘 `IN_SCOPE_PENDING` 还是
   登记到 `OUT_OF_SCOPE_FEATURES`。
5b. **文档里的通过率不手改**。`README.md` / `docs/PROJECT.md` 的数字由
   `scripts/doc-numbers.sh` 从基线快照生成（`phase2-status.sh --update` 会自动调用），
   数字必须带上护栏预算 —— 同一份代码在不同 `TEST262_MEMORY_MB` 下通过数会差几条。
   `docs/PLAN.md` 是当前批次看板，不复制通过率；历史验收数字在 `docs/archive/`。
6. **结构变化与语义变化不要放在同一个提交里**。拆文件/搬家 = 纯移动，逻辑一行不改，
   每移动一个模块跑一次全量确认零回退。
7. **改动核心类型不要分批**。`Value` / `Object` / `Frame` 这类类型一次性铺开迁移，
   编译器会列出全部位点；半迁移状态成本更高。
8. **`Gc` 生命周期契约**：`Gc<T>` 无引用计数，任何 `Gc`（及其所在的 `Value`）
   **不得活过它所属的 `Heap` / `VM`**。堆归 `VM` 持有，分配一律显式传 `&mut Heap`；
   不要引入 `thread_local` 堆或 fallback 堆。库内 `eval` 用 `mem::forget(vm)` 兜住
   返回值的生命周期。
9. **`docs/archive/` 与源码注释里的历史文档引用只作出处**，不代表当前计划。
10. **一个功能一个提交**。修一个 bug、加一个特性、做一次纯结构移动，各是一个提交；
    不要把结构变化与语义变化、多个不相关的修复混在一起。唯一的例外是项目已定的
    "实现 + 解锁 + 入册三件事同批"——那是同一个特性的定义，不是多个特性。
    提交前跑三级快验；全量要求无逐套件回退、护栏计数不增。提交信息写清动机、
    影响面与验证结果；快照/文档与代码同批提交。

## 6. 代码约定

- edition **2024**；oxc 0.132；CFG 用 `petgraph`。不要自写 parser。
- `Object` 是**具体枚举**（不再有 `dyn`）。`Object` 尺寸上限由 `gc.rs` 断言守着，
  大变体必须装箱（例如 `GeneratorObject::suspended`）。
- 新增内建：在 `src/builtins/mod.rs` 注册 `NativeEntry`/`VmSlot`；VM 实现在
  `src/vm/native_hosts.rs`。调用与构造应使用函数对象 spec，不再新增名字分派、前缀或
  arity 旁路；legacy 迁移按主计划 P4 收口。
- 新增字节码指令：`Kind` 分类必须穷尽（`kind()` 没有兜底分支，漏登记即编译错误）；
  `src/bytecode.rs` 有元测试直接读 VM 源码，经 `vm_dispatch_sources()` 枚举文件，
  新增 dispatch 文件要同步登记。
- 字符串的 JS 可见语义按 **UTF-16 码元**；位置运算走 `src/vm/utf16.rs`，不要直接用
  Rust `String` 的字节下标或码点下标。
- Array / 类数组方法：规范要求在循环**内部**做 `HasProperty` / `[[Get]]` 的，不要先
  物化快照；同时保留 `dense_elements` 快速路径，否则大数组会明显变慢。
- 新增 feature 测试：写 `tests/features/<topic>.rs`，并在 `tests/features.rs` 里用
  `#[path = "features/<topic>.rs"] mod ...;` 登记，否则不会被编译。
- 文档与提交信息用中文没问题；提交标题沿用 `feat(scope): …` / `refactor: …` 风格。

## 7. 环境变量

| 变量 | 作用 |
|---|---|
| `TEST262_SUITES` | 逗号分隔，按子串过滤套件（定向回归） |
| `TEST262_CHUNKS` / `TEST262_CHUNK_INDEX` | 分片（每片独立进程；默认 4 片串行） |
| `TEST262_TIMEOUT_MS` | 单条用例墙钟预算；`phase2-status.sh` 默认 15000（runner 自身默认 10000），0 = 关 |
| `TEST262_STEP_LIMIT` | 单条用例指令预算，0 = 用 `DEFAULT_STEP_LIMIT` |
| `TEST262_MEMORY_MB` | 单条用例增量内存上限，默认 384，0 = 关 |
| `TEST262_JOBS` | 并行度（默认 1；实测并行更慢且护栏分类会漂，别当优化） |
| `BIUJS_DUMP` | CLI 打印编译后的字节码 |
| `BIUJS_TIMEOUT_MS` | CLI/REPL 的墙钟预算，0 = 关 |
| `BIUJS_GC_STRESS` | 每次分配都触发收集（炸 rooting bug） |
| `BIUJS_TRACE` / `BIUJS_TRACE_STEPS` / `BIUJS_TRACE_ITER` | 运行时跟踪（默认关闭，热路径只有一次原子读） |
| `BIUJS_TEST262_TRACE` | 逐条打印 test262 用例，定位崩溃用 |
| `BIUJS_TEST_MEMORY_MB` | `tests/guards.rs` 的内存预算 |

## 8. 当前方向（细节与验收看 `docs/ARCH-REFACTOR-2026-12-12.md`）

P0–P6 已完成（验收链路、Realm/GlobalEnv、strict 前端、函数身份与 GC、数组单一元素模型/
RuntimeOps/NativeSpec、EH/SSA 与 verifier、Host 边界）。**现行批次是 B0–B9**：

- **B0**：覆盖护栏——manifest 必须对每个 in-scope 目录有明确决定（Include/Exclude/Deferred），
  消灭"实现了但测不到"。
- **B1**：可重入转换的单一入口——让内建层拿不到不可重入的 `to_number`/`to_js_string`。
- **B2**：迭代器关闭与异常完成（`GetIterator` 缓存 `next`、`GetMethod` 语义、`IterClose` 传值）。
- **B3–B5**：`slice` 的显式 `undefined`、class 绑定与描述符、catch 作用域捕获。
- **B6**：字符串 **WTF-8 化**（核心类型一次铺开）+ oxc 孤立代理位解码。
- **B7**：RegExp **JS→Rust 翻译层**（保留 `regex`，不支持项显式 SyntaxError）。
- **B8–B9**：精确十进制格式化、Symbol/ToObject/Proxy 不变量等。
- 不再把继续拆 `vm/mod.rs` 当目标；先拆职责和所有权。
- **明确不做 / 后置**：NaN-boxing、JIT、分代/并发 GC、并行 test262；自研正则引擎。
