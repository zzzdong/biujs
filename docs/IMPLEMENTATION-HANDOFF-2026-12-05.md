# biujs 架构改造实施交接手册（2026-12-05）

> 本文面向后续执行者，尤其是自动化模型。目标是：**不需要理解全部 JavaScript 规范，
> 也能按固定顺序完成一个批次，并在遇到异常时正确停止。**
>
> 设计理由见 [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md)。
> 本文规定“怎么动手、怎么验证、什么时候停”。两份文档冲突时，以本文的操作步骤为准，
> 但不得改变主计划的目标架构。

---

## 1. 执行者必须遵守的规则

1. 一次只执行一个编号步骤。
2. 每一步开始前先读涉及的文件，不要凭记忆改代码。
3. 不理解的代码先搜索定义和调用点，不要猜。
4. 不新增兼容层、fallback、名字前缀或“暂时保留”的旧路径。
5. 核心类型迁移必须在同一批次完成，不能提交编译不过的半成品。
6. 不因为用例增加少而放弃正确的架构改动。
7. 不手改通过率，不削弱 test262 断言，不删除失败用例。
8. 不运行 `git reset`、`git clean`、`git push`，不自动提交，除非用户明确要求。
9. 不覆盖工作区中已有的未提交改动。
10. 遇到panic、UAF、跨堆句柄、全量进程中止，立即停止当前批次并报告。
11. 每批结束更新 [`PLAN.md`](PLAN.md) 的状态、验证结果和未完成项。
12. 不在最终报告里声称“全部通过”，除非对应命令实际成功执行并检查了输出。

### 1.1 什么时候必须停下来问人

出现以下任一情况，停止，不继续猜：

- 需求与本文设计冲突；
- 必须保留旧路径才能通过；
- 必须删除或跳过测试才能通过；
- 需要改变 test262 pin；
- 需要修改公共库 API 的外部承诺；
- 连续三次编译失败且错误没有减少；
- 连续三次测试失败无法归因；
- 出现 release panic / abort / 内存分配失败；
- 需要撤销用户未提交改动；
- 当前批次范围膨胀到两个以上不相关根因。

停止时报告：当前步骤、已改文件、失败命令、完整错误、你认为的根因、需要用户决定什么。

---

## 2. 开始前的固定流程

### 2.1 读取文档

按顺序读：

1. [`PROJECT.md`](PROJECT.md)
2. [`ARCHITECTURE.md`](ARCHITECTURE.md)
3. [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md)
4. 本文
5. 涉及 GC 时读 [`GC-DESIGN.md`](GC-DESIGN.md)
6. 涉及 test262 时读 [`es6-conformance-phase2.md`](es6-conformance-phase2.md)

不要从 `docs/archive/` 的“待做项”开始施工。

### 2.2 检查工作区

```powershell
git status --short
git log -5 --oneline
```

把手写报告写入任务记录：

```text
当前提交：
未提交文件：
本次允许修改的文件：
本次不允许修改的文件：
本次批次：
```

如果存在来路不明的未提交改动，先报告，不要覆盖。

### 2.3 建立基线

在修改任何引擎代码前运行：

```powershell
cargo build --release
cargo test --release --lib
cargo test --release --test features
cargo test --release --test guards
cargo test --release --test bytecode_dump
```

保存输出。若基线已经失败，先记录失败项，不要把基线失败算成本次改动引入。

需要全量基线时：

```powershell
pwsh -File scripts/phase2-status.ps1
```

记录：

- passed / skipped / failed / executed；
- timeout / step-limit / memory；
- 墙钟；
- 失败套件；
- 使用的 `TEST262_MEMORY_MB`。

---

## 3. 当前已知问题与回归探针

以下探针是改造前的已知失败。它们必须被修复，不得通过删除探针“解决”。

| 编号 | 场景 | 期望 | 所属批次 |
|---|---|---|---|
| R1 | 两次求值同一无捕获函数表达式 | 不相等 | P3 |
| R2 | 块级闭包共享后续写入 | 读到新值 | P2 |
| R3 | 函数内部 strict 未解析赋值 | ReferenceError | P2 |
| R4 | `join` 调用元素 `toString` | 返回用户字符串 | P4 |
| R5 | 冻结数组 `splice` | TypeError 且不修改 | P4 |
| R6 | 全局 accessor 通过标识符读取 | 执行 getter | P1 |
| R7 | `preventExtensions(globalThis)` | 对象不可扩展 | P1 |

实施 P0 时先把它们写成 feature 测试。测试文件建议：
`tests/features/architecture_regressions.rs`，并在 `tests/features.rs` 登记。

测试必须同时断言结果和错误类型，不能只断言“不 panic”。

---

## 4. P0：验收基线可信化

**目标**：让后续任何引擎改动都能被准确判定为“无回退”或“有回退”。

**允许修改**：

- `tests/test262_runner.rs`
- `tests/harness_overrides/`（仅审查，优先删除替代）
- `scripts/phase2-status.ps1`
- `scripts/phase2-status.sh`
- 新增测试与比较器文件
- 文档

**不允许修改**：`src/**` 的语言语义。

### 步骤 0.1：处理现有 runner 改动

1. 运行 `git diff -- tests/test262_runner.rs`。
2. 运行 `git status --short`。
3. 把“已有改动”和“本次 P0 改动”分开记录。
4. 不撤销、不覆盖、不混入引擎提交。

完成标准：能清楚说明当前 diff 属于谁、解决什么问题。

### 步骤 0.2：审查 harness override

1. 打开 `tests/test262_runner.rs` 的 `harness()`。
2. 打开 `tests/harness_overrides/nativeFunctionMatcher.js`。
3. 对照 `tests/test262/harness/` 或 submodule 中的官方文件。
4. 若 override 只是把 Unicode 正则改成 ASCII：
   - 删除该 override；
   - 删除 `HARNESS_OVERRIDES` 中对应条目；
   - 重新运行相关 suite；
   - 若官方 harness 导致当前引擎失败，按 test ID 登记 skip，不改断言。

完成标准：官方 harness 不被本地断言替代。

### 步骤 0.3：建立 suite manifest

建议新增 `tests/test262_manifest.json` 或 `tests/test262_manifest.rs` 中的静态表。

每条记录至少包含：

```text
suite: "built-ins/Array"
decision: "include" | "exclude"
reason: "ES2015 in scope" | "ES2016+" | "eval-only" | ...
```

要求：

- `SUITES` 中每一项必须在 manifest 有记录；
- manifest 中 `include` 项必须出现在 `SUITES`；
- 重复、未知、缺失、空目录一律返回错误；
- filter 没有匹配项必须非零退出。

不要手写两份清单后期待它们永远一致。优先让 `SUITES` 从 manifest 生成。

### 步骤 0.4：让缺失和空结果硬失败

检查 `run_suite()`：

- suite 根目录不存在：错误；
- 目录存在但没有测试：错误；
- harness 文件缺失：错误；
- walkdir 出错：错误，不静默忽略；
- 分片非零退出：错误，不仅 warning。

修改后运行：

```powershell
$env:TEST262_SUITES = 'definitely/not/a/suite'
cargo test --release --test test262_runner
```

期望：非零退出，并明确输出 unknown suite/filter。

### 步骤 0.5：输出逐 test ID 制品

建议输出 JSON Lines，每条包含：

```json
{
  "test_id": "built-ins/Array/prototype/map/example.js",
  "suite": "built-ins/Array",
  "outcome": "passed|failed|skipped",
  "reason": "...",
  "guard": "timeout|step-limit|memory|null",
  "elapsed_ms": 1
}
```

同时输出 run manifest：

```text
engine_commit
runner_hash
test262_revision
harness_hash
guard_config
suite_count
test_count
```

实现位置：

- 单条结果：`run_test()` / `run_suite()`；
- 报告：`test262_report_inner()`；
- 文件输出路径由环境变量或脚本临时目录提供；
- 不覆盖基线制品，除非明确执行更新命令。

### 步骤 0.6：实现按 test ID 的比较器

比较规则：

- 旧 passed → 新 failed：回退；
- 旧 failed → 新 passed：改善；
- 测试消失：范围变化，必须报告；
- 新测试出现：范围变化，必须报告；
- passed 与 failed 数量互相抵消：仍然是回退。

建议新增 `scripts/compare-test262.py` 或 Rust 测试工具。PowerShell 脚本只负责调用，
不在脚本里堆复杂 JSON 解析。

### 步骤 0.7：明确 panic 策略

release 是 `panic=abort`。

允许方案：

- 测试 profile 使用 unwind，仅测试驱动器依赖 `catch_unwind`；
- 或按进程中止设计，分片结束前持久化已完成结果。

不允许：继续声称 `catch_unwind` 能在 release abort 下保护进程。

### 步骤 0.8：加入 R1–R7 回归测试

按第 3 节逐条添加。测试先记录当前失败，不要求 P0 修复引擎。

### 步骤 0.9：P0 验收

运行：

```powershell
cargo test --release --test test262_runner scope_table_does_not_accidentally_skip
cargo test --release --test test262_runner test262_at_pinned_revision
pwsh -File scripts/phase2-status.ps1
```

检查：

- 官方 harness 生效；
- unknown suite 硬失败；
- 制品包含每个 test ID；
- 比较器能识别人为制造的“一通过一失败”；
- 未修改 `src/**` 语义；
- 文档与快照口径一致。

P0 完成后更新 `PLAN.md`，然后才能进入 P1。

---

## 5. P1：Realm 与 GlobalEnv

**目标**：删除跨堆 `Gc` 风险，让全局对象遵守普通对象规则。

**主要文件**：

- `src/builtins/mod.rs`
- `src/vm/mod.rs`
- `src/vm/object.rs`
- `src/vm/native.rs`
- `src/vm/native_hosts.rs`

### 步骤 1.1：列全 prototype 获取点

搜索：

```powershell
rg -n "WRAPPER_PROTOTYPES|wrapper_prototype|register_wrapper_prototype|clear_wrapper_prototypes" src
```

把每个调用点写入清单。不要只改 `to_object()`。

### 步骤 1.2：定义 Realm 数据结构

在 VM 侧新增：

```rust
struct Realm {
    global: Gc<Object>,
    global_env: GlobalEnv,
    intrinsics: Intrinsics,
    prototypes: PrototypeTable,
}
```

要求：

- Realm 归 VM 所有；
- 不在 TLS 中存 `Gc`；
- 所有 prototype 从 Realm 显式获取；
- 构造 helper 接收 `&Realm` 或具体 prototype，不按名字查全局表。

### 步骤 1.3：迁移 wrapper 构造

1. 修改 `to_object` 签名，使其接收 Realm/prototype。
2. 修改所有调用点。
3. 删除 `WRAPPER_PROTOTYPES`、register/clear/wrapper 函数。
4. 搜索确认这些符号全部消失。

### 步骤 1.4：迁移数组、函数、迭代器构造

对每个构造点：

1. 找到 `ArrayObject::new()`、`new_function_object()`、迭代器构造；
2. 显式传入对应 prototype；
3. 不保留“拿不到就查 TLS”的分支。

### 步骤 1.5：重做 GlobalObject 存储

要求：

- descriptor 是唯一事实来源；
- `own_keys` 使用稳定顺序；
- `is_extensible` 读取真实状态；
- `prevent_extensions/freeze/seal` 真正修改状态；
- 属性访问遵循 accessor/Proxy 规则。

### 步骤 1.6：修复 GlobalEnv 标识符读取

把裸标识符读取从 `descriptor.value.clone()` 改为 VM 的对象记录读取路径。

必须覆盖：

- data property；
- getter；
- Proxy；
- 不存在名字的 ReferenceError；
- 不可解析名字的严格赋值错误。

### 步骤 1.7：添加双 VM 测试

测试场景：

1. 创建 VM A；
2. 创建 VM B；
3. A 创建 wrapper/array；
4. 析构 B；
5. 验证 A 的 prototype 仍属于 A；
6. 修改 A 的 intrinsics；
7. 创建新 VM C，验证 C 不继承 A 的修改。

### 步骤 1.8：P1 验收

运行 R6/R7、双 VM 测试、定向 Object/Array suite，再跑全量。

通过条件：

- TLS 符号消失；
- 无跨堆 prototype；
- 全局 accessor 与完整性正确；
- 全量无回退，护栏不增。

---

## 6. P2：Strict frontend 与 Binding

**目标**：严格模式成为前端契约，binding 成为编译期身份。

**主要文件**：

- `src/compiler/parser.rs`
- `src/compiler/mod.rs`
- `src/compiler/semantic.rs`
- `src/compiler/symbol.rs`
- `src/compiler/lowering/mod.rs`
- `src/bytecode.rs`
- `src/vm/exec.rs`
- `src/vm/mod.rs`

### 步骤 2.1：固定 strict script parser

1. 在 `parser.rs` 使用 oxc strict script SourceType。
2. 删除 `Compiler::compile` 中顶层 directive 推导 `strict` 的逻辑。
3. 删除 `Module::strict` 字段。
4. 修改所有读取点，使严格赋值/delete 只有一条规则。

### 步骤 2.2：补早期错误遍历

逐类检查 AST 节点：

- 函数声明/表达式/箭头；
- 类方法；
- 数组元素；
- 调用参数；
- 成员表达式；
- sequence；
- switch/case；
- do-while；
- try/catch/finally；
- 模板与 tagged template。

每个节点必须有显式处理或 oxc 已覆盖的证据。禁止只遍历部分节点。

### 步骤 2.3：lowering 改为 Result

1. `lower_program`、`lower_statement`、`lower_expression` 返回 `Result`。
2. 所有 `_ =>` 分支返回 `CompileError`。
3. 删除 `for-await` 当 `for-of` 执行等静默降级。
4. 错误携带真实 span/line/column。

### 步骤 2.4：引入 ScopeTree/BindingId

编译期：

```rust
BindingId(u32);
ScopeKind { Script, Function, Block, Catch, ForIteration, Parameter }
ScopeNode { bindings, parent, children }
```

运行期：

```rust
Environment::Declarative(HashMap<BindingId, EnvCell>)
Environment::Function { parent, bindings }
Environment::Global(GlobalEnv)
```

要求：运行期查找不再依赖名字字符串。

### 步骤 2.5：迁移捕获

1. 普通块级闭包捕获 `EnvCell`。
2. `for (let ...)` 每轮创建 environment。
3. 参数默认值与函数体 var 环境分离。
4. 删除 `copy_fallback`。
5. 删除按名字猜测 `const_names/script_consts` 的分支。

### 步骤 2.6：迁移全局与声明

- `var`/函数声明 → GlobalObject；
- 顶层 `let/const/class` → script declarative record；
- “声明”与“赋值”使用不同指令或明确初始化路径，不靠 undefined 启发式。

### 步骤 2.7：P2 验收

运行 R2/R3，并覆盖：

- 块级函数；
- 循环闭包；
- shadowing；
- TDZ；
- 参数默认值；
- 顶层 lexical；
- 严格早期错误。

全量无回退后才能进入 P3。

---

## 7. P3：函数身份、FunctionCode 与 GC

**目标**：函数和字节码只有一个身份模型。

**主要文件**：

- `src/bytecode.rs`
- `src/compiler/mod.rs`
- `src/compiler/codegen.rs`
- `src/vm/value.rs`
- `src/vm/mod.rs`
- `src/vm/exec.rs`
- `src/vm/object.rs`
- `src/vm/gc.rs`

### 步骤 3.1：FunctionCode 按函数独立持有

1. 新增 `FunctionCode`，拥有 instructions/constants/eh/metadata。
2. `Module` 只保留函数表、共享常量和模板。
3. 函数内 pc 改为局部 pc。
4. 删除拼接全局指令流的 pc 平移白名单。
5. Frame 保存当前 `FunctionCode` 和局部 pc。

### 步骤 3.2：增加 Module verifier

检查：

- 函数 id 有效；
- 常量/template id 有效；
- 跳转不越界、不跨函数；
- EH 区域属于当前函数；
- terminator 合法；
- 栈效果匹配。

`Compiler::compile` 返回前调用 verifier。

### 步骤 3.3：删除 Value::Function

1. 删除 `Value::Function(u32)`。
2. 删除 `func_objs`。
3. 删除裸 id 与 boxed function 相等性特判。
4. 每次函数表达式求值创建新对象。
5. 函数声明按环境初始化规则创建对象。
6. 搜索全仓 `Value::Function`，结果必须为零。

### 步骤 3.4：Frame 拥有寄存器窗口

1. 开帧时按 `stack_size` 分配窗口。
2. 删除 call-save Push/Pop 临时保存。
3. 生成器快照保存 frame，不复制全局寄存器。

### 步骤 3.5：GC 句柄身份

1. 在 `Gc` 中加入 generation 或等价身份。
2. 槽复用后旧句柄返回错误。
3. 所有 `Value::Object` 访问经过身份检查。

### 步骤 3.6：完整 RootScope

1. 枚举所有原生回调路径。
2. 每个可能跨安全点的 Rust 局部 `Value` 立即登记 root。
3. 只有全部入根后才删除 `invoke_boundaries` 闸门。
4. `Trace` 改为 fallible；借用冲突放弃本轮。

### 步骤 3.7：P3 验收

运行：

```powershell
$env:BIUJS_GC_STRESS = '1'
cargo test --release --test features
Remove-Item Env:BIUJS_GC_STRESS
```

同时运行 R1、函数 identity/bind/construct/generator、坏字节码测试和全量。

通过条件：无裸函数 ID、无跨函数 pc、无槽复用别名、GC stress 全绿。

---

## 8. P4：数组、RuntimeOps 与 NativeSpec

**目标**：对象修改和规范转换只有一条路径。

### 步骤 4.1：统一数组元素存储

实现：

```rust
enum IndexedElements {
    Dense(Vec<Element>),
    Holey(Vec<Element>, BitSet),
    Sparse(BTreeMap<u32, Element>, u32),
}
enum Element { Value(Value), Accessor(Accessor), Hole }
```

要求：

- get/set/has/delete/define 使用同一套规则；
- 直接 `Vec` 变更器必须检查 frozen/sealed/length_writable；
- 删除 `drop_index_property_entries`；
- 大 index 走 sparse，不直接 TypeError；
- 保留满足安全条件的 dense 快路径。

### 步骤 4.2：定义 RuntimeOps

最低限度：

```text
to_primitive, to_number, to_string, to_property_key,
to_object, get_method, length_of_array_like,
get, set, has_property, delete_property, define_property,
get_iterator, iterator_close
```

纯算法可继续用 `Heap`；可能执行用户代码时必须用 RuntimeOps。

### 步骤 4.3：迁移 ToPrimitive/ToString

1. 找到所有 `to_js_string`、`to_number`、`JSObject::to_primitive` 调用。
2. 区分纯内部计算与 JS 可见转换。
3. JS 可见转换全部走 RuntimeOps。
4. 删除会静默回退 `"[object Object]"` 的 helper。

### 步骤 4.4：NativeSpec 非 Option 化

```rust
struct NativeSpec {
    call: Option<CallImpl>,
    construct: Option<ConstructImpl>,
    length: u16,
    display_name: &'static str,
}
```

迁移顺序：

1. 无 entry 的全局函数/构造器；
2. `LegacyProto`；
3. `VmTypedArray(&str)`；
4. `ErrorCtor(&str)`；
5. `RegExpGetter(&str)`；
6. 元数据/arity；
7. 一次性删除旧名字分派。

### 步骤 4.5：解除模块环

1. 列出 `builtins -> vm` 与 `vm -> builtins` 的实际依赖。
2. 下移 Value/Object/PropertyKey/RuntimeError/NativeFunctionObject 等底层类型。
3. builtins 只依赖底层类型和 RuntimeOps 端口。
4. VM 提供 RuntimeOps 实现和注册编排。

### 步骤 4.6：P4 验收

运行 R4/R5，覆盖冻结/密封/accessor/hole/大稀疏数组，搜索确认：

```text
LegacyProto = 0
entry == None = 0
strip_prefix = 0（分派路径）
名字 arity 表 = 0
```

全量无回退。

---

## 9. P5：EH/SSA、帧几何与字节码验证

### 步骤 5.1：显式 exception edge

```rust
enum EdgeKind { Normal, Exception }
struct Edge { kind: EdgeKind, target: BlockId, args: Vec<Value> }
```

每条边独立 args，phi 按前驱边索引。

### 步骤 5.2：IR verifier

检查：

- use 有唯一定义；
- phi 参数数量等于前驱边数量；
- EH handler 边完整；
- terminator 与 CFG 后继一致；
- 不存在遗留旧版本变量。

codegen 遇到参数数量不匹配必须报错，不用 `zip` 截断。

### 步骤 5.3：OpInfo

从 `define_instrs!` 派生：

- 操作数布局；
- Kind；
- pc 角色；
- 栈效应；
- 是否可调用/可抛出。

不要再手写第二张行为表。

### 步骤 5.4：Frame-owned continuation

1. Frame 拥有 EH 水位、寄存器窗口、environment。
2. 生成器保存 frame-owned continuation。
3. 恢复只安装 frame，不覆盖 VM 全局 `rbp/rsp`。
4. 删除绝对栈几何快照特例。

### 步骤 5.5：P5 验收

必须覆盖：

- 嵌套 try/catch/finally；
- catch 内再 throw；
- 跨函数传播；
- finally return；
- 生成器在不同调用深度恢复；
- 畸形模块受控失败；
- 字节码 golden 与全量。

---

## 10. P6：Host 与编译器决策

### 步骤 6.1：最小 Host

```rust
trait Host {
    fn print(&mut self, channel, text);
    fn install_globals(&mut self, realm);
}
```

先支持 CLI 和 test262，不追求通用模块系统。

### 步骤 6.2：迁出 console 与 $262

- console 由 host 注册；
- `$262.detachArrayBuffer` 由 test262 host 注册；
- 语言 VM 不默认依赖进程级 console 状态。

### 步骤 6.3：module 明确边界

要么实现最小 loader trait，要么明确返回 NotImplemented。不留 TODO 空壳误导使用者。

### 步骤 6.4：AST 直出 spike

只有在 P2/P5 稳定后才做。比较：

- 支持覆盖率；
- LOC；
- 编译时间；
- 维护成本。

覆盖不等价就保留 IR/SSA，不强行重写。

---

## 11. 每批验证命令

```powershell
cargo build --release
cargo test --release --lib
cargo test --release --test features
cargo test --release --test guards
cargo test --release --test bytecode_dump
pwsh -File scripts/phase2-status.ps1
```

定向 suite：

```powershell
$env:TEST262_SUITES = 'built-ins/Array,built-ins/Object'
cargo test --release --test test262_runner
Remove-Item Env:TEST262_SUITES
```

失败明细：

```powershell
$env:TEST262_FAILURES = '100000'
cargo test --release --test test262_runner -- --nocapture
Remove-Item Env:TEST262_FAILURES
```

### 11.1 通过条件

同时满足：

- 命令退出码为 0；
- 无逐 test ID 回退；
- 护栏不增；
- 无 abort/UAF；
- 范围变化已解释；
- 新架构没有 legacy fallback；
- 文档已更新。

### 11.2 失败处理

1. 保存完整输出。
2. 判断是基线失败、本次引入还是预算漂移。
3. 定向复现。
4. 归因到单一根因。
5. 修复后重跑该根因的定向测试。
6. 批末再跑全量。
7. 不通过就回退整个提交，不叠加补丁。

---

## 12. 常见错误与正确动作

| 现象 | 正确动作 |
|---|---|
| 编译报字段不存在 | 搜索所有构造点，一次迁移完整 |
| 测试失败数量增加 | 看 test ID，不只看套件总数 |
| 通过数下降但执行数也下降 | 检查范围收缩，不自动判失败 |
| memory guard 增加 | 先确认预算和基线，再查分配路径 |
| release 进程直接退出 | 当 crash 处理，停止批次 |
| `borrow_mut` panic | 不改成 unwrap，设计受控借用或 RootScope |
| 新功能要改五张表 | 停止，先收敛为单一 spec/op |
| 只能靠跳过用例通过 | 停止，报告真实缺口 |
| 旧档/旧字节码不兼容 | 本项目允许破坏性变更，不加兼容层 |

---

## 13. 提交要求

除非用户明确要求，不自动提交。若要求提交：

1. 一个根因一个提交；
2. 核心类型迁移不得跨提交；
3. 纯移动与语义变化分开；
4. 提交前跑完整批次验证；
5. 提交信息包含：
   - 动机；
   - 影响面；
   - 验证命令与结果；
   - 已知偏差；
6. 快照、文档与代码同批提交；
7. 不推送远端，除非明确要求。

推荐标题：

```text
refactor(realm): make intrinsics VM-owned
refactor(bindings): replace name snapshots with binding cells
refactor(functions): unify function identity and local bytecode
refactor(native): remove legacy name dispatch
```

---

## 14. 每批交付报告模板

```text
批次：P?
目标：
开始提交：
结束提交（若提交）：

修改文件：
- ...

完成步骤：
1. ...
2. ...

删除的旧路径：
- ...

新增测试：
- ...

验证结果：
- cargo build --release：
- cargo test --release --lib：
- cargo test --release --test features：
- cargo test --release --test guards：
- cargo test --release --test bytecode_dump：
- phase2-status：
- GC stress（如适用）：

全量数据：
passed / skipped / failed / executed：
timeout / step-limit / memory：
墙钟：
逐 test ID 回退：
范围变化：

未完成项：
- ...

风险/偏差：
- ...

下一步：
- ...
```

---

## 15. 当前执行者的第一个任务

P0/P1 已于 2026-12-05 完成（见 `PLAN.md`）：P0 落地验收链路；P1 删除 TLS 原型表、
修复全局 accessor 与完整性、新增双 VM 隔离测试；全量 17921/10655/422，无回退。

P2 的 §6 步骤 2.1 已完成（2026-12-05）：逐函数 strict 落在 `FnFlags.strict`，
`Module.strict` 删除，R3 解除 ignore；全量 17921/10655/422 无回退。

P2 的 R2 也已完成（2026-12-05）：块级被捕获的 `let` 在声明点建 cell、块退出时
`PopEnvCell` 回收；函数级 captured local 仍在 prologue 建 cell；`for (let)` 头保持
每轮 copy 语义（test262 `for/scope-body-lex-open` 钉住）。R2/R3 均已解除 ignore。

P2 的 2.2/2.3 早期错误补缺与 2.6 已完成（2026-12-05）：for-await 与顶层
`new.target` 编译期拒绝；新增 `DeclareGlobalVar` 指令，hoisted `var` 创建不可配置
全局属性且不再覆盖已有只读属性，`StoreEnv` 的 "undefined 猜测声明" 启发式删除。
全量 17924/10655/419，无回退、改善 3 条。

P2 §2.4 已完成（2026-12-06）：编译期 `BindingId(u32)` 全量替换按名字查环境——
`src/compiler/binding.rs` 的 BindingTable 在 script/nested lowerer 间共享；IR 的
LoadEnv/StoreEnv/InitLexical/MakeCell/ClosureVar 等指令直接带 binding id；
`Module.bindings` 是 id→name 的唯一表；VM 的 `script_env` / `closure_var_stack` /
`FunctionObject.captured_vars` / `GeneratorObject.closure_maps` 全部按 u32 索引。
全量 17924/10655/419，逐 test ID 回退 0。

P2 §2.5 已完成（2026-12-06）：`copy_fallback` 从 IR/字节码/VM 全链路删除，
所有捕获绑定都有真实 cell。for 头绑定每轮建 cell、在 update 前复制到下一轮、
出口回收；init 闭包与首轮 test 隔离（for/scope-body-lex-open）；具名函数表达式名
纳入函数级捕获。全量 17925/10655/418，逐 test ID 回退 0、改善 1。

P2 的 lowering 全面 `Result` 化未单独实施：审计确认 ES2015 范围内无静默降级
（剩余 warn 全是 ES2016+ 特性或不可达防御分支），具体缺口已按根因逐批修复
（for-await、new.target、undefined 启发式、copy_fallback）。

P2 全部完成，下一批从 P3 开始。
**不要同时修改 Value、FunctionCode 或 NativeSpec。**
