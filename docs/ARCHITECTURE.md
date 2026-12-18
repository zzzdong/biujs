# biujs 当前架构

> 按 2026-12-18 工作区实现整理。本文描述现状，不描述理想形态；
> 现行改造计划见 [`ARCH-REFACTOR-2026-12-12.md`](ARCH-REFACTOR-2026-12-12.md)
> （B0–B9；依据 [`REVIEW-2026-12-12.md`](REVIEW-2026-12-12.md)）。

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
Module { functions, constants, bindings, templates, declared_bindings, ... }
  │
  ▼
寄存器式 VM
```

- 每个 `FunctionCode` 自持有指令流、`source` 与 EH 表，pc 是函数内局部坐标
  （P3 §3.1）；`Module.functions` 的下标就是函数 id，不再是"全局扁平指令流 +
  入口推导函数范围"。
- IR/SSA/CFG 已被 codegen 消费；P5 补齐逐边 `phi` 与 verifier，
  `Module::verify()` 与 CLI `verify` 子命令可独立复验生成的字节码。
- strictness 是逐函数的 `FnFlags`，不再有模块级 `Module.strict`。

## 2. 模块职责

| 模块 | 职责 |
|---|---|
| `src/compiler/parser.rs` | oxc 解析、diagnostic 转换 |
| `src/compiler/semantic.rs` | 自有早期错误检查 |
| `src/compiler/symbol.rs` | 名字/槽位符号表 |
| `src/compiler/lowering/` | AST → IR，承载类、解构、生成器等语义 |
| `src/compiler/ir/` | IR、CFG、SSA、verifier |
| `src/compiler/frame_slots.rs` | 帧栈槽分配 |
| `src/compiler/codegen.rs` | IR → 字节码、EH 区域、跳转 patch |
| `src/bytecode.rs` | Module/FunctionCode/Instr/Operand/EH/dump/golden |
| `src/vm/exec.rs` | 安全点、单步分派、调用驱动 |
| `src/vm/mod.rs` | State/Frame、环境、调用、异常、生成器、run |
| `src/vm/runtime_ops.rs` | 可重入的规范转换单入口（ToPrimitive/ToString/ToNumber/ToPropertyKey） |
| `src/vm/algorithms/`、`src/vm/exotic/` | 下移到 VM 的规范算法与 exotic 实现 |
| `src/vm/object.rs` | 对象模型、属性存储、数组/exotic |
| `src/vm/gc.rs` | Heap、Gc、Trace、mark-sweep、Root |
| `src/vm/property.rs` | PropertyKey/descriptor/属性错误 |
| `src/vm/value.rs` | Value 与基础类型操作 |
| `src/vm/native.rs` | NativeEntry/VmSlot/NativeSpec/NativeState |
| `src/vm/native_hosts.rs` | 需要 VM 的内建宿主实现 |
| `src/builtins/` | 内建注册与实现（只做注册/重导出为主） |
| `src/host/` | 宿主边界：console、test262 `$262` |
| `tests/test262_runner.rs` | 范围（从 manifest 派生）、harness、执行、护栏、报告 |

## 3. 字节码与 VM

`Module` 当前包含：

- `functions: Vec<FunctionCode>`：每个函数自持有指令流、名字、arity、`FnFlags`、
  源码片段与 EH 区域表；
- `constants`、`bindings`、`templates` 的共享表；
- `declared_bindings` / 顶层不可变绑定等脚本级元信息。

VM 状态主要包括：

- `data_stack` 与全局寄存器数组；
- `frames: Vec<Frame>`，以及 `seh_stack` / `closure_var_stack`；
- globals / global object / script environment；
- promise jobs、iterator / generator registry；
- `rbp/rsp`（当前帧几何），`invoke_boundaries` 现在只记录异常分派用的帧边界，
  **不再**是 GC 闸门。

安全点在 `step()` 开头；`alloc()` 内不触发 GC。每个 test262 用例使用独立 VM，
保证每次运行都是新 realm。

## 4. 异常与生成器

- EH 使用 `EhRegion { start, exits, catch, finally }`，随 `FunctionCode` 存放；
  出口集合表达 RPO 布局下的控制流，不用 `[start,end)` 猜嵌套。
- 运行期使用 `seh_stack` 与 `SehRecord`；P5 第七批后 `SehRecord` 不再保存
  `saved_rbp/saved_rsp`，退帧地址只从 `unwind_frames_to` 的帧几何派生。
- P5 第八批把异常/返回/跳转完成值收归帧：`FrameCompletion::{Return, Jump, Throw}`
  带 SEH 区域身份，`SehRecord` 不再寄存 pending 完成值；
  `ResumeExc` 只消费当前区域的完成值。
- 生成器保存寄存器与闭包环境快照；挂起/恢复只把快照里的帧几何交给 EH，
  不再携带旧栈地址。

## 5. 值与对象

```rust
Value {
    Undefined, Null, Bool, Number,
    String(Rc<Wtf8Buf>), Symbol(Rc<SymbolData>),
    Object(Gc<Object>),
}
```

- `Value::Function(u32)` 双表示已删除（P3 §6.1）：运行期函数身份只有堆上的
  `FunctionObject`。
- `Object` 是具体枚举，不是 `dyn`。普通属性通过 `OrdinaryObject` 的 Shape slots
  保存；非默认描述符进入 attrs；首次删除可降级为 dictionary。
- 数组索引属性统一由 `IndexedElements` 持有（dense 快路径 + 洞 + 非默认描述符
  + accessor + 稀疏尾），不再在 dense elements 与 properties 之间分叉。
- 对象层方法只处理单个对象的 own 属性；需要执行 accessor / Proxy trap 的抽象
  操作由 VM 实现，如 `object_get_chain` / `set_member` / `object_has_property`。
- RegExp 的内部状态（source、flags、编译后的 matcher）与可观察协议分开：
  `vm/exotic/regexp.rs` 保存对象状态，`vm/exotic/regexp/protocol.rs` 实现构造、
  `exec` / `test` 与四个 `@@` 协议；`lastIndex` 是实例上唯一的 ordinary own
  data property，flags 则用封闭位集表示，避免字符串规范化产生第二套语义。
- 已知分叉（B1）：`RuntimeOps` 尚未成为所有内建的强制入口；RegExp 已改为独立的
  JS 语法校验 / Rust 翻译层，不再把 JS flags 直接映射给 Rust `regex`。

## 6. 堆与 GC

- `Heap` 归 VM 所有，分块、不移动；
- free list 复用槽，mark queue 复用；指令边界执行 mark-sweep；
- WeakMap/WeakSet 使用 ephemeron marking；
- `Gc<T>` 是 `Copy` 句柄，generation 编码在指针高位；槽复用后旧句柄在 debug 档
  被 `debug_assert`/`try_live_slot` 检测，release 走受控错误（C0）；
- `Scope/Root/Roots` 已接入部分原生路径，但完整宿主入根尚未完成；
- `Trace` 是精确根协议，但仍不可失败：`EnvCell` 借用失败时静默跳过传播，
  这是 GC-DESIGN 记录的 INV-3/UAF 风险面；
- `invoke_boundaries` 已不是 GC 安全契约（P3 §3.6），删除后仍需保证跨安全点的
  局部值显式入根。

细节见 [`GC-DESIGN.md`](GC-DESIGN.md)。

## 7. 内建与分派

`NativeSpec { call, construct, length, display_name }` 绑定在函数对象上，非
`Option`；调用与构造都从 spec 取身份，按名字回退的 `call_native_by_name` 已删除。
`NativeEntry` / `VmSlot` 的变体是穷举枚举，注册期一次性写入 arity 与显示名。

已收口：

- vm → builtins 只剩 `VM::install_builtins` 一处启动安装（C7）；
- 大部分规范算法与 exotic 实现已下移到 `vm::algorithms` / `vm::exotic`，
  builtins 侧重导出保持 API；
- RegExp 原型方法通过穷举的 `RegExpOp` 进入 VM 协议层；构造、getter、
  `exec` 与 `@@match` / `@@search` / `@@split` / `@@replace` 共用同一套
  `Get` / `Set` / `Invoke` 顺序，不再由字符串形状分派；
- `LegacyProto` / `LegacyStatic` / `VmTypedArray(&str)` / `ErrorCtor(&str)` 等
  字符串形态已改为穷举枚举。

尚未收口：

- `RuntimeOps` 不是唯一通路，内建层仍有大量 `.to_number()` / `.to_js_string()`
  直连（B1）；
- 残留名字分派：`StringOp::from_name`、`set_like_method(op.as_str())`（审查 §4.3）；
- `Box::leak` 注册描述符、14 处注册期 `unwrap/expect` 集中在启动路径。

## 8. 验收与宿主

- test262 使用固定 pin、suite manifest 派生执行集合、三档护栏、分片执行；
- `docs/test262-baseline.jsonl` 是按 test ID 的基线，`compare-test262.py` 检测
  状态互换；聚合快照 `docs/phase2-status.tsv` 记录护栏配置；
- `phase2-status.ps1` 跑三级快验 + 全量 + 逐套件比较；数字由脚本生成，不手改；
- release `panic=abort` 下不能依赖 `catch_unwind` 隔离进程中止，runner 按进程
  中止设计（逐 suite 增量写制品）；
- `src/host/mod.rs` 提供 `Host` trait：`StdHost` 管 console，`Test262Host` 装
  `$262.detachArrayBuffer`；`Host::install_test_globals` 每次 run 重装；
- module loader 显式返回 NotImplemented；console 与 `$262` 不再由语言内建层注册。

## 9. 当前结构性弱点

按 [`ARCH-REFACTOR-2026-12-12.md`](ARCH-REFACTOR-2026-12-12.md) 的 B0–B9 批次处理：

1. manifest 曾只覆盖 54.1% 的用例目录，B0 加入 `Deferred` 决策与全覆盖断言；
2. 转换层直连（B1）、迭代器关闭与异常完成（B2）；
3. `slice` 显式 `undefined`、class 绑定/描述符、catch 作用域捕获（B3–B5）；
4. 字符串 UTF-8 存储与 oxc 孤立代理位约定（B6）；
5. RegExp 缺 JS→Rust 翻译层与构造期 SyntaxError（B7）；
6. 数字格式化 f64 半进位、剩余内建语义（B8–B9）；
7. 巨型模块、不可失败 `Trace`、`Box::leak` 注册等架构债按批收口。

P0–P6 与 C0–C7 的历史实现记录见 `docs/archive/`，只用于溯源，不作为施工入口。
