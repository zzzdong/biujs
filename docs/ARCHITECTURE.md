# biujs 当前架构

> 按 `b332a07` 工作区实现整理（2026-12-05）。本文描述现状，不描述理想形态；
> 目标设计见 [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md)。

## 1. 编译流水线

```text
JS 源码
  │ oxc parser / semantic
  ▼
AST + 自有 SemanticAnalyzer
  │ lowering
  ▼
IR / SSA / CFG（petgraph）
  │ 帧槽分配、指令选择、布局、patch
  ▼
Module { code_blocks, instructions, eh_regions, constants, templates, ... }
  │
  ▼
寄存器式 VM
```

- 当前所有函数共享一个全局扁平 `Module.instructions`，函数范围由入口推导；
  拼接时由 compiler 手工平移绝对 pc。
- SSA 已被 codegen 消费，不是无消费者 IR；但 EH 边参数模型和 verifier 尚不完整。
- lowering 尚未全链路返回 `Result`，部分 unsupported 节点仍会静默降级。
- strictness 当前由顶层 directive 推导成 `Module::strict`，不是严格前端模式。

## 2. 模块职责

| 模块 | 职责 |
|---|---|
| `src/compiler/parser.rs` | oxc 解析、diagnostic 转换 |
| `src/compiler/semantic.rs` | 自有早期错误检查 |
| `src/compiler/symbol.rs` | 名字/槽位符号表 |
| `src/compiler/lowering/` | AST → IR，承载类、解构、生成器等语义 |
| `src/compiler/ir/` | IR、CFG、SSA |
| `src/compiler/frame_slots.rs` | 帧栈槽分配 |
| `src/compiler/codegen.rs` | IR → 字节码、EH 区域、跳转 patch |
| `src/bytecode.rs` | Module/CodeBlock/Instr/Operand/EH/dump/golden |
| `src/vm/exec.rs` | 安全点、单步分派、调用驱动、主要执行语义 |
| `src/vm/mod.rs` | State/Frame、环境、调用、异常、生成器、run |
| `src/vm/object.rs` | 对象模型、属性存储、数组/全局/exotic |
| `src/vm/gc.rs` | Heap、Gc、Trace、mark-sweep、Root |
| `src/vm/property.rs` | PropertyKey/descriptor/属性错误 |
| `src/vm/shape.rs` | Shape 与 transition |
| `src/vm/value.rs` | Value 与基础类型操作 |
| `src/vm/native.rs` | NativeEntry/VmSlot/NativeState 描述 |
| `src/vm/native_hosts.rs` | 需要 VM 的内建宿主实现 |
| `src/builtins/` | 内建注册与算法实现 |
| `tests/test262_runner.rs` | 范围、harness、执行、护栏、报告 |

## 3. 字节码与 VM

`Module` 当前包含：

- `code_blocks: Vec<CodeBlock>`：函数元数据，下标即函数 id；
- `instructions: Vec<Instr>`：所有函数共享的全局指令流；
- `eh_regions`：按函数 id 存放的 EH 侧表；
- constants、templates、declared names、strict 等元数据。

VM 状态主要包括：

- `data_stack` 与全局寄存器数组；
- `frames: Vec<Frame>`；
- `seh_stack` 与 `closure_var_stack`；
- globals/global object/script environment；
- promise jobs、iterator/generator registries；
- `rbp/rsp` 与 invoke boundaries。

`Frame` 持有 pc、base、rsp、this、function、argc、construct、new_target、
closure/seH 水位等。生成器可以保存并恢复帧快照。

执行安全点在 `step()` 开头；`alloc()` 内不触发 GC。`invoke_boundaries` 非空时跳过
收集，避免原生 Rust 局部值漏根。

## 4. 异常与生成器

- EH 使用 `EhRegion { start, exits, catch, finally }`；出口集合表达 RPO 布局下的
  控制流，不用 `[start,end)` 猜嵌套。
- 运行期使用 `seh_stack` 与 `SehRecord`，保存 rsp/rbp、closure/frame 深度、finally pc。
- `unwind_frames_to` 是主要退帧入口；挂起/恢复路径会显式覆盖栈几何快照。
- 生成器对象保存 `SavedExecutionState`，其中包含寄存器、栈与闭包环境快照。
- 当前 `rbp == 当前帧 base` 尚未在所有生成器路径成立，debug 只检查 `rbp <= rsp`。

## 5. 值与对象

```rust
Value {
    Undefined, Null, Bool, Number,
    String(Rc<String>), Symbol(Rc<SymbolData>),
    Object(Gc<Object>),
    Function(u32), // 内部裸函数 id，仍是已知双表示
}
```

`Object` 是具体枚举（20 个变体），不是 `dyn`。普通属性通过 `OrdinaryObject` 的
Shape slots 保存；非默认描述符进入 attrs；首次删除可降级为 dictionary。

对象层方法主要处理**单个对象的 own 属性**。需要执行 accessor/Proxy trap 的抽象操作
由 VM 实现，如 `object_get_chain`、`set_member`、`object_has_property`。

已知分叉：

- `Value::Function` 与 `FunctionObject` 并存；
- 无捕获函数表达式按 func id memo；
- 数组元素分布在 dense elements、holes、properties；
- `JSObject::to_primitive` 不能执行用户代码，VM 另有真正实现；
- GlobalObject 的完整性操作仍为空，裸标识符直接读 descriptor.value。

## 6. 堆与 GC

- `Heap` 归 VM 所有，分块、不移动；
- free list 复用槽，mark queue 复用；
- 指令边界执行 mark-sweep；
- WeakMap/WeakSet 使用 ephemeron marking；
- `Trace` 是精确根协议，但当前不可失败；`EnvCell` 借用失败时可能漏传播；
- `Gc<T>` 是无代次 `Copy` 句柄，槽复用后旧句柄可能别名；
- `Scope/Root/Roots` 已接入部分原生路径，但完整宿主入根尚未完成；
- 因此 `invoke_boundaries` 闸门仍是当前安全契约，不能直接删除。

细节见 [`GC-DESIGN.md`](GC-DESIGN.md)。

## 7. 内建与分派

`NativeEntry` 将实现绑定到 native function object，方向是函数身份分派：

- `Heap`：不执行用户代码的算法；
- `Vm`：需要 VM/Module 的实现；
- `VmArray/VmString/VmCollection/VmSpecial`：穷尽 op；
- `State`：bound、iterator、promise 等状态；
- 仍有 `LegacyProto`、`VmTypedArray(&str)`、`ErrorCtor(&str)` 等迁移中形态。

尚未收口：

- `NativeFunctionObject.entry` 仍是 `Option`，None 回退旧名字分派；
- 构造路径大量按名字 switch；
- arity 表、前缀解码与元数据安装仍重复；
- `vm` 与 `builtins` 双向依赖；
- ToPrimitive/ToPropertyKey/LengthOfArrayLike 等规范操作未完全统一。

## 8. 验收与宿主

- test262 使用固定 pin、suite 过滤、三档护栏和分片执行；
- `phase2-status.ps1` 跑三级快验、全量和逐套件比较；
- 快照只有套件聚合计数，尚不能按 test ID 发现状态互换；
- release `panic=abort` 下不能依赖 `catch_unwind` 隔离进程中止；
- prototype 表已从 TLS 移入 `Heap::realm`（P1），但 `Symbol.for` 注册表等次要 TLS
  尚未迁移；它们目前只存 `Value::Symbol`，不含对象句柄；
- `src/host/mod.rs` 仍是 TODO；console 与 `$262` 能力目前由内建/VM/runner 分担。

## 9. 当前结构性弱点

按改造优先级：

1. strict frontend 与 Binding/Environment 模型不完整；
2. 函数双表示与全局扁平 FunctionCode；
3. 数组多存储与规范转换多入口；
4. EH/SSA 缺逐边参数和 verifier；
5. GC 根/句柄/借用契约未由类型闭合；
6. NativeEntry legacy 分派与模块环；
8. test262 制品与 Host 边界不足。

这些项目全部纳入 [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md)，
不再按单条失败零散修补。
