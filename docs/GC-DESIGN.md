# biujs 堆与 GC 设计

> 按当前实现重写（2026-12-05）。本文区分“已经实现”和“下一阶段目标”；
> 施工批次见 [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md) P3。

## 1. 当前实现概览

当前已经具备：

- 分块、不移动的 slot arena；
- `Gc<T>` 瘦句柄；
- mark-sweep 与 free list；
- 指令边界安全点；
- 精确根集 `Trace`；
- WeakMap/WeakSet ephemeron；
- `Scope/Root/Roots` 宿主侧根；
- `BIUJS_GC_STRESS=1` 压力模式。

尚未具备：

- 句柄代次或等价身份校验；
- 完整原生回调入根；
- fallible `Trace`；
- 无 panic 的运行期对象借用；
- Realm 级 prototype 所有权。

## 2. 目标与非目标

### 目标

- 精确枚举根，不扫机器栈；
- 收集不在分配点发生；
- 借用冲突、畸形句柄进入受控错误通道，不 abort；
- 弱容器条目不保活 key；
- 深对象图使用 worklist，不递归爆栈；
- unsafe 面可枚举、可审计。

### 非目标

- 不做移动、复制、压缩、分代；
- 不做增量、并发、并行收集；
- 不支持多线程共享 VM；
- 不做保守栈扫描；
- 不做 NaN-boxing。

## 3. 总体结构

```text
VM
  ├─ realm（目标形态）
  ├─ heap: Heap
  │    ├─ chunks: Vec<Vec<Slot>>
  │    ├─ free: Vec<NonNull<Slot>>
  │    ├─ mark_queue
  │    ├─ interner
  │    └─ root_shape
  ├─ State / Frames / Registers
  └─ Scope: Rc<RefCell<Vec<Gc<Object>>>>
```

`Heap` 随 VM 析构整片释放。槽地址在堆存活期内稳定；块容量固定，不 realloc。

## 4. 对象与槽布局

### 4.1 Object 尺寸与稀有状态

`Object` 是具体枚举，枚举尺寸等于最大变体。大体量稀有状态必须装箱；生成器的
`SuspendedFrame` 已经装箱，避免每个普通对象都为生成器快照付账。

后续 Frame 改造会进一步把寄存器窗口归 Frame 所有，减少生成器快照体积。

### 4.2 Slot 状态与借用

```rust
struct Slot {
    state: Cell<SlotState>,
    cell: RefCell<Object>,
}
```

状态与对象分离，标记位在 `RefCell` 外，mark 不需要借用对象。

当前规则：

- `borrow/borrow_mut` 仍可能 panic；
- `try_borrow` 用于 GC，但 `live_slot` 对 Free 槽仍会断言失败；
- mark 撞上活跃可变借用时放弃本轮；
- sweep 对正被借用的槽暂不回收；
- release `panic=abort`，因此后续必须把可恢复借用错误转成错误结果。

## 5. 分配与回收

分配顺序：

1. 从 free list 弹出槽；
2. 用新对象替换槽内占位对象；
3. 状态设为 Unmarked，更新 bytes；
4. 无空闲槽时向当前块追加或创建新块。

回收顺序：

1. 从根传播 mark；
2. 处理 ephemeron 到不动点；
3. sweep 未标记槽；
4. 用 `mem::replace` 留下有效占位对象，再 drop 旧对象；
5. 槽标 Free 并进入 free list。

**不能使用 `drop_in_place` 挖空槽**：槽归 `Vec` 所有，堆析构会再次 drop，造成双重释放。

## 6. 根集与安全点

根集来自：

- VM/State 的值栈、寄存器、frames；
- closure environment 与 pending captures；
- globals、templates、promise jobs；
- iterator/generator registries；
- 宿主侧 `Scope`。

### 6.1 VM 根

`Trace for VM/State` 精确枚举运行期容器。任何新增含 `Gc`/`Value` 的字段都必须同步 trace，
并配“不可达对象被回收”的测试。

### 6.2 宿主侧根

`Root/Roots` 构造时登记，Drop 时按 LIFO 注销。原生算法边回调边产生的值必须增量入根。

当前只接入部分路径。`invoke_boundaries` 非空时 `step()` 跳过 GC，这是现有安全契约；
在这些路径完整入根前不能删除闸门。

安全点只在指令边界；`alloc()` 内不得触发收集。

## 7. 标记与弱引用

主 mark 使用 worklist，避免深链递归。

WeakMap/WeakSet 的主 trace 不保活条目 key。ephemeron 阶段：

- key 已标记 ⇒ 标记 value；
- key 未标记 ⇒ 删除条目；
- 排空 worklist 后继续，直到没有新进展。

mark 或 ephemeron 阶段撞上借用冲突时，reset marks、抬高阈值并放弃本轮。

## 8. Trace 协议

### 8.1 当前契约

```rust
pub trait Trace {
    fn trace(&self, out: &mut Worklist);
}
```

`Trace` 只追加直接子引用，不递归。

已知问题：`EnvCell` 的 `try_borrow` 失败时当前实现静默跳过子节点，无法通知调用方放弃
本轮。下一阶段必须改为 fallible，否则可能在不完整图上继续 sweep。

## 9. 句柄身份

当前 `Gc<T>` 只有 `NonNull<Slot>`，没有代次。Free 态检查只能抓住“已释放、尚未复用”，
槽复用后旧句柄可能指向新对象。

后续选择：

- 优先在 `Value` 表示收敛后加入 generation；
- 或采用同等强度的句柄身份校验；
- 不得以“暂时没触发”为由保留静默别名。

**2026-12-07 实施：generation 编码在句柄指针高位。** `Gc<T>` 仍 8 B、`Value` 仍 16 B：
64 位用户态指针高 16 位空闲，句柄把槽的 `generation` 编码在那里；`Slot` 加 `u16`
代次字段，`Heap::alloc` 每次分配（含复用）递增。解引用前用 `NonNull::with_addr`
从 tagged 指针恢复真实地址与 provenance，再比对代次，槽复用后的旧句柄即失败。
校验已提升为 `assert`（生产 fail-fast）。首轮 GC stress 暴露的约 39 条 stale 已定位为
**单一根因**：弱容器（WeakMap/WeakSet）的 ephemeron 阶段把陈旧句柄 push 进 mark_queue。
修复：`mark` 与 ephemeron 排空都跳过 generation 不匹配的句柄，`alive` 判定同样校验。
`invoke` 边界新增统一入根（callee/this/args/new.target），为将来删除 GC 闸门做准备。
闸门暂时保留：删掉后 stress 下仍有 6 条 Promise/Descriptor 用例暴露调用点的局部
Value 未入根（§3.6 剩余工作）。

**2026-12-07 进一步定位（删闸门的 6 条）**：在 `invoke_with_new_target` 入口统一入根
callee/this/args/new.target 后仍然失败，栈显示 stale 发生在入口的 `is_proxy(callee)`——
说明 **callee 句柄在传入 `invoke` 之前就已陈旧**，入口入根救不了已坏的句柄。
两条代表性路径：
- `settle_through`（mod.rs:3790）：callee = `PromiseCapability.resolve/reject`，
  它们从 `reaction.capability` clone；`Trace for PromiseReaction` 已 trace capability，
  需进一步查为何其 resolve/reject 句柄仍陈旧；
- `to_property_descriptors`（exec.rs:1337）：descriptor 对象句柄在 `borrow_mut` 时陈旧。
结论：删闸门的前置不是"在 invoke 入口补根"，而是保证**存进 VM 状态（job/queue）
的句柄本身不过期**。这需要先厘清 PromiseCapability 的 resolve/reject 生命周期。
闸门恢复，避免在未查清前放开收集。

**2026-12-07 补根进展 → §3.6 完成**：根因最终定位为 **`promise_jobs.pop_front()`**：
job 从被 Trace 的队列移出后，其 reaction（含 capability.resolve/reject）与 argument
只剩 Rust 局部量，后续 `invoke` 到安全点时 GC 把它们收走。修复：出队时通过
`Trace::trace(&job, ..)` 把 job 的全部对象整份登记为宿主侧根，覆盖整个执行期。
另补三处跨安全点局部值入根：`invoke_construct`（Promise executor）、`invoke_native`
（原生内建 callee/this/args）、`defineProperties` 的 target/props（跨 `ToNumber` 回调）。
**`invoke_boundaries` 的 GC 闸门已删除**（仅保留异常边界职责）；generation 生产 assert
生效，GC stress 677 全绿，全量 17925/10655/418 逐 test ID 逐位一致。

**2026-12-07 证伪记录：1A（`Value::String` → `Atom(u32)`）不是 generation 的前置。**
实测 `Value` 16 B、最大载荷 8 B（`f64` / `Rc<SymbolData>` / `Gc`）；String 从 8 B 的
`Rc<String>` 换成 4 B 的 `Atom` 后，Rust 默认枚举布局**仍是 16 B**（被最大变体撑着），
不会腾出 4 B。只有手工 tagged/NaN-boxing 才能压到 8 B，而本设计明确不做 NaN-boxing。
同时 1A 的扇出约 254 个 `Value::string()` 调用点 + 11 个 `Value` 方法签名要新增 `&Heap`。
`src/vm/gc.rs` 中"1A 后有空间放代次"的注释是基于未经实测的推断，已作废。
generation 若在 8 B 内实现，须走指针高位编码或显式 tagged 布局，与 String 表示无关。

## 10. Realm 与堆所有权

prototype/intrinsics 必须归 Realm，Realm 归 VM。P1 已删除 wrapper prototype TLS：
`src/vm/realm.rs::Realm`（按名索引内建原型）作为 `Heap` 字段，与 `interner` /
`root_shape` 同级，随堆一起分配与释放；`Heap::alloc` 在对象尚未显式设置
`[[Prototype]]` 时按种类注入本 realm 的原型。`Trace for VM` 把该表登记为根。

任何 `Gc` 不得活过所属 Heap/VM，也不得装入另一个堆的对象。

## 11. 内存预算口径

`Heap::bytes_allocated` 只统计 slot 大小，不包含对象内 `Vec`/`HashMap` 等堆外内存，
因此不作为 test262 memory guard 的预算。护栏继续使用进程级分配器口径。

快照中的护栏配置以 `docs/phase2-status.tsv` 头部为准。

## 12. 验收

- `BIUJS_GC_STRESS=1` 下 feature 全绿；
- 循环引用、长原型链、闭包环可回收；
- WeakMap/WeakSet 键死后条目清除；
- 双 VM/Realm 无跨堆句柄；
- 借用冲突不 abort、不误回收；
- 槽复用后旧句柄被识别为错误；
- 全量护栏不增，无新增崩溃路径。
