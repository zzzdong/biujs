# biujs 架构改造设计与执行计划（2026-12-05）

> 审查基线：`develop` @ `b332a07`，以及当时工作区中未提交的
> `tests/test262_runner.rs` / `tests/harness_overrides/`。
>
> 本文是下一阶段架构改造的施工依据。`docs/archive/ARCH-REVIEW-2026-10-24.md` 保留为历史审查；
> 其中已经完成的事项不再重复执行，与当前代码冲突的判断以本文和当前源码为准。
>
> 项目边界不变：**严格模式 ES2015（ES6）**，明确不做 `eval`、类 eval 特性、`with`、
> 动态 `Function` 编译。后 ES2015 特性不因“已经实现”而进入 ES6 承诺分母。

---

## 0. 文档与批次状态

本文是唯一现行主计划；批次完成情况同步维护在 [`PLAN.md`](PLAN.md)。

- P0/P1 已完成（2026-12-05）：P0 落地官方 harness 恢复、ES2015 suite manifest、逐
  test ID 制品与比较器、R1–R7 回归；P1 删除 TLS 原型表（Realm 入 Heap）、修复全局
  accessor 与完整性（R6/R7）、新增双 VM 隔离测试。P2–P6 未完成；
- `b332a07` 已提交 test262 strict scope 收口；P0 在其上补齐了制品、manifest 与 harness
  复核，并消除了 3 对父子套件的重复计数（15 个重复 test ID）；
- 文档整理后，旧 `PLAN.md`、`REFACTOR-HEAP-GC.md`、2026-10-24 审查和第二阶段一致性
  日志均已移入 `docs/archive/`，不再作为施工入口。

---

## 1. 改造动机与原则

### 1.1 核心判断

当前架构的基本方向是正确的：

- 字节码是源码与 VM 之间的运行期契约；
- Atom / Shape 已经进入属性存储；
- `Heap + Gc<T> + Trace` 的精确根集方向正确；
- EH 使用侧表，而不是靠 pc 区间猜嵌套；
- `NativeEntry` 把实现绑定到函数对象身份，方向正确；
- test262 已有分片、护栏、逐套件快照和 CI 基础。

但当前实现仍存在同一语义的**多个权威来源**：

| 语义 | 当前多套来源 | 已确认后果 |
|---|---|---|
| 严格模式 | parser 模式、语义扫描、`Module::strict`、VM 分支 | 函数内部 strict 赋值不抛错 |
| 词法绑定 | 名字、stack slot、`EnvCell`、扁平 script/global 表、复制捕获 | 块级闭包读到旧值 |
| 函数身份 | `Value::Function(id)`、`FunctionObject`、`func_objs` memo | 函数表达式错误共享对象 |
| 全局环境 | `globals` 裸 descriptor 表、`GlobalObject`、VM 名字查询 | accessor 不执行、全局永远可扩展 |
| Realm | VM 字段、`Builtins`、线程局部 prototype 表 | 跨 VM 使用跨堆 `Gc` 的风险 |
| 数组元素 | `elements`、`holes`、`properties`、直接 `Vec` 变更器 | 描述符丢失、冻结数组仍可修改 |
| ToPrimitive / ToString | VM 正确实现、`Value` 近似实现、`JSObject` 不可重入实现 | `join` 不调用用户 `toString` |
| 异常数据流 | 一份共享 successor args、`zip` 截断、无 verifier | 多 handler 时 phi 参数可能错位 |
| 内建分派 | `NativeEntry`、legacy 名字表、构造名字 switch、arity 表 | 新增/迁移方法仍需同步多处 |
| 验收范围 | 文档承诺面、runner `SUITES`、harness override、聚合快照 | 通过率不能代表完整 ES6 覆盖 |

继续用局部 `if` 修补这些分叉，会让每个新特性同时继承多套语义。改造目标不是增加功能，
而是让每条语义只有一个所有者。

### 1.2 硬原则

1. **允许破坏性变更**：内部 API、字节码和对象布局均可一次改完；不做运行时兼容分支，
   不留“新路径优先、旧路径兜底”的半迁移状态。
2. **架构问题用架构修**：身份、作用域、环境、completion、分派必须由类型和边界表达，
   不能由方法名前缀、对象形状猜测或启发式补丁表达。
3. **核心类型一次铺开**：`Value`、`Frame`、`FunctionCode`、`Realm` 等变更在一个批次内
   完成全仓迁移，利用编译器找出所有调用点。
4. **按根因聚类，统一验证**：一个批次解决一个根因。批内以编译和定向测试迭代，批末跑
   三级快验与全量；不要求一个批次必须增加几十条用例。
5. **正确性先于性能**：不先做 NaN-boxing、JIT、分代 GC、内联缓存或并行 test262。
6. **结构移动与语义变化分开提交**：纯移动只移动代码；语义变化必须能独立说明行为差异。
7. **文档数字不手改**：通过率仍由 `scripts/doc-numbers.sh` 从快照生成。本文不复制易漂移的
   当前通过数作为改造验收目标。

---

## 2. 已复现的问题与证据

以下探针在当前 release 构建上实际运行过。它们应成为改造前的回归护栏。

| 编号 | JS 探针 | 规范期望 | 当前结果 | 根因 |
|---|---|---|---|---|
| R1 | `function make(){return function(){}}; make() === make()` | `false` | `true` | 无捕获函数表达式按 `func_id` memo |
| R2 | 块内创建闭包后修改捕获的 `let`，再调用闭包 | 新值 `1` | 旧值 `0` | block binding 被复制捕获 |
| R3 | `function f(){'use strict'; missing=1;} f()` | `ReferenceError` | 不抛错 | strictness 只有模块级顶层 directive |
| R4 | `[{toString(){return 'x'}}].join()` | `"x"` | `"[object Object]"` | `join` 使用近似 ToString |
| R5 | `Object.freeze(a); a.splice(0,1)` | `TypeError`，数组不变 | 不抛错，长度改变 | 快速变更器绕过完整性检查 |
| R6 | 定义全局 accessor 后通过裸标识符读取 | 执行 getter | `undefined` | GlobalEnv 直接读 descriptor.value |
| R7 | `Object.preventExtensions(globalThis)` 后检查 | 不可扩展 | 仍可扩展 | GlobalObject 完整性操作为空 |

关键源码位置：

- R1：`src/vm/exec.rs` 的 `MakeFuncObj`，`src/vm/mod.rs` 的 `materialize_function`。
- R2：`src/compiler/lowering/mod.rs` 的 `ClosureVar copy_fallback`。
- R3：`src/compiler/parser.rs` 的 `SourceType::cjs()`，`src/compiler/mod.rs` 的模块级
  `strict` 推导，`src/bytecode.rs` 的 `Module::strict`。
- R4：`src/vm/native_hosts.rs` 的 `join` 分支使用 `Value::to_js_string()`。
- R5：`src/builtins/array.rs` 的 `array_splice` 直接调用 `ArrayObject::splice`。
- R6：`src/vm/mod.rs` 的 `get_global` 直接取 `descriptor.value`。
- R7：`src/vm/object.rs` 的 `GlobalObject` 实现中 `is_extensible` 恒真、
  `prevent_extensions` 为空。

此外，`src/builtins/mod.rs` 的 `WRAPPER_PROTOTYPES` TLS 保存 `Gc<Object>`，并由
`to_object` 直接装入当前堆对象。同线程多 VM 交错创建/析构时存在跨堆 prototype 和悬垂
句柄风险。这是内存所有权问题，优先级高于普通语义缺口。

---

## 3. 目标架构

### 3.1 总体分层

```text
oxc strict frontend
  │
  ├─ ScopeTree / BindingId / Span / CompileError
  │
  ▼
IR + CFG
  │  normal edge / exception edge 显式区分
  ▼
IR verifier
  │
  ▼
FunctionCode { instructions, constants, eh, metadata }
  │
  ▼
Module verifier / dumper

Realm（归 VM 所有）
  ├─ GlobalObject + GlobalEnv
  ├─ Intrinsics / Prototypes
  └─ Heap + Atoms + Shapes + Gc

VM
  ├─ Frame / Environment / Completion
  ├─ RuntimeOps（唯一规范操作入口）
  └─ NativeSpec（唯一调用/构造分派）

Host
  └─ console / I/O / test262 专用能力
```

### 3.2 保留与改变的边界

**保留**：

- oxc 负责解析和前端语义检查，不自研 parser；
- IR/SSA/CFG 暂不删除；
- 字节码作为运行期契约；
- 非移动 mark-sweep GC 与精确根集；
- `Object` 具体枚举，不引入 `dyn` 对象模型；
- Atom / Shape / dictionary fallback；
- 分片串行 test262 与三档护栏。

**改变**：

- 所有源码固定按 strict ES2015 前端处理；
- 函数、常量、EH、局部 pc 归 `FunctionCode`；
- 函数只是对象，不再有裸函数 ID 值；
- 闭包捕获 binding/environment，不捕获值快照；
- Realm 是 prototype 和 global 的唯一所有者；
- builtin 通过 `RuntimeOps` 执行可重入规范操作；
- native 元数据和实现字段化，不再从名字解析；
- 编译器不支持必须报错，不得静默生成占位语义；
- 验收以逐 test ID 制品为准。

---

## 4. 分项设计

### 4.1 Strict frontend 与错误模型

- parser 使用 strict script 模式，不再使用 `SourceType::cjs()` 暗示 sloppy。
- 删除 `Module::strict`。严格赋值、严格 delete 等规则成为唯一运行期规则。
- oxc parser/semantic 承担 strict early errors；自有 semantic 只补 oxc 未覆盖的规则。
- `with`、动态 `Function`、`eval` 在边界明确拒绝。
- lowering 全链路返回 `Result`，错误带真实 `Span`。
- 不支持节点必须返回 `CompileError`；禁止 `null`、`true`、空语句或“按近似语法执行”等兜底。
- 后 ES2015 语法可以保留扩展实现，但必须与 ES6 支持清单分开报告。

验收：

- R3 通过；
- 无顶层 directive 时严格早期错误仍完整出现；
- 数组、调用参数、成员表达式等嵌套位置不会漏掉 early error；
- 任一 lowering catch-all 均不能静默成功。

### 4.2 Scope、Binding 与 Environment

编译期引入：

```text
BindingId
ScopeKind { Script, Function, Block, Catch, ForIteration, Parameter }
ScopeNode { bindings, parent, children }
ResolvedName { binding, depth }
```

运行期引入：

```text
Environment
  ├─ Declarative { BindingId -> EnvCell }
  ├─ Function { captured environment, bindings }
  └─ Global { GlobalObject + declarative record }
```

规则：

- 名字只用于源码、诊断和反射；运行期查找使用 binding 身份。
- 普通块级闭包共享同一个 `EnvCell`。
- `for (let ...)` 每轮创建新 environment，但轮内所有读写共享本轮 binding。
- 块级函数在块入口按规范初始化。
- 参数默认值环境与函数体 var 环境分离。
- 顶层 `var`/函数声明进入 GlobalObject；顶层 `let`/`const`/`class` 进入 script
  declarative record。
- 删除 `copy_fallback`、`script_consts`、按名字推断声明/赋值等启发式。

验收：R2、块级函数、循环闭包、shadowing、TDZ、参数默认值捕获均有独立断言。

### 4.3 Realm 与 GlobalEnv

```text
Realm {
    global: Gc<Object>,
    global_env: GlobalEnv,
    intrinsics: Intrinsics,
    prototypes: PrototypeTable,
}
VM {
    realm: Realm,
    heap: Heap,
    ...
}
```

- 删除 `WRAPPER_PROTOTYPES` TLS。
- 所有 wrapper、数组、函数、迭代器构造显式从 Realm 获取 prototype。
- `VM::run` 不跨 run 复用上一个 realm 的可变 intrinsics 状态。
- `GlobalObject` 使用普通对象记录，拥有真实描述符、键序和完整性状态。
- 全局标识符读取通过 GlobalEnv 的对象记录路径执行 accessor / Proxy 规则。
- `preventExtensions`、`freeze`、`seal`、`own_keys` 与普通对象一致。
- Realm 归 VM 所有；`Gc` 不得跨 VM/Heap 使用。

验收：R6/R7、双 VM 交错创建与析构、realm 修改隔离、跨堆 prototype 静态检查。

### 4.4 统一函数身份与 FunctionCode

一次性删除：

- `Value::Function(u32)`；
- `func_objs` memo；
- `current_code` 作为函数身份权威；
- “裸函数 ID / boxed function”相等性特判；
- 函数调用/构造/生成器判定中的双表示分支。

新形态：

```text
Value::Object(Gc<Object>)       // 函数也是对象
FunctionObject {
    code: Rc<FunctionCode>,
    environment: EnvironmentRef,
    ...
}
FunctionCode {
    instructions: Box<[Instr]>,
    constants: Box<[Constant]>,
    eh_regions: Box<[EhRegion]>,
    metadata: FunctionMetadata,
}
Module {
    functions: Box<[Rc<FunctionCode>]>,
    templates: ...,
}
```

- 每次函数表达式求值创建新函数对象；函数声明的对象身份由环境初始化规则决定。
- Frame 持有当前 `FunctionCode` 和局部 pc。
- 跳转目标在函数内解析，不允许跨函数。
- 删除拼接全局指令流时的手工 pc 平移白名单。
- 越界 pc 是 invariant error，不等于正常返回。

该批次与字节码 per-function 化一起完成，避免只删 `Value::Function` 后函数 ID 仍依赖全局
`Module.instructions`。

### 4.5 对象与数组的单一元素模型

普通对象继续使用 Shape slots + attrs + dictionary fallback，不重写所有 exotic。

数组改为统一的 indexed-property 模型：

```text
IndexedElements
  ├─ Dense(Vec<Element>)
  ├─ Holey(Vec<Element>, hole bitset)
  └─ Sparse(index map + length)
Element { Value, Accessor, Hole }
```

- 所有 get/set/has/delete/define 使用同一索引规则。
- 直接 `Vec` 变更器只能作为内部原语，且必须经过完整性检查和 descriptor 处理。
- 禁止 `drop_index_property_entries` 静默丢弃非默认描述符。
- 删除 `MAX_DENSE_ELEMENTS` 把大数组直接变成 TypeError 的行为，改走稀疏模式。
- 保留 dense 快速路径，但快速路径必须满足“无 accessor、无需观察描述符”的明确条件。

验收：R5、冻结/密封数组、索引 accessor、hole/prototype 交互、大稀疏 index。

### 4.6 RuntimeOps 与 NativeSpec

`RuntimeOps` 是 builtin 可重入语义的唯一入口，至少包括：

```text
to_primitive(hint)
to_number / to_string / to_property_key
to_object
get_method
length_of_array_like
get(O, P) / set(O, P, V, receiver)
has_property / delete_property / define_property
iterator_close / get_iterator
```

约束：

- `Value` 和 `JSObject` 不再提供会静默近似 JS 转换的 helper。
- 纯算法可以接收 `Heap`；一旦可能执行用户代码，必须通过 `RuntimeOps`。
- 删除按方法名决定参数转换角色的表；转换发生在算法规定的步骤。

Native 函数对象持有非 Option 的完整 spec：

```text
NativeSpec {
    call: Option<CallImpl>,
    construct: Option<ConstructImpl>,
    length: u16,
    display_name: &'static str,
}
```

- `name` 只作为可观察元数据，不参与行为选择。
- `TypedArray`、`Error`、`RegExpGetter` 使用穷尽枚举，不再存字符串。
- 调用与构造都从函数对象 spec 分派。
- 删除 `LegacyProto`、`entry == None` 回退、名字 arity 表、前缀解码和构造名字 switch。
- 消除 `vm` 与 `builtins` 的双向模块依赖；底层类型与端口下移，VM 提供实现。

验收：新增一个原型方法只需注册 spec 和实现；分派路径不存在 `strip_prefix`、按名字猜
receiver、`LegacyProto` 或 entry 回退；R4 通过。

### 4.7 EH、SSA、Frame 与 GC

CFG 边显式分类：

```text
Edge { kind: Normal | Exception, target, arguments }
```

- phi 按前驱边索引，不再使用一个块的一份共享 args。
- verifier 检查 use 定义、phi 参数数量、EH handler 边、terminator 与后继一致性。
- codegen 不得用 `zip` 静默截断参数；数量不匹配是编译错误。
- Frame 拥有寄存器窗口、pc、environment、EH 水位和挂起状态。
- 生成器保存 frame-owned continuation，不保存绝对 VM `rbp/rsp`。
- completion 显式表示 normal/return/throw/break/continue，不再散落在多个快照字段中。

GC：

- 原生回调使用 RAII `RootScope`，最终撤掉 `invoke_boundaries` 的全局收集闸门。
- `Trace` 可失败；借用冲突表示本轮收集重试，不得静默漏 mark。
- 为 `Gc` 增加代次或等价身份校验，禁止槽复用后旧句柄静默别名。
- 运行期对象访问返回受控错误；release 下不得因可恢复借用错误 abort。
- 不引入移动、分代、并发或并行收集。

### 4.8 字节码验证、Dump 与 Host

- 从现有指令宏派生 `OpInfo`，不手写第二张行为表。
- `Module::verify()` 检查函数范围、跳转、常量/函数/template id、EH、terminator 和栈效果。
- compiler 返回 Module 前强制执行 verifier。
- CLI 的 run/dump/verify 共用同一验证入口；dump 输出完整执行元数据。
- `Host` 负责 console、I/O 和 test262 `$262` 等能力；语言 VM 不默认依赖具体宿主。
- `module/` 若仍无实现，必须明确返回 NotImplemented，不保留误导性空壳。

---

## 5. 执行批次

每个批次独立提交、独立验收。批次内可以多次编译和定向测试；批末统一快验与全量。
核心类型迁移必须在同一批次内完成，不拆成“先改一半、下次再补”的提交。

### P0 — 验收基线可信化

**目标**：在任何引擎改造前，保证能识别真实回退。

任务：

1. `b332a07` 已提交 runner 的 strict scope 收口；工作区中进一步的
   `tests/test262_runner.rs` 与 `tests/harness_overrides/` 改动单独处理，不与引擎结构改造
   混在同一提交。
2. 恢复官方 harness；`nativeFunctionMatcher.js` 的 ASCII override 不得替代官方 Unicode
   断言。无法执行的用例按 test ID 显式 skip。
3. 建立 ES2015 suite manifest，逐项记录纳入/排除理由。
4. missing suite、空 suite、未知 filter、重复 suite、非零分片退出、缺摘要一律硬失败。
5. runner 输出机器可读逐 test 结果：id、outcome、reason、guard、耗时。
6. 比较器按 test ID 识别状态迁移，禁止通过数增减互相抵消。
7. 将 R1–R7 加入 feature 回归。
8. 明确 release `panic=abort` 下 runner 的中止处理策略，不把 `catch_unwind` 当作有效隔离。

验收：当前基线可复现；套件集合和 test ID 集合完整；任一通过→失败都能被报告；
harness override 不改变官方断言逻辑。

不在本批做：引擎语义修复、扩大分母、刷新文档通过率。

### P1 — Realm 与全局环境所有权

**目标**：消除跨堆 `Gc`，让 global 成为真正对象记录。

任务：

1. 引入 `Realm` 和 `PrototypeTable`。
2. 删除 wrapper prototype TLS。
3. wrapper/数组/函数/迭代器构造显式接收 prototype。
4. `run` 的 realm 生命周期与 intrinsics 状态重新界定。
5. `GlobalObject` 接入真实 descriptor、键序和完整性操作。
6. GlobalEnv 的标识符读取走对象记录路径。

验收：R6/R7、双 VM 交错创建/析构、realm 修改隔离；全量无逐 test ID 回退，护栏不增。

### P2 — Strict frontend、Scope 与 Binding

**目标**：strict ES2015 成为编译契约，binding 成为编译期身份。

任务：

1. strict script parser。
2. 删除 `Module::strict` 及运行期双模式分支。
3. 完成 early-error AST 覆盖。
4. lowering 全链路 `Result`，所有 unsupported 显式失败。
5. 引入 `ScopeTree/BindingId` 和运行期 Environment。
6. 修复块级函数、块级闭包、for-iteration、参数环境、TDZ。
7. 删除按名字推断声明/赋值和复制捕获补丁。

验收：R2/R3；块级函数、循环闭包、shadowing、参数默认值、顶层 lexical 的定向与
feature 回归；编译错误带位置；全量无回退。

### P3 — 函数身份、FunctionCode 与 GC 安全

**目标**：函数和字节码只有一个身份模型，GC 契约由类型保证。

任务：

1. per-function `FunctionCode`、局部 pc、FunctionMetadata。
2. 删除全局扁平指令流和手工 pc 平移。
3. 删除 `Value::Function`、`func_objs`、双表示相等性和调用特判。
4. 每次函数表达式求值创建独立对象。
5. Frame 拥有寄存器窗口和当前 FunctionCode。
6. 增加 `Gc` 代次/身份校验、`RootScope`、fallible Trace。
7. 运行期借用错误转受控错误，撤掉全局收集闸门。

验收：R1；函数 identity/prototype/bind/construct/generator 回归；GC stress feature；
坏字节码返回错误而非跨函数执行或正常结束；全量与护栏验收。

### P4 — 数组、RuntimeOps 与 NativeSpec

**目标**：对象修改和规范转换只有一条路径，内建分派完全字段化。

任务：

1. 统一 indexed-element 模型与数组修改入口。
2. 删除索引描述符丢弃和 `MAX_DENSE_ELEMENTS` 硬错误。
3. 建立 `RuntimeOps`，迁移 ToPrimitive/ToString/ToPropertyKey/迭代协议。
4. `NativeSpec` 非 Option 化，完成 call/construct/metadata 全迁移。
5. 删除 legacy 名字分派、前缀、字符串 op 和 arity 表。
6. 解除 `vm ⇄ builtins` 双向依赖。

验收：R4/R5；冻结/密封/accessor/hole/大稀疏数组；新增原生方法只需注册与实现；
全量无回退。

### P5 — EH/SSA、帧几何与字节码验证

**目标**：控制流数据可验证，生成器与异常不再共享绝对栈几何。

任务：

1. 显式 exception edge 与逐边 phi args。
2. IR verifier。
3. `OpInfo` 与 `Module::verify()`。
4. Frame-owned EH/continuation/completion。
5. 生成器恢复只安装 frame，不重写 VM 全局 `rbp/rsp`。
6. CLI run/dump/verify 共用验证链。

验收：嵌套 try/catch/finally、catch 再 throw、跨函数传播、finally return、
生成器在不同调用深度恢复；畸形模块全部受控失败；字节码 golden 与全量验收。

### P6 — Host 与编译器后续决策

**目标**：完成嵌入边界，并为编译器简化提供可信数据。

任务：

1. 实现最小 `Host`：输出、安装 globals、测试能力、错误报告。
2. console 和 `$262` 移出语言内建层。
3. 明确 module loader 的支持或显式拒绝。
4. 重新评估 AST 直出字节码 spike：只有覆盖等价、LOC/编译时间/维护成本有明确收益
   才迁移；否则保留已验证的 IR/SSA。

验收：CLI 与 test262 使用同一引擎核心；默认 VM 不依赖进程级 console 状态；嵌入 API
可注册原生函数和宿主对象。

---

## 6. 验证协议

### 6.1 每批必跑

```powershell
cargo build --release
cargo test --release --lib
cargo test --release --test features
cargo test --release --test guards
cargo test --release --test bytecode_dump
pwsh -File scripts/phase2-status.ps1
```

P0 完成后，全量比较以逐 test ID 制品为准。P0 完成前仍运行现有脚本，但同时保存完整失败
明细，不把聚合通过数当作唯一证据。

### 6.2 判据

同时检查：

- passed / skipped / failed / executed；
- timeout / step-limit / memory 三计数；
- 墙钟；
- suite 集合与 test ID 集合是否完整；
- 是否出现范围收缩；
- 逐 test ID 是否发生通过→失败；
- 新路径是否仍存在 legacy fallback。

允许通过率因范围校正而下降；不允许用缩小范围、削弱断言或跳过失败来提高数字。
架构纯重构不要求通过数增长，但必须逐位稳定、护栏不增、无新增 abort/UAF 风险。

### 6.3 GC 与内存安全

- `BIUJS_GC_STRESS=1` 下 feature 全绿；
- 双 VM/Realm 生命周期测试；
- 对象回收、ephemeron、闭包捕获、挂起生成器根集测试；
- 畸形字节码和借用冲突均返回错误，不 abort。

### 6.4 提交与回退

- 一个根因一个提交；核心类型迁移不得跨提交。
- 纯移动提交不改逻辑，并单独跑全量。
- 验收失败时回退整个提交，不在失败批次上继续叠加补丁。
- 不使用“暂时保留旧路径”作为回退手段；需要回退就 revert。
- 每批提交信息写明动机、影响面、验证结果和已知偏差。

---

## 7. 风险与应对

| 风险 | 应对 |
|---|---|
| Realm 改造触碰大量构造点 | 先建立显式构造 helper，再机械迁移；一批内删除 TLS |
| 删除 `Value::Function` 暴露所有身份假设 | 与 FunctionCode 同批完成，用编译器列全位点 |
| Environment 改造影响 lowering 与 GC | 编译期 binding 先定，运行期只消费元数据；同步补 Trace |
| 数组统一存储影响性能 | dense 快路径保留；以微基准和 test262 墙钟验证，不提前做复杂分代结构 |
| RuntimeOps 抽象过大 | 只定义规范必需操作；纯算法继续直接使用 Heap，不包装所有内部函数 |
| EH/SSA 改造引入隐蔽数据流错误 | 先 verifier 和黄金字节码，再迁移 lowering |
| 范围校正导致数字下降 | 明确记录原因；以完整 ES6 manifest 和逐 test ID 回退为准 |
| 批内验证耗时 | 批内编译+定向，批末一次全量；结构移动仍按既有纪律单独全量 |

---

## 8. 明确不做

- NaN-boxing；
- JIT、IC、profiling opcode；
- 移动/复制/分代/并发/并行 GC；
- 保守栈扫描；
- 多线程共享 VM；
- 并行 test262；
- 为兼容旧字节码保留双解码器；
- 为兼容旧布局保留 fallback 字段；
- 在 binding/EH 模型稳定前重写 AST 直出编译器；
- 把继续拆 `vm/mod.rs` 当作架构目标；
- 追求后 ES2015 特性的完整一致性。

---

## 9. 完成定义

本轮架构改造完成时，应同时满足：

1. 所有源码按 strict ES2015 前端处理，unsupported 显式失败。
2. binding、函数、Realm、全局环境、数组元素、规范转换、completion 均有唯一所有者。
3. 不存在裸函数 ID、prototype TLS、legacy native 名字分派或复制捕获补丁。
4. 字节码按函数独立持有，IR/Module 在运行前经过 verifier。
5. GC 根借用和句柄生命周期由类型与错误通道约束，不依赖口头约定。
6. test262 使用官方 harness、完整 manifest 和逐 test ID 制品。
7. 全量无逐 test ID 回退，护栏不增，无新增 abort/UAF 路径。
8. 文档中的当前架构、计划与快照同批更新；历史文档不再作为施工入口。

第一批从 **P0 + P1** 开始：先让验收可信，再消除 Realm 的内存所有权风险。
