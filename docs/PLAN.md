# 当前计划看板

> **现行施工计划是 [`ARCH-REFACTOR-2026-12-12.md`](ARCH-REFACTOR-2026-12-12.md)**（B0–B9），
> 依据是 [`REVIEW-2026-12-12.md`](REVIEW-2026-12-12.md)。
> [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md)（P0–P6）与
> [`IMPLEMENTATION-HANDOFF-2026-12-05.md`](IMPLEMENTATION-HANDOFF-2026-12-05.md)
> 已完成，保留为目标设计与批次溯源，不再作为施工入口。
> 本文只维护批次状态，不重复设计细节。旧 `PLAN.md` 已归档为
> `docs/archive/PLAN-history.md`。
>
> **2026-12-10 纠偏**：批次顺序、解环判据与状态以下面的文档为准 ——
> [`CORRECTION-2026-12-10.md`](CORRECTION-2026-12-10.md)。
> 解环判据是 `grep -rn "crate::builtins" src/vm/` 归零（唯一例外：`VM::new` 的安装行），
> 不是调用计数下降；
> P1 已收口；P3 双表示已按纠偏文档 §6.1 删除（见本页 P3 批次）。

## 批次状态

| 批次 | 主题 | 状态 | 主要验收 |
|---|---|---|---|
| P0 | 验收基线可信化 | 已完成（2026-12-05） | 官方 harness、suite manifest、逐 test ID 制品与比较器、R1–R7；全量 17920/10655/423，无逐 ID 回退 |
| P1 | Realm 与全局环境 | 完成 | 原型 TLS 已删、Realm 入 Heap；C6 起 VM 不再持有 `Builtins`，原型统一从 Realm 取，R6/R7 与双 VM 隔离通过 |
| P2 | Strict frontend 与 Binding | 已完成（2026-12-06） | 逐函数 strict、块级 cell、BindingId、for 每轮 environment、声明/赋值分离；R2/R3 解除 ignore |
| P3 | 函数身份、FunctionCode、GC | 完成 | 局部 pc、verifier、R1 行为、Frame 寄存器窗口、指针高位 generation、RootScope 已落地；§6.1 双表示已删除：`Value::Function`/`func_objs`/`materialize_function`/`function_object_id`/`as_object_value` 均为 0 |
| P4 | 数组、RuntimeOps、NativeSpec | 完成 | 单一元素模型、RuntimeOps 单入口、NativeSpec 全迁移；C1–C7 删除按名分派、exotic/算法下移，vm→builtins 仅留启动安装 1 处 |
| P5 | EH/SSA、帧几何、字节码验证 | 完成（2026-12-12，八批） | 逐边 phi、verifier、frame-owned continuation |
| P6 | Host 与编译器决策 | 完成 | Host trait + StdHost/Test262Host；console 与 $262 迁出语言层；module loader 显式 NotImplemented；CLI 与 test262 共用 VM 核心；AST 直出按计划不做 |
| B0 | 覆盖护栏 + 文档纠偏 | 完成（2026-12-12） | manifest 三态决策与目录全覆盖断言；3 个 ES5 目录入册；ARCHITECTURE/PLAN/PROJECT 按源码纠偏 |
| B1 | 可重入转换单入口 | 完成（2026-12-12） | 旧名直连归零 + 原语契约；Math/parseInt 族探针通过；Number.parseInt/parseFloat 身份统一 |
| B2 | 迭代器关闭与完成 | 完成（2026-12-12） | `iter.js` 与 Node 一致；GetMethod 语义与 abrupt 完成优先级；for-of 4 条改善 |
| B3 | `slice` 的 `end === undefined` | 完成（2026-12-12） | 显式 undefined 按 len；三处分派统一；5 条 test262 改善 |
| B4 | class 绑定与描述符 | 完成（2026-12-12） | 声明可变、prototype 不可写、extends null 合法；3 条 test262 改善 |
| B5 | catch 作用域捕获 | 部分完成（2026-12-12） | 核心闭包捕获已修；同名边界受 binding id 按名字分配限制，5 条 try 用例仍未转通过 |
| B6 | 字符串 WTF-8 化 | 完成（2026-12-13） | Wtf8Buf 核心类型一次铺开；oxc 解码；孤立代理往返；1 条改善 |
| B7 | RegExp 翻译层 + 入册 | 完成（2026-12-13） | 翻译层 + Early Error 落地；literals/regexp 入册（59/75）；RegExp 大套件因护栏暂缓 |
| B8 | 数字格式化精确化 | 完成（2026-12-13） | f64 位模式精确十进制；Node 逐行对照一致；Number 套件改善 1 条 |
| B9 | 剩余内建语义 | 进行中（2026-12-13） | 小项 46 + TypedArray 33 + Proxy 3 + Symbol 8 + equals 2 + for-of/assignment 19 条改善；TA 24 / class 16 待续 |
| B9-RegExp | 可观察 RegExp 协议 + ES2015 语法层 | 完成（2026-12-18） | RegExp 537→772、literals/regexp 60→73；String 协议无回退；全量 22068/13472/365，98.37% |

## 下一步

**当前（2026-12-12）**：主计划 P0–P6、纠偏文档 C0–C7 与 §6.1 全部完成。
下一阶段（B0–B9）按 [`ARCH-REFACTOR-2026-12-12.md`](ARCH-REFACTOR-2026-12-12.md) 施工，
批次状态在本页维护。AST 直出字节码 spike 按 §4.8 的门槛不做（没有覆盖等价/LOC/编译时间/
维护成本的明确收益证据）。以下 1–2 是 P3 时期的历史记录，保留作溯源。

1. P3 的 3.1–3.4 完成：FunctionCode 局部 pc、Module verifier、R1 函数身份、
   Frame 持有自己的寄存器窗口（`Rv` 在退帧时交给调用方，生成器快照按帧保存）。
2. 函数身份现状与正确结论：`MakeFuncObj` 每次求值建新对象，同时把该对象覆盖进
   `func_objs` memo —— 这是**临时补丁**，不是设计。memo 之所以"必需"，是因为函数
   被编码成常量操作数（`src/compiler/codegen.rs:937`）；正确修法是消灭这个编码，
   然后删除 `Value::Function` 与 memo（主计划 §4.4 第 3 条，见纠偏文档 §6.1）。
   原 962 条回退的教训仍然成立：修复点在 `MakeFuncObj`，不在 `get_value(Symbol)`。
3. 全量 17925/10655/418（97.72%），逐 test ID 逐位一致；GC stress 通过。
4. 2026-12-07：1A（Value::String→Atom）作为 generation 前置的假设被证伪（Atom 不缩
   Value，扇出 254 处）；详见 docs/GC-DESIGN.md §9。generation 改走指针高位编码：
   `Gc` 仍 8 B、`Value` 仍 16 B，槽复用后旧句柄在 debug 档被检测。
5. GC stress 下 generation 暴露的约 39 条 stale 已定位为单一根因（弱容器 ephemeron
   把陈旧句柄 push 进 mark_queue）。**2026-12-10 纠正**：release 下的
   `assert` 会把漏根从"一条失败"升级为整个分片 abort，按纠偏文档 C0 改
   `debug_assert` + 受控错误。
6. **P3 第 6 项完成（2026-12-07；注意 §4.4 第 3 项仍未完成，见纠偏文档 §6.1）**：§3.6 删除 `invoke_boundaries` 的 GC 闸门。根因是
   job 从被 Trace 的队列 `pop_front` 后只活在 Rust 局部量里——出队时整份入根；
   另补 `invoke_construct` / `invoke_native` / `defineProperties` 的跨安全点局部值入根。
   GC stress 677 全绿、generation 校验生效、全量 17925/10655/418 逐位一致。
   （release 下的 assert 问题与改法见纠偏文档 C0。）
7. 每批继续以 `docs/test262-baseline.jsonl` 为逐 test ID 基线，`compare-test262.py` 判回退。
8. **P4 第 1 批（2026-12-07）**：新增 `src/vm/runtime_ops.rs` 作为可重入规范转换的
   唯一入口（`to_primitive` / `to_string` / `to_number`）；`Array.prototype.join`
   的元素与分隔符、数组类对象的 `length`、参数转换与 `to_numeric` 全部改走该入口。
   R4 解除 ignore；逐 test ID 改善 3 条、无回退，全量 17928/10655/415（97.74%），
   护栏 timeout 0 / step 0 / memory 3，墙钟 84.8s。R5（冻结数组 splice）与
   legacy 名字分派收口留待后续 P4 批次；迭代器关闭约 60 条失败依赖 P5 的
   completion 模型，不在本批范围。
9. **P4 第 2 批（2026-12-07）**：`ArrayObject` 改用 `IndexedElements` 作为索引属性
   唯一所有者（dense 快路径 / 洞 / 非默认描述符 / accessor / 稀疏尾统一读写），
   删除 `drop_index_property_entries` 与 `MAX_DENSE_ELEMENTS` 的可观察语义；
   `set_element` 统一执行 [[Set]] 完整性检查，`splice`/`reverse`/`shift`/`unshift`
   经过受控入口，重排不再丢描述符。R5 解除 ignore，新增冻结/密封/accessor/洞/
   大稀疏索引断言。全量 17929/10655/414（97.74%），逐 test ID 无回退、改善 1 条，
   护栏 timeout 0 / step 0 / memory 3；GC stress features 679 全绿。
   已知偏差：墙钟 84.8s → 101.7s（同一机器上多次复测 95–102s，未触发护栏），
   原因是索引属性统一后稠密快路径之外仍有描述符快照开销；后续如需要可单独做
   性能批次，不与语义批次混在一起。NativeSpec/legacy 分派收口仍是 P4 剩余项。
10. **P4 第 3 批（2026-12-07）**：`NativeFunctionObject` 的 `entry` 从 `Option` 改为
    非 Option 的 `NativeSpec`；新增穷举 `GlobalBuiltin`，把 22 个全局函数/构造器的
    调用实现从 `call_native` 名字表迁到函数对象自带入口；`invoke_native` 与
    `Instr::CallNative` 的 `entry == None` 名字回退删除，`Reflect` 纯静态方法与
    iterator 工厂改为显式 spec 变体；删除 9 个无调用点的旧注册 helper。
    全量 17929/10655/414，逐 test ID 无回退，护栏 timeout 0 / step 0 / memory 3，
    墙钟 93.7s（较上一批 101.7s 回落）；编译警告回到基线 82 条。
    本批是 P4-3 的调用路径部分：构造路径仍按名字 switch；`LegacyProto` /
    `LegacyStatic` / `VmTypedArray(&str)` / `ErrorCtor(&str)` /
    `RegExpGetter(&str)`、`builtin_arity` 与 `install_metadata` 前缀解码、
    vm ⇄ builtins 模块环留待后续批次。
11. **P4 第 3b 批（2026-12-07）**：构造路径不再按名字 switch。`NativeSpec`
    新增穷举 `NativeConstruct`（含 `Bound(id)` / `TypedArray(kind)` / `Error(type)`
    等），`link_constructor_prototype` 与各构造器注册点显式钉住构造身份；
    `native_construct` / `invoke_construct` / `New` 指令统一从函数对象 spec
    取身份，普通内建构造直接调用具体后端函数，删除 `call_native_by_name`。
    全量 17929/10655/414，逐 test ID 无回退，护栏 timeout 0 / step 0 / memory 3，
    墙钟 85.0s；编译警告 82 条，与基线一致。剩余：`LegacyProto` /
    `LegacyStatic` / `VmTypedArray(&str)` / `ErrorCtor(&str)` /
    `RegExpGetter(&str)`、`builtin_arity` 与 `install_metadata` 前缀解码、
    vm ⇄ builtins 模块环。
12. **P4 第 3c 批（2026-12-08）**：`ErrorCtor(&str)` 改为 `ErrorType`、
    `RegExpGetter(&str)` 改为穷举 `RegExpProp`，`NativeEntry` / `VmSlot` /
    `NativeState` / `error_ctor_host` 与注册点同步；名字只在 `RegExpProp::as_str`
    这一处映射到旧 getter 后端。全量 17929/10655/414，逐 test ID 无回退，
    护栏 timeout 0 / step 0 / memory 3；首轮墙钟 549.4s 为环境离群，复测
    105.0s 回到正常区间；编译警告 82 条。剩余：`LegacyProto` /
    `LegacyStatic` / `VmTypedArray(&str)`、`builtin_arity` 与
    `install_metadata` 前缀解码、vm ⇄ builtins 模块环。
13. **P4 第 3d 批（2026-12-08）**：`LegacyProto` / `LegacyStatic` /
    `VmTypedArray` 的字符串形态改为穷举 `LegacyProtoOp` / `StaticOp` /
    `TypedArrayProtoOp`，`VmSlot` / `NativeEntry` 与全部注册点同步；
    名字只在各 `*Op::as_str` / `from_name` 的边界映射，spec 不再存字符串。
    全量三轮 17929/10655/414，逐 test ID 无回退，护栏 timeout 0 / step 0 /
    memory 3；其中两轮墙钟 529.7s / 549.4s 为环境离群，复测 84.9s 回到
    基线区间；编译警告 82 条。剩余：`builtin_arity` 与 `install_metadata`
    前缀解码、vm ⇄ builtins 模块环。
14. **P4 第 3e 批（2026-12-08）**：`builtin_arity` 从 builtins 移到
    `vm::native`，`NativeFunctionObject::install_metadata` 的显示名推导也
    集中到 `vm::native::display_name_for`（常量全部内联为字面量）；vm 不再
    为元数据回调 builtins。全量 17929/10655/414，逐 test ID 无回退，护栏
    timeout 0 / step 0 / memory 3，墙钟 85.6s，编译警告 82 条。
    剩余：把 name→metadata 的集中推导改为各注册点显式 `length` /
    `display_name`；解除 vm ⇄ builtins 模块环（底层类型下移）。
15. **P4 第 3f 批（2026-12-08）**：`NativeSpec` 增加 `length` / `display_name`
    字段，`NativeFunctionObject::new` 在注册期一次性算出并存入 spec；
    `install_metadata` 与 `set_length` 只读写 spec，不再重复推导。全量
    17929/10655/414，逐 test ID 无回退，护栏 timeout 0 / step 0 / memory 3；
    首轮墙钟 290.4s 为环境离群，复测 85.0s 回到基线区间；编译警告 82 条。
    剩余：把注册期的集中推导改为各调用点显式传值；解除 vm ⇄ builtins
    模块环（底层类型下移）。
16. **P4 第 3g 批（2026-12-08）**：`NativeFunctionObject::new` 改为显式接收
    `length` / `display_name`，64 个注册点全部传值；字面量名字写死元数据，
    循环注册点用各自表里的显式值。`builtin_arity` / `display_name_for`
    从 vm 移到 builtins，仅剩 3 个通用注册 helper 仍按名字推导。
    全量 17929/10655/414，逐 test ID 无回退，护栏 timeout 0 / step 0 /
    memory 3；墙钟 382.3s 为环境离群（同轮多次复测回落到 85s 区间）；
    编译警告 82 条。剩余：3 个通用注册 helper 的逐点显式化；
    vm ⇄ builtins 模块环（底层类型下移）。
17. **P4 第 3h 批（2026-12-09）**：4 个通用注册 helper 改为显式接收
    `length` / `display`，71 个调用点全部传值；字面量方法名写死元数据，
    循环注册点按各自 owner 计算。修正静态方法的 owner 前缀与
    `Object.assign` / `Proxy.revocable` / `String.raw` 的 arity，
    消除一次 3 条逐 test ID 回退。全量 17929/10655/414，逐 test ID 与
    逐套件无回退，护栏 timeout 0 / step 0 / memory 3，墙钟 94.8s，
    编译警告 82 条。剩余：循环注册点仍按名字求 length；
    vm ⇄ builtins 模块环（底层类型下移）。
18. **P4 第 3i 批（2026-12-09）**：把 15 处循环注册点的 arity 写进各自方法表，
    循环直接传 `length` 与 `name`，不再逐条查名字表；同步修正 WeakSet/Map/Set
    迭代器表与 Object statics 的元组形状。全量 17929/10655/414，逐 test ID 与
    逐套件无回退，护栏 timeout 0 / step 0 / memory 3，墙钟 86.9s，编译警告
    82 条。剩余 11 处循环点仍调用注册期 `builtin_arity`（Array/Boolean/Date/
    Number/String/Symbol/TypedArray/DataView/Object）；vm ⇄ builtins 模块环
    （底层类型下移）。
19. **P4 第 3j 批（2026-12-09）**：剩余 11 处循环注册点的 arity 全部写进
    各自方法表（Array/Boolean/Date/Number/String/Symbol/TypedArray/DataView/
    Object），循环直接传值；`builtin_arity` / `display_name_for` 两个名字
    元数据表已无任何调用者，删除。**至此 P4 第 1 项（元数据显式化）
    完成**。全量 17929/10655/414，逐 test ID 与逐套件无回退，护栏
    timeout 0 / step 0 / memory 3，墙钟 99.6s，编译警告 82 条。
    P4 仅剩：解除 vm ⇄ builtins 模块环（底层类型下移）。
20. **P4 第 4a 批（2026-12-09）**：19 个纯转换/函数元数据函数从 builtins
    下移到 `vm::convert`（`to_object` / `to_string_throwing` / `method_descriptor`
    / `native_function_name` 等），vm 侧改走本层，builtins 用重导出保持 API；
    vm → builtins 调用点从 237 降到 159。全量 17929/10655/414，逐 test ID 与
    逐套件无回退，护栏 timeout 0 / step 0 / memory 3；首轮墙钟 3695.4s 为
    极端环境离群，复测 89.1s 回到基线区间；编译警告 82 条。
    剩余 159 处调用主要是 VM 特有的内建实现后端（typedarray/reflect/proxy 等），
    需要 RuntimeOps 端口或再下移一批类型才能彻底解环。
21. **P4 第 4b 批（2026-12-09）**：well-known Symbol key、值注册表与
    `@@toPrimitive` / `description` 取值器下移到 `vm::symbols`，builtins
    重导出保持 API；vm → builtins 调用从 159 降到 132。全量两轮
    17929/10655/414，逐 test ID 与逐套件无回退，护栏 timeout 0 / step 0 /
    memory 3；首轮墙钟 339.1s 为环境离群，复测 81.9s 回到基线区间；
    编译警告 82 条。剩余 132 处调用主要是内建实现后端与按名分派表。
22. **P4 第 4c 批（2026-12-09）**：按用户要求把多项改造合批后只跑一次全量。
    本批继续把数组长度校验、JSON 字符串转义、Number 格式化（含 radix）、
    属性描述符转值、`Object.prototype.toString`、弱持有判定与未知内建
    判定共 8 类纯 helper 下移到 `vm::convert`，各原模块重导出保持 API；
    vm → builtins 调用从 132 降到 115。单次全量 17929/10655/414，
    逐 test ID 与逐套件无回退，护栏 timeout 0 / step 0 / memory 3，
    墙钟 138.2s，编译警告 82 条。剩余 115 处调用仍为内建实现后端与
    按名分派表，需要 RuntimeOps 端口注入才能彻底解环。
23. **P4 第 4d 批（2026-12-09）**：继续合批改造后单次全量验证。下移
    `ErrorType`（含 name/derive）、Number 三个 `*Ready` 格式化函数、
    `global_encode_uri`，以及 7 个内建构造器实现（`Object` / `Array` /
    `Boolean` / `Number` / `String` / `Function` / `Error`，含 `options_cause`
    与 `error_message_descriptor`），原模块重导出保持 API；vm → builtins
    调用从 115 降到 95。单次全量 17929/10655/414，逐 test ID 与逐套件
    无回退，护栏 timeout 0 / step 0 / memory 3，墙钟 81.1s，编译警告
    81 条（较基线少 1 条）。剩余 95 处调用仍为按名分派表与少数内建后端，
    需要 RuntimeOps 端口注入才能彻底解环。**该判断已被 2026-12-10 审计修正：
    不再继续 4e/4f，改按纠偏文档 C1–C7 施工。**

24. **2026-12-10 方向修正**：审计发现 4a–4d 只降低了调用计数，环并未断开
    （`convert.rs:660` 回头调 builtins，builtins 又重导出 convert）。后续按
    [`CORRECTION-2026-12-10.md`](CORRECTION-2026-12-10.md) 执行：
    C0 release GC 断言降级 → C1 ToPropertyKey 单入口 → C2 删名字分派 →
    C3 集合族拆解 → §6.1 补完 P3 双表示 → C4 exotic 下移 → C5 算法/
    Intrinsics → C6 Realm 收编 Builtins → C7 架构护栏。
    解环完成判据：`grep -rn "crate::builtins" src/vm/` 仅剩 1 处（`VM::new` 安装行），
    其余为 0。

25. **C2-续5 待做（诊断已完成，2026-12-10）**：`exec.rs` 最后 1 处名字兜底不是必需的，
    9 条 features 回退对应三个真 bug：① `descriptor_to_value` / `object_from_entries`
    产出的普通对象没有 `Object.prototype`；② 原始值接收者查属性前没做 `ToObject`
    （`(5).toString()`、`Symbol().toString()`）；③ 一条测试写死了非规范行为
    （`new Object(42).concat` 应为 TypeError）。已验证修法与实测数字见
    `docs/CORRECTION-2026-12-10.md` §5「C2-续5」；顺带要删 `exec.rs` 重复的
    `StringOp` 块、把 `builtins/dispatch.rs::static_pure_entry` 改成真正直绑函数。

C0（2026-12-10）：`Gc::live_slot` 的 release `assert`/`assert_eq` 降为
`debug_assert`，新增 `try_live_slot` 受控探测并用于 ephemeron 存活判定；
`ptr_eq` 改为槽地址+generation 双比；旧 should_panic 单测改为断言受控
返回值，guards 增源码扫描禁止生产路径裸 assert / 依赖计数 95→95（本批
不改依赖方向，`crate::builtins` 按文件分布不变） / 三级 lib 275、
features 679（1 ignored）、guards 8、golden 1，全绿；`BIUJS_GC_STRESS=1`
features 679 全绿 / 全量：本批按施工单只跑三级 + GC stress，未跑 / 逐
test ID：本批未跑 / 未完成项：C1–C7、§6.1 双表示删除。

C1（2026-12-10）：RuntimeOps 增加 to_property_key（可重入 ToPrimitive +
Symbol/String 分流），vm 侧 9 处 reflect::to_key 全部改走它；reflect.rs
公开 to_key 改名私有 key_from_value，reflect::to_key 引用归零；新增 3 条
对象键/符号键回归 / 依赖计数：crate::builtins 在 vm 仍 95 处，本批减少
reflect::to_key 9 处 / 三级：lib/guards 待合批，features 新增 C1 回归 1
条通过 / 全量：按用户合批验证授权，留待 C2 批末统一跑 / 逐 test ID：待
合批 / 未完成项：object.rs 的 8 处键转换（C2 后）、C2–C7、§6.1。

C2（部分，2026-12-10）：删除 LegacyProtoOp/StaticOp 名字枚举与
NativeEntry::LegacyProto/LegacyStatic 变体；注册点改为在 builtins::dispatch
直接绑定函数指针（新增 VM::heap_mut 访问器）；Symbol.prototype.toString
注册误绑 RegExp 导致 2 条回退，已按 thisSymbolValue 解包根因修正。
依赖计数 95→84（`crate::builtins` 按文件：native_hosts/mod/proxy/native
仍有调用；call_static_method/call_prototype_method 等按名分派表未删） /
三级 lib 275、features 680（1 ignored）、guards 8、golden 1，全绿 / 全量
17929-10655-414，护栏 0/0/3，墙钟 83.0s / 逐 test ID 无回退 / 未完成项：
C2 剩余按名分派表（14 处）、C3–C7、§6.1 双表示删除。

C2-续（2026-12-10）：回退了在 vm 侧新增 crate::builtins 路径的错误做法
（计数曾 84→105）；改为注册期构造 ObjectStaticData，以 &'static 指针存进
VmSlot/NativeEntry，vm 侧只消费；object_static_vm 不再按名字查纯实现表；
Object.getOwnPropertySymbols 的非对象参数语义移入 VM 入口。
依赖计数 84→83（按文件：vm/native_hosts 与 vm/mod 等仍调用名字表），但
call_static_method/call_prototype_method 仍有 14 处直接调用，C2 未完 /
三级 lib 275、features 680（1 ignored）、guards 8、golden 1，全绿 /
全量 17929-10655-414，护栏 0/0/3，墙钟 83.8s / 逐 test ID 无回退 /
未完成项：其余 14 处按名分派、C3–C7、§6.1。

C2-续2（2026-12-10）：把 7 处字面量名字的静态调用改成直调具体
builtins 函数，object_static_vm 的三处动态名字改为已注册函数指针；
builtins::object 开放为 pub(crate)。名字表调用 14→7，依赖计数 83→80 /
三级 lib 275、features 680（1 ignored）、guards 8、golden 1，全绿 /
全量 17929-10655-414，护栏 0/0/3，墙钟 81.3s / 逐 test ID 无回退 /
未完成项：7 处 call_prototype_method 动态名字调用、C3–C7、§6.1。

C2-续3（2026-12-10）：为 StringOp 增加 call 入口（实现在 builtins/string.rs），
string_proto_host 与 string_prototype_method 不再走 call_prototype_method
名字表；exec.rs 改传 StringOp，未知方法保留原回退语义。
名字表调用 7→5，依赖计数 80→78 / 三级 lib 275、features 680（1 ignored）、
guards 8、golden 1，全绿 / 全量 17929-10655-414，护栏 0/0/3，墙钟 83.1s /
逐 test ID 无回退 / 未完成项：5 处 call_prototype_method、C3–C7、§6.1。

C2-续4（2026-12-10）：ArrayOp / TypedArrayProtoOp 增加 call 入口，
array_proto_host、typed_array_proto_host 与两个 species/index 宿主改走
枚举直连；曾试探移除 exec.rs 的通用名字分派兜底，features 出现 9 条回退
（Symbol/DataView/Object 等），按纪律恢复该兜底。
名字表调用 5→1，依赖计数 78→74 / 三级 lib 275、features 680（1 ignored）、
guards 8、golden 1，全绿 / 全量 17929-10655-414，护栏 0/0/3，墙钟 82.1s /
逐 test ID 无回退 / 未完成项：exec.rs 1 处通用兜底、C3–C7、§6.1。

C2-续5（2026-12-10，C2 完成）：按评审诊断修三个真 bug —— 普通对象
补 Object.prototype（descriptor_to_value / Object.fromEntries）、原语接收者
属性查找先 ToObject（this 仍保留原语值）、非规范 concat 用例改正；删掉
exec.rs 最后 1 处 call_prototype_method 兜底与两张名字表，static_pure_entry
改为直接函数引用，清理 12 个死函数，删重复 StringOp 分支；新增 2 条原型链
回归。依赖计数 74→73，全仓 call_static_method/call_prototype_method = 0 /
三级 lib 275、features 682（1 ignored）、guards 8、golden 1，全绿 /
全量 17936-10655-407，护栏 0/0/3，墙钟 81.6s（更新基线复测 81.9s），
7 条 failed→passed、0 回退 / 逐 test ID 无回退 / 未完成项：C3–C7、§6.1。

C3（第一批，2026-12-10）：CollectionOp 增加 call/is_pure，集合宿主
对 get/has/set/delete/clear/add 等纯方法按枚举直连具体实现，不再走
map_method/set_method/weakmap_method/weakset_method 的名字分支；
VM 方法仍由原宿主处理。依赖计数保持 73（本批消除按名字选实现的分支，
但未减少 crate::builtins 路径数）/ 三级 lib 275、features 682（1 ignored）、
guards 8、golden 1，全绿 / 全量 17936-10655-407，护栏 0/0/3，墙钟 82.3s /
逐 test ID 无回退 / 未完成项：四个 *_method 仍保留纯分支待删、C4–C7、§6.1。

C3（收尾，2026-12-10，C3 完成）：map_method / set_method / weakmap_method
改为按 CollectionOp 穷举分派并删除纯分支，weakset_method 删除；迭代器
改走 map_iterator / set_iterator 并在宿主内补回 brand check（曾因此出现
19 条 Map/Set 回退，已按根因修正）。依赖计数 73→57 / 三级 lib 275、
features 682（1 ignored）、guards 8、golden 1，全绿 / 全量
17936-10655-407，护栏 0/0/3，墙钟 82.3s / 逐 test ID 无回退 /
未完成项：C4–C7、§6.1。

C4（第一批，2026-12-10）：proxy_construct 从 builtins::proxy 移入
vm::proxy（作为 VM 关联函数），原型改为从 heap.realm() 取；vm/mod.rs 与
native_hosts.rs 改走本层调用，清理无用导入。依赖计数 57→55 / 三级
lib 275、features 682（1 ignored）、guards 8、golden 1，全绿 / 全量
17936-10655-407，护栏 0/0/3，墙钟 81.4s / 逐 test ID 无回退 /
未完成项：typedarray/arraybuffer/dataview construct 与 internal method
待移入 vm/exotic，C5–C7、§6.1。

C4（第二批，2026-12-10）：TypedArray/ArrayBuffer/DataView 的常量、构造与
internal method 整体纯移动到 src/vm/exotic/typedarray.rs，builtins 侧仅保留
注册并通过重导出复用；vm/mod.rs 与 native_hosts.rs 改走本层调用。
依赖计数 55→40 / 三级 lib 275、features 682（1 ignored）、guards 8、
golden 1，全绿 / 全量 17936-10655-407，护栏 0/0/3，墙钟 81.4s /
逐 test ID 无回退 / 未完成项：C5 算法、C6 Realm 收编 Builtins、C7 护栏、
§6.1。

C5（第一批，2026-12-11）：新增 vm::algorithms，把 string_from_char_code /
string_from_code_point / split_string 与 json_number / json_parse（含解析器）
纯移动到 vm；vm 侧改走本层调用，builtins 重导出保持 API；顺手修掉
vm::convert 中 error_constructor 回指 builtins::wrapper_prototype 的调用。
依赖计数 40→34 / 三级 lib 275、features 682（1 ignored）、guards 8、
golden 1，全绿 / 全量 17936-10655-407，护栏 0/0/3；首轮墙钟 646.6s
超过基线 2 倍，按纪律保留制品复测两次 91.9s / 91.4s
（target/qa/c5a-r1.jsonl、r2.jsonl），两次均与基线逐 test ID 无回退，
判定首轮为环境抖动 / 逐 test ID 无回退 / 未完成项：C5 剩余算法、
C6 Realm 收编 Builtins、C7 护栏、§6.1。

C5（第二批，2026-12-11）：parseInt / parseFloat / decodeURI 及其 URIError
路径移入 vm::algorithms::global；RegExp 构造与 normalise_flags 移入
vm::exotic::regexp；MAX_MATERIALIZED_LEN 与 CLASS_CTOR_FLAG 移入 vm::algorithms，
builtins 重导出保持 API。依赖计数 34→24 / 三级 lib 275、features 682
（1 ignored）、guards 8、golden 1，全绿 / 全量 17936-10655-407，护栏 0/0/3；
脚本墙钟 343.4s（>2× 基线），保留制品复测两次 82.5s / 81.3s
（target/qa/c5b-r{1,2}.jsonl），两次与基线逐 test ID 无回退 /
逐 test ID 无回退 / 未完成项：date 构造、C6 Realm 收编 Builtins、
C7 护栏、§6.1。

C6（起步，2026-12-11）：create_error_object / runtime_error_to_js_error
从 builtins::error 移入 vm::realm，按原型名从 heap.realm() 取对应错误原型，
去掉错误路径对 Builtins 的 typed 字段依赖；调用点同步去掉 &self.builtins。
依赖计数 24→20 / 三级 lib 275、features 682（1 ignored）、guards 8、
golden 1，全绿 / 全量 17936-10655-407，护栏 0/0/3，runner 墙钟 84.6s
（制品 target/qa/c6a-r1.jsonl）/ 逐 test ID 无回退 / 未完成项：
Realm 收编其余 Builtins 原型字段、C7 护栏、§6.1。

C6（第二批，2026-12-11）：RegExp prototype getter / is_regexp_receiver 移入
vm::exotic::regexp，Function.prototype.toString 与 identifier 判定移入
vm::algorithms::function，Symbol 构造器与 format_number 移入 vm 层，
Date 构造及其 [[DateValue]] 辅助移入 vm::exotic::date；builtins 重导出保持
API。依赖计数 20→15 / 三级 lib 275、features 682（1 ignored）、guards 8、
golden 1，全绿 / 全量 17936-10655-407，护栏 0/0/3；首轮 runner 墙钟
416.5s（>2× 基线），按纪律保留 target/qa/c6b-r{1,2,3}.jsonl 复测两次
81.7s / 80.5s，三次与基线逐 test ID 均无回退 / 逐 test ID 无回退 /
未完成项：对象辅助、regexp 传统实现、Builtins 原型字段收编、C7、§6.1。

C6（收口，2026-12-11）：删除 VM.builtins 字段与 Builtins 导入，新增
builtins::install 一次性入口；VM 侧原型改从 heap.realm() 取，Trace 同步改
从 realm 生根。首次改造让 install 每次 run 新建原型，跨 run 身份漂移，
features 2 条与 test262 18 条回退；根因是原型身份必须跨 run 稳定，改为
install 先从 realm 复用已有原型（并注册 ArrayBuffer/DataView），复测清零。
依赖计数 15→16（两处 install 调用；其余 14 处未变）/ 三级 lib 275、
features 682（1 ignored）、guards 8、golden 1，全绿 / 全量
17936-10655-407，护栏 0/0/3，runner 墙钟 80.4s
（制品 target/qa/c6c-r2.jsonl）/ 逐 test ID 无回退 / 未完成项：
合并 install 调用点、对象辅助与 regexp 传统实现、C7、§6.1。

C6（第三批，2026-12-11）：对象辅助（描述符应用、defineProperty、
getPrototypeOf/setPrototypeOf、__proto__ 访问器）、Reflect.target_of、
Map/Set 接收者校验与 size getter 整体移入 vm::algorithms::object，
builtins 仅重导出；vm 调用点改走本层。依赖计数 16→8 / 三级 lib 275、
features 682（1 ignored）、guards 8、golden 1，全绿 / 全量
17936-10655-407，护栏 0/0/3，runner 墙钟 80.1s
（制品 target/qa/c6d-r1.jsonl）/ 逐 test ID 无回退 / 未完成项：
date_as_function、match_all_matches、regexp 传统实现、install 调用点合并、
C7、§6.1。

C6（第四批，2026-12-11）：date_as_function 与其私有依赖（as_date/
date_value/date_to_string）移入 vm::exotic::date；match_all_matches 与
as_regexp/match_array 移入 vm::exotic::regexp；builtins 仅重导出。
依赖计数 8→6 / 三级 lib 275、features 682（1 ignored）、guards 8、
golden 1，全绿 / 全量 17936-10655-407，护栏 0/0/3，runner 墙钟 80.0s
（制品 target/qa/c6e-r1.jsonl）/ 逐 test ID 无回退 / 未完成项：
regexp_match/search/split/replace 四处、install 调用点合并、C7、§6.1。

C6（收官）+ C7（2026-12-11）：regexp_match/search/split/replace 与
matcher_for/expand_replacement 移入 vm::exotic::regexp；两处 install 调用
合并为 VM::install_builtins 单点；tests/guards.rs 新增源码扫描护栏，
src/vm 只允许 1 处 crate::builtins（启动安装）。依赖计数 6→1，解环判据达成 /
三级 lib 275、features 682（1 ignored）、guards 9、golden 1，全绿 / 全量
17936-10655-407，护栏 0/0/3，runner 墙钟 79.6s
（制品 target/qa/c7-r1.jsonl）/ 逐 test ID 无回退 / 未完成项：
§6.1 删除 Value::Function / func_objs 双表示。

P3（第一批，2026-12-11）：提升的函数声明与递归自引用在入口物化成函数对象，
运行期 Value::Function(u32) 变体删除（编译器列出并清理全部位点），
get_value(Symbol) 不再产出裸函数引用；同步更新 New.callee 角色元数据与
bytecode golden。首次改造让递归自引用每次调用新建对象，test262 回退 965 条
（new F() 内 this instanceof F 为假），改为 LoadCurrentFunction 后清零。
依赖计数 1（解环保持）/ 三级 lib 275、features 682（1 ignored）、guards 9、
golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，runner 墙钟 84.0s
（制品 target/qa/p3-r2.jsonl），2 条 failed→passed、0 回退 / 逐 test ID 无回退 /
未完成项：删除 func_objs / materialize_function / function_object_id /
as_object_value 与相关特判；基线快照待 P3 完成后统一刷新。

P3（第二批，2026-12-11，P3 完成）：删除 func_objs memo 与
materialize_function，内部按函数 id 的调用改为 make_capturing_function_object；
as_object_value 退化为身份读取后删除全部调用点；function_object_id 改为直接
读 FunctionObject.func_id；编译器 IR 的 Value::Function 更名 FuncRef，
运行期 `Value::Function`/func_objs/materialize_function/function_object_id/
as_object_value 全仓归零；新增 6 条 R1/身份/new.target 探针。
判据：grep Value::Function / func_objs src/ = 0；crate::builtins in vm = 1 /
三级 lib 275、features 683（1 ignored）、guards 9、golden 1，全绿 / 全量
17938-10655-405（97.79%），护栏 0/0/3，墙钟 85.4s；基线快照与文档数字
已刷新（2 条 failed→passed，0 回退）/ 逐 test ID 无回退 / 未完成项：无。

P5（第一批，2026-12-11）：公开 Module::verify()（复用编译期 verifier），
CLI 增加 `biujs verify <file>` 子命令，run/dump 路径同步显式复验；
PLAN 状态栏按 C0–C7/P3 结果更正（P1/P4 完成、P5 进行中）。
依赖计数保持 1 / 三级 lib 275、features 683（1 ignored）、guards 9、
golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，墙钟 82.5s /
逐 test ID 无回退 / 未完成项：逐边 phi、frame-owned continuation、生成器
按帧恢复、P6 Host 边界。

P5（第二批，2026-12-11）：FrameBirth 增加 geometry，note_frame 成为 rbp/rsp
唯一写入点；生成器恢复只把快照几何交给 note_frame，不再直接改写 VM 全局
rbp/rsp。首次遗漏 note_frame 中的几何安装导致 5 条生成器回退，补齐后清零。
依赖计数保持 1 / 三级 lib 275、features 683（1 ignored）、guards 9、
golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，runner 墙钟 81.1s
（制品 target/qa/p5-r2.jsonl）/ 逐 test ID 无回退 / 未完成项：
IR 逐边 phi、frame-owned EH/completion、P6 Host 边界。

P5（第三批，2026-12-11）：SSABuilder 增加 SSA 结构校验（跳转/分支实参与
目标块 phi 参数个数一致、终止指令与 CFG 后继一致），编译期强制；校验立刻
抓到真实静默截断：同一前驱的 Jump/BrIf 经多条边指向同一块时 phi 实参被
重复追加，已按根因修复。依赖计数保持 1 / 三级 lib 275、features 683
（1 ignored）、guards 9、golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，
runner 墙钟 82.8s（制品 target/qa/p5-r3.jsonl）/ 逐 test ID 无回退 /
未完成项：逐边 Edge{arguments}、frame-owned EH/completion、P6 Host 边界。

P5（第四批，2026-12-12）：CFG 边权从 () 改为 Edge{kind, arguments}，
新增 EdgeKind::{Normal, Exception}；正常跳转/分支边与异常边首次可区分，
phi 实参仍留在指令里（迁移留后续批次）；新增边种类单测。依赖计数保持 1 /
三级 lib 276、features 683（1 ignored）、guards 9、golden 1，全绿 / 全量
17938-10655-405，护栏 0/0/3；首轮 runner 墙钟 411.6s（>2× 基线），
按纪律保留 target/qa/p5-r{4,5,6}.jsonl 复测两次 183.7s / 87.0s，
三次与基线逐 test ID 均无回退 / 逐 test ID 无回退 / 未完成项：
把 phi 实参从指令迁到 Edge.arguments、frame-owned EH/completion、P6 Host。

P5（第五批，2026-12-12）：phi 实参从跳转指令迁到 Edge.arguments —— SSA
写边、codegen 读边、verify_ssa 验边；Jump/BrIf/Throw/ResumeException 四条
路径同步；指令里的 args 暂时保留为未用镜像（后续删除）。依赖计数保持 1 /
三级 lib 276、features 683（1 ignored）、guards 9、golden 1，全绿 / 全量
17938-10655-405，护栏 0/0/3，runner 墙钟 85.6s
（制品 target/qa/p5-r7.jsonl）/ 逐 test ID 无回退 / 未完成项：
删除指令中的 args 镜像、frame-owned EH/completion、P6 Host 边界。

P5（第六批，2026-12-12）：删除 IR 跳转/异常指令中的 phi 实参镜像 ——
Jump/BrIf/Throw/ResumeException 不再携带 args，Edge.arguments 成为唯一来源；
同步 builder、Instruction 的 use/def/Display/rename、SSA 重命名、codegen 与
verifier。依赖计数保持 1 / 三级 lib 276、features 683（1 ignored）、guards 9、
golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，runner 墙钟 81.1s
（制品 target/qa/p5-r8.jsonl）/ 逐 test ID 无回退 / 未完成项：
frame-owned EH/completion、P6 Host 边界。

P5（第七批，2026-12-12）：SehRecord 删除 saved_rbp/saved_rsp，EH 回退
只信 unwind_frames_to 从帧几何派生出的 rbp/rsp；生成器挂起/恢复后 EH 快照
不再携带旧栈地址。依赖计数保持 1 / 三级 lib 276、features 683（1 ignored）、
guards 9、golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，runner 墙钟
83.0s（制品 target/qa/p5-r9.jsonl）；yield 套件定向 42/2/19 与基线一致 /
逐 test ID 无回退 / 未完成项：frame-owned completion（delayed_return /
pending_exception 等仍寄存在 SehRecord）、P6 Host 边界。

P5（第八批，2026-12-12）：frame-owned completion —— Frame 与生成器快照携带
FrameCompletion::{Return, Jump, Throw}（带 SEH 区域身份），SehRecord 删除
pending_exception / delayed_return* / delayed_jump_target；set_completion /
take_completion 归帧，ResumeExc 只认本区域的完成值。首次单槽实现让内层
finally 的正常完成误吃外层 pending throw（1 条 feature 回退），按根因给完成值
加区域身份后清零。依赖计数保持 1 / 三级 lib 276、features 683（1 ignored）、
guards 9、golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，runner 墙钟
83.7s（制品 target/qa/p5-r10.jsonl）/ 逐 test ID 无回退 / 未完成项：P6 Host 边界。

P6（第一批，2026-12-12）：建立最小 Host 边界 —— host::Host trait +
StdHost，console 从 builtins 迁到 host/console.rs，由 Host::install_globals
安装；VM 持有 Box<dyn Host> 并提供 with_host 嵌入 API；语言内建层不再注册
console。依赖计数保持 1 / 三级 lib 276、features 683（1 ignored）、guards 9、
golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，runner 墙钟 81.0s
（制品 target/qa/p6-r1.jsonl）/ 逐 test ID 无回退 / 未完成项：
$262 迁出 VM、module loader 显式 NotImplemented、CLI 统一走 Host。

P6（第二批，2026-12-12）：$262 从 VM 迁到 host::Test262Host，
Host::install_test_globals 每次 run 在 realm 换新后重装；VM 删除 test_hosts
布尔与 install_test_hosts，with_test_hosts 改为换宿主；module loader 空壳改为
显式 NotImplemented。依赖计数保持 1 / 三级 lib 276、features 683（1 ignored）、
guards 9、golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，runner 墙钟
81.6s（制品 target/qa/p6-r2.jsonl）/ 逐 test ID 无回退 / 未完成项：
CLI 统一走 Host（AST 直出评估按计划不做，除非有明确收益）。

P6（收官，2026-12-12）：补嵌入 API 的可用性 —— vm::Heap 公开导出，
新增自定义 Host 集成测试（嵌入方注册宿主全局）；CLI/test262 共用同一 VM
核心与 Host 安装链。依赖计数保持 1 / 三级 lib 276、features 684（1 ignored）、
guards 9、golden 1，全绿 / 全量 17938-10655-405，护栏 0/0/3，runner 墙钟
80.8s（制品 target/qa/p6-r3.jsonl）/ 逐 test ID 无回退 / P6 完成；
主计划 P0–P6 与纠偏 C0–C7/§6.1 全部完成。

B0（2026-12-12）：manifest 新增 `Decision::Deferred`，把 pinned test262 下
`language/` 与 `built-ins/` 的全部 85 个未登记目录逐一落到 Include/Exclude/
Deferred，`Deferred` 只写理由与目标批次、不进分母；新增
`manifest_covers_every_suite_directory` 与 Deferred 契约测试，让"实现了但测不到"
硬失败。按计划评估后把 `language/arguments-object`（91/13）、
`language/block-scope`（100/8）、`language/function-code`（94/0）三个 ES5 目录
纳入分母（均 ≥50%），其余 6 个审查点名目录记 Deferred 并指向 B7/B9。
文档按源码纠偏：`ARCHITECTURE.md` 清除 `Value::Function`/`Module.strict`/
TLS 原型/`invoke_boundaries` GC 闸门等已删除设施，`PROJECT.md` 的已实现清单
增加入册状态列，批次表加入 B0–B9。
三级 lib 276 / features 684（1 ignored）/ guards 9 / golden 1，全绿；
`cargo test --release --test test262_manifest` 2 项全绿；pin 校验通过。
全量两轮 18223-10974-426（97.72%，护栏 0/0/3，墙钟 88.2s / 84.1s），
逐 test ID 与逐套件无回退；基线快照与 README/PROJECT/phase2 数字已刷新。
注：改造方案 §2.4 预期"数字不变"，但 B0 的评估结论是把三个 ES5 目录 Include，
分母新增 625 条用例，故通过率从 97.79% 变为 97.72%（真实覆盖变化，非回退）。

B1（2026-12-12）：`Value::to_number`/`to_js_string` 改名为
`*_primitive` 并降为 `pub(crate)`，加 `debug_assert!(is_primitive())` 契约；
全仓 198 处无参调用机械迁移，旧名归零。debug 档 features 暴露 3 处对象误入
（`reflect_static` 错误消息、JSON boxed Boolean），已修。`Math` 全族改为
`VmImpl`（`RuntimeOps::to_number`），`GlobalBuiltin` 的
parseInt/parseFloat/isNaN/isFinite 同样走 `RuntimeOps`；`Number.parseInt ===
parseInt`、`Number.parseFloat === parseFloat` 通过共享同一函数对象实现。
`Number.isNaN`/`Number.isFinite` **按规范**保持与全局版本不同（不做 ToNumber），
计划 §3.3 的"同理"表述与 ES2015 冲突，已纠正。删除无调用者的 `call_native`
按名分派死代码。guards 新增旧名扫描与 RuntimeOps 可重入断言；新增
`tests/features/b1_reentrant_conversion.rs` 钉住 5 组探针。
三级 lib 276 / features 689（1 ignored）/ guards 10 / golden 1，全绿；
全量两轮 18225-10974-424（97.73%，护栏 0/0/3，墙钟 84.9s / 84.7s），
逐 test ID 无回退、2 条 failed→passed（`Number/parseInt.js` / `parseFloat.js`），
逐套件 `built-ins/Number` 296→298；基线已刷新。

B2（2026-12-12）：`iterator_close` 改用 GetMethod 语义 —— `null`/`undefined`
视为无方法，getter 异常可传播（Throw 完成保留原错误），非可调用与 `return()`
返回值检查遵守 ES 7.4.6；`Instr::IterClose` 增加 `mode` 操作数携带
`over_abrupt`，IR/lowering 同步。for-of 正常耗尽不再误调 `IteratorClose`
（此前 `continue` 到自然结束会多关一次）；`return` 与逃出循环体的 `throw`
从内到外关闭活跃迭代器，而循环体内 `try{catch}` 能就地捕获的 throw 不关闭
（否则会把迭代器提前关掉，曾造成 4 条 EH/循环回退，按逐 test ID 定位后修正）。
审查 §3.2 的"每步 Get(next) 要缓存"与 ES `IteratorNext` 规范冲突
（`Invoke` 每次都取 `Get`），**未实施**。新增
`tests/features/b2_iterator_close.rs`（8 组探针）与 bytecode golden 重生成。
三级 lib 276 / features 697（1 ignored）/ guards 10 / golden 1，全绿；
`iter.js` 与 Node 逐位一致（break 1 / throw 1 / return 0 / cont 0）。
全量两轮 18230-10974-419（97.75%，护栏 0/0/3，墙钟 84.3s / 84.2s），
逐 test ID 无回退、5 条 failed→passed（for-of 4 条 + class 1 条），
逐套件 for-of 609→613、class 1194→1195；基线已刷新。

B3（2026-12-12）：Array/String `slice` 的 `end === undefined` 改为按 `len`
处理。实际有三处分派需要对齐：内建快路径、泛型路径、以及
`native_hosts::try_array_read_method` 的第三份实现（后者经 `relative_index`
把 `Some(undefined)` 走 `ToNumber` → NaN → 0，是"探针改不动"的真正根因）。
宿主 coercion 阶段对象 `ToPrimitive` 得到 `undefined` 时会抹掉"参数原本是
对象"的信息，已对 slice 族的数字参数规范成 NaN（保留 `lastIndexOf` 的
NaN ⇒ +∞ 语义，避免新回退）。新增 `tests/features/b3_slice_undefined.rs`
（5 组断言，含泛型路径与显式 0）。三级 lib 276 / features 702（1 ignored）/
guards 10 / golden 1，全绿；全量两轮 18235-10974-414（97.78%，护栏 0/0/3，
墙钟 91.4s / 93.3s），逐 test ID 无回退、5 条 failed→passed（Array 2 条、
String 3 条），基线已刷新。

B4（2026-12-12）：class 声明绑定改为可变词法绑定（`collect_binding_kinds` /
`collect_lexical_names` 两处），TDZ 与 class 表达式内部名路径未动；class 的
`prototype` 描述符改为 `{W:false, E:false, C:false}`（普通函数保持 W:true）；
`extends null` 通过 IR 层的 null 比较 + phi 合并实现，跳过对 null 取
`"prototype"`，`C.prototype` 以 null 为原型，`C` 的 `[[Prototype]]` 为 null。
class 表达式内部名在类体内不可见是既有独立缺陷，不在 B4 范围。
新增 `tests/features/b4_class_semantics.rs`（5 组断言）；三级 lib 276 /
features 707（1 ignored）/ guards 10 / golden 1，全绿；全量两轮
18238-10974-411（97.80%，护栏 0/0/3，墙钟 94.3s / 84.5s），逐 test ID 无回退、
3 条 failed→passed（均在 `language/statements/class`），基线已刷新。

B5（2026-12-12，部分）：catch 参数进入 `collect_lexical_names_deep` /
`collect_binding_kinds`，并在声明点建 cell；`emit_closure_vars` 对块级 cell
不再因脚本顶层同名 `var` 跳过捕获。核心语义已修：`var f; try{throw 1}
catch(e){f=()=>e}; f()` 返回 1，块内 `let` 与闭包内改写同样正确，
新增 `tests/features/b5_catch_scope.rs`（4 组断言）。
**未达成部分**：审查列出的 5 条 `language/statements/try` 用例仍未转通过
（`scope-catch-param/block-lex-*`、`S12.14_A7_T1`）。根因是 `binding_id`
按裸名字 intern：catch 参数与脚本顶层同名 `var x`、或嵌套 `catch (e)` 同名
时共用同一 cell，无法表达 ES 要求的两个独立词法环境。曾尝试给 catch 参数
私有 id 并向闭包传递映射，实例能捕获但外部同名赋值触发 TDZ，且没有任何
test262 用例转通过，已按纪律回退该实验。后续应做 **binding id 作用域化**
（按 `(scope, name)` 分配 id）后重做本批剩余部分，不靠名字打补丁。
三级 lib 276 / features 711（1 ignored）/ guards 10 / golden 1，全绿；
全量 18238-10974-411（97.80%，护栏 0/0/3，墙钟 85.5s），逐 test ID 与
逐套件无回退、0 改善；数字未变故基线不刷新。

B6（2026-12-13）：新增 `src/vm/wtf8.rs`（canonical WTF-8 容器，
7 组单测钉住三条不变量）与 `src/compiler/source_text.rs`（oxc
`\u{FFFD}XXXX` 孤立代理位解码，5 组单测）。`Value::String` 一次性换成
`Rc<Wtf8Buf>`，`Constant::String` 同步，`utf16`/`atom`/`property`/
`runtime_ops`/string builtins/JSON/host 边界同步铺开，不留双表示。
`charCodeAt` / `fromCharCode` / `JSON.stringify` 的代理位往返正确，
默认排序与关系运算统一走码元序；字符串迭代器按码点（代理对合并）。
中途按逐 test ID 定位并修复 3 条回退：toString/valueOf 的 non-generic
检查被误改成强制转换、以及字符串迭代器误按码元遍历。
三级 lib 288 / features 711（1 ignored）/ guards 10 / golden 1，全绿；
全量两轮 18239-10974-410（97.80%，护栏 0/0/3，墙钟 85.1s / 105.8s），
逐 test ID 无回退、1 条 failed→passed（for-of/string-astral-truncated），
基线已刷新。

B7（2026-12-13）：新增 `src/vm/regex_translate.rs`（单遍扫描翻译表，
9 组单测）：恒 `unicode(true)`，`.` / `\d\D\w\W\s\S` / `^$` / 各类转义按
ES2015 显式表达；不引入捕获组；反向引用、前后顾、命名组、property escape、
代理位超出资源上限一律构造期 SyntaxError，设 `size_limit` / `nest_limit`。
`RegExpObject::new` 改 `Result`，`compiled` 去 `Option`，所有 "not supported
by this engine" 路径删除；正则字面量在 `SemanticAnalyzer` 里做 Early Error
校验。按逐 test ID 修复 2 条回退：`String.prototype.match/search` 的
`RequireObjectCoercible(this)` 一直缺失，以前被 `/./` 编译失败的 TypeError
掩盖，翻译层修好后暴露，补回规范第 1 步反而多修 3 条。
入册：`language/literals/regexp` 从 Deferred 转 Include（59 passed / 16 failed，
78.7%，护栏 0/0/0）。`built-ins/RegExp` 定向 508/287（63.9%）达到门槛，但其中
2 条 generated 用例遍历全 Unicode 空间触发 step-limit 护栏，按 §5.4 保持
Deferred 并在 manifest 写明原因，待逐用例跳过机制或预算调整后入册。
新增 `tests/features/b7_regexp.rs`（7 组）；三级 lib 297 / features 718
（1 ignored）/ guards 10 / golden 1，全绿；全量 18301-11137-423（97.74%，
护栏 0/0/3，墙钟 81.9s / 85.8s），逐 test ID 无回退、3 条改善，
238 条新入册用例；基线已刷新。

B8（2026-12-13）：删掉 f64 上的 `half_up`（`(x*f+0.5).floor()/f`），改为
从 f64 位模式 `(mantissa, exp2)` 生成精确十进制（base-1e9 小整数乘 2 或 5，
不引 BigInt），`toFixed` / `toExponential` / `toPrecision` 共用同一系数。
`toExponential` / `toPrecision` 的指数按 ES「k 最小」取**最短往返表示**的
指数，舍入仍用精确值；`toFixed(0)` 不再短路成 `ToString`（`0.toFixed(2)`
正确给 `0.00`）；`d=0` / `p=1` 不再多输出小数点。新增 4 组单测钉住
`0.5` / `1.005` / `2.5` / `1e21` / `5e-324` 与 0/100 位边界；与 Node 的
13 组浮点格式化矩阵逐行一致（仅 CLI 尾行差异）。按逐 test ID 定位并修复
6 条回退（指数格式的空小数部分、toFixed(0) 短路、精度 0 边界）。
三级 lib 301 / features 718（1 ignored）/ guards 10 / golden 1，全绿；
全量两轮 18302-11137-422（97.75%，护栏 0/0/3，墙钟 83.6s / 83.0s），
逐 test ID 无回退、1 条改善（`toPrecision/range`），基线已刷新。

B9（2026-12-13，进行中）：按根因拆成独立提交，已落三项：
① `Array.prototype[Symbol.unscopables]` 补对象与描述符（新增
`UNSCOPABLES_SYMBOL_ID`，2 条改善）；② `to_property_descriptors` 的
Properties 参数先 ToObject（4 条改善）；③ `Object.getOwnPropertyDescriptors`
返回对象改为继承 `Object.prototype`（1 条改善）。中途 `well_known()` 拿不到
symbol key 导致 Array 套件全崩，按逐 test ID 定位后改用 `PropertyKey::Symbol`
显式 id。三级 lib 301 / features 718 / guards 10 / golden 1，全绿；
全量 18309-11137-415（97.78%，护栏 0/0/3，墙钟 81.3s / 80.5s），
逐 test ID 无回退、7 条改善，基线已刷新。

B9-TypedArray（2026-12-13）：定向 57 条失败按根因聚为 6 组并逐组修：
① 无参 `indexOf/lastIndexOf/includes` 的 `dispatch_args[1]` 越界 panic（3 条，
   AGENTS §5.1 崩溃优先）；② getter name 用内部常量 `__ta_*__`，改为
   规范名 `get buffer` / `get length` 等（5 条）；③ 回调族（map/filter/
   forEach/some/every/find/findIndex/reduce/reduceRight）错误地用了元素快照，
   TypedArray 规范要求回调写入后实时读新值，改为逐次 `ta_element_now`（9 条）；
   ④ `TypedArraySpeciesCreate` 补 ValidateTypedArray、非 Object 的
   `constructor` 抛 TypeError、结果视图长度不足抛 TypeError（7 条）。
三级全绿；全量 18333-11137-391（97.91%，护栏 0/0/3，墙钟 83.6s / 82.7s），
逐 test ID 无回退、24 条改善，TypedArray 套件 617→641，基线已刷新。
剩余 33 条集中在大缓冲区 detached 检查顺序、参数 ToInteger 可观察性、
from/set/sort 边界，以及 yield*/Proxy/Promise/Symbol/class 子项。

B9-Proxy（2026-12-13）：定向 25 条按 trap 聚类；本批补两条不变量：
defineProperty 的 settingConfigFalse（可配置属性不能谎报改成不可配置），
getOwnPropertyDescriptor 的不可扩展 target 不能报告新属性。第一次把
settingConfigFalse 按 trap **前**状态检查，导致 Object.freeze/seal 经
转发 handler 合法改属性时误报 3 条回退，按逐 test ID 定位后改为 trap
**后**复查（trap 真改了就不违规）。全量 18336-11137-388（97.93%，
护栏 0/0/3，墙钟 83.0s / 82.2s），无回退、3 条改善，Proxy 234→237，
基线已刷新。B9 累计 34 条改善。

B9-TypedArray-2（2026-12-13）：又修两处根因：① SpeciesConstructor 对
`constructor: null` 错误地落到默认构造器（ES 9.4.2.3 只有 `undefined`
才这样），4 条改善；② `map` 的 SpeciesCreate 必须在回调之前（getter 抛错
时回调一次都不能跑）。中途把 `filter` 也提前，导致 5 条回退 —— filter
的规范顺序相反（先筛选再按保留个数创建），恢复后消除。
全量 18341-11137-383（97.95%，护栏 0/0/3，墙钟 82.9s / 82.4s），
无回退、5 条改善，TypedArray 641→646，基线已刷新。B9 累计 39 条改善。

B9-TypedArray-3（2026-12-13）：`relative_index` 的 NaN 不再当参数缺省
（ToIntegerOrInfinity(NaN)=0），`undefined` 才视为省略；宿主层
`to_integer_or_infinity_arg` 保持通用语义（`lastIndexOf(x, undefined)`
的 fromIndex 必须是 0），只在 subarray/slice 的调用点过滤 undefined。
中途全局改宿主层造成 1 条 lastIndexOf 回退，按逐 test ID 定位后局部化。
全量 18345-11137-379（97.98%，护栏 0/0/3，墙钟 82.3s / 82.0s），
无回退、4 条改善，TypedArray 646→650，基线已刷新。B9 累计 43 条改善。

B9-Symbol（2026-12-13）：`CallMethod` 的 Symbol 键分支原来只对
`Value::Object` 查方法，原语接收者（`Symbol.toPrimitive[Symbol.toPrimitive]()`）
直接给 undefined → "not a function"。改为对 Symbol/string/number/bool
原语走 `get_member` 原型链查找，`this` 仍传原语。另两条 @@toPrimitive 被
改 null 的 OrdinaryToPrimitive 用例未解（需按 ES 7.1.1 区分 hint 的
Symbol 处理），尝试的跳过逻辑无效已回退。全量 18346-11137-378
（97.98%，护栏 0/0/3，墙钟 86.0s / 83.6s），无回退、1 条改善，
Symbol 57→58，基线已刷新。B9 累计 44 条改善。

B9-Math（2026-12-13）：`Math.max/min/hypot` 先把**所有**参数 ToNumber，
保证 `NaN`/`Infinity` 短路前能观察到后续 `valueOf` 副作用或抛错；
`Math.round` 改用 `x - floor(x)` 比较 0.5，避免 `x + 0.5` 把
`0.5 - Number.EPSILON / 4` 舍入成 1，同时用 `|x| >= 2^52` 早退保持大整数
（含 test262 的大奇数检查）不变。全量 18350-11137-374（98.00%，
护栏 0/0/3，墙钟 83.1s / 82.6s），无回退、4 条改善，Math 308→312，
基线已刷新。B9 累计 48 条改善。

B9-yield*（2026-12-13，正常迭代根因）：`MakeIter` 包装对象的 `next()`
会把它拆成归一化的 `{value,done}`，因此 `yield*` 既不能原样报告 inner
result，也会提前读 `value`。新增 `delegate_next`/`YieldDelegate` 两条指令，
让委派直接调用 JS 迭代器的 `next(sent)` 并把结果对象原样 `yield`；`done`
分支才读 `value`，正常耗尽不再额外 `IteratorClose`。全量
18353-11137-371（98.02%，护栏 0/0/3，墙钟 101.8s / 85.9s），无回退、
3 条改善，yield 42→45，基线已刷新。B9 累计 51 条改善。

B9-yield*-throw（2026-12-13）：把 `generator_abrupt` 的 throw 分支改成
ES 14.4.14 step 5.b 的单一协议路径：无 `throw` 方法时先对 `MakeIter`
包装对象做 `IteratorClose` 再抛协议 TypeError；协议内的取值/调用异常
交回函数体；`done:false` 原样重 yield inner result，`done:true` 则把
`value` 写入 `YieldDelegate.result` 并跳到显式编码的出口块。指令表补了
arity-4 支持，`sent` 与 `result` 不再共用 SSA 槽。全量
18366-11137-358（98.09%，护栏 0/0/3，墙钟 83.1s / 82.1s），无回退、
13 条改善，yield 45→58，基线已刷新。B9 累计 64 条改善。

B9-yield*-return（2026-12-13）：`generator_abrupt` 的 return 分支改为
ES 14.4.14 step 5.c 的显式协议：逐层调用 delegate 的 `return`，结果必须是
对象；`done:false` 原样重 yield 且不读 `value`，保留委派状态；`done:true`
才读 `value` 并以 return 完成重入函数出口，让 `finally` 运行而 `catch`
不介入。yield 套件 61/0/2 全绿。全量 18369-11137-355（98.10%，护栏
0/0/3，墙钟 83.7s / 82.1s），无回退、3 条改善，yield 58→61，基线已刷新。
B9 累计 67 条改善。

B9-Promise（2026-12-13）：Promise Resolve Function 不再用 `IsPromise`
内部槽跳过 `Get(resolution,"then")`，覆盖 `then` 的 promise 也经
`PromiseResolveThenableJob` 同化，并在入队时捕获 `then`；同时给 Promise
增加显式 `AlreadyResolved`，让 resolve/reject 在入口锁定，而 thenable job
使用新的一对 resolving functions 绕过原锁。中途把锁直接用于 job 曾回退
29 条，按 test ID 定位后分离入口修复。全量 18377-11137-347（98.15%，
护栏 0/0/3，墙钟 83.2s / 81.4s），无回退、8 条改善，Promise 357→365，
基线已刷新。B9 累计 75 条改善。

B9-Promise-errors（2026-12-13）：`Promise.all` 完成时 capability 的
`resolve` 抛错改为 `IfAbruptRejectPromise`——转交同一 capability 的
`reject`，不再向上逃逸；`Reflect.construct(Promise, …, newTarget)` 改为通过
`[[Get]]` 读取 `newTarget.prototype`，让抛错的 getter 同步可见。全量
18380-11137-344（98.16%，护栏 0/0/3，墙钟 84.7s / 83.0s），无回退、
3 条改善，Promise 365→368，基线已刷新。B9 累计 78 条改善。

B9-Promise-aggregate（2026-12-13）：`Promise.all` / `allSettled` / `any`
的逐元素 resolve 函数补上 ES 25.4.4.1.2 的 `[[AlreadyCalled]]`（按元素
索引记录），重复调用不再篡改 `remainingElementsCount`；`race` 明确不设
闸门，因为其 capability resolve 允许被调用多次。全量
18382-11137-342（98.17%，护栏 0/0/3，墙钟 83.9s / 84.6s），无回退、
2 条改善，Promise 368→370，基线已刷新。B9 累计 80 条改善。

B9-Promise-final（2026-12-13）：`PromiseResolveThenableJob` 的
resolve/reject 改为携带一对独立的 `AlreadyResolved` 记录；`then` 抛错时
经同一对函数 reject，若已先调用 resolve 则忽略。`race` 结算后保留聚合
与 capability，允许后续元素处理器继续调用 capability（重复结算由 promise
自身的锁定吸收）。Promise 套件 373/0/304 全绿。全量
18385-11137-339（98.19%，护栏 0/0/3，墙钟 83.2s / 82.1s），无回退、
3 条改善，Promise 370→373，基线已刷新。B9 累计 83 条改善。

B9-Symbol-final（2026-12-13）：把 Symbol 套件剩余 7 条按根因拆成五批提交：
① `RegExp[Symbol.species]` 补回与 Array/Map/Set/Promise 同构的取值器（2 条）；
② `Symbol(description)` / `Symbol.for` 的 ToString 改走 `RuntimeOps::to_string`，
`format_number` 旧通道随之删除（2 条）；
③ `new Date(obj)` 单参数先做 `ToPrimitive(default)`，Date 对象仍复制
`[[DateValue]]`（1 条）；
④ `Instr::ToNumber` 与关系比较收口到 ToNumeric 的 Symbol 拒绝，并补上
`Value::abstract_eq` 漏掉的 `Symbol == Symbol` 分支（3 条，含 equals 2 条）；
⑤ 用独立的 `NativeConstruct::Symbol` 表达“有 [[Construct]] 但构造时抛错”
（1 条）。Symbol 套件 65/0/33 全绿。全量
18394-11137-330（98.24%，护栏 0/0/3，墙钟 92.4s / 85.0s），无回退、9 条改善，
Symbol 58→65、equals 33→35，基线已刷新。B9 累计 92 条改善。

B9-IteratorClose-empty（2026-12-13）：聚合后 `for-of` 38 条与 `assignment`
29 条中，`nrml-close` 族已全过，失败集中在 `empty` / `rtrn` / `thrw` 三族。
先修最小且独立的一族：空数组模式 `[] = value` 没有 `IterateNext`，
`last_has_next` 为 `None` 导致两条 lowering 路径都不发 `IteratorClose`；
现在按 ES 8.5.1 / 13.14.2 无条件关闭。定向 67→61，全量
18400-11137-324（98.27%，护栏 0/0/3，墙钟 85.2s / 91.0s），无回退、
6 条改善，for-of 614→617、assignment 340→343，基线已刷新。B9 累计 98 条改善。
剩余 `rtrn`/`thrw` 40 条骤然退出解构时的关闭，需要独立的 abrupt cleanup 改造。

B9-IteratorClose-runtime（2026-12-13）：放弃“编译期合成 try/finally”（曾造成
46 条回退），改为运行时登记：复用 `iter_close` 的 mode 立即数增加 dstr
open/close，把数组解构迭代器登记在 `Frame.dstr_iterators`；正常路径在调用
`iterator.return()` 之前撤销登记，generator return/throw 注入完成与 `Ret`
出口再从内到外关闭。return 完成用 normal close 语义（`return()` 抛错和返回值
校验仍可见），throw 完成用 `over_abrupt` 保留原错误。定向 61→51，全量
18410-11137-314（98.32%，护栏 0/0/3，墙钟 92.2s / 117.6s），无回退、
10 条改善，for-of 617→622、assignment 343→348，基线已刷新。B9 累计 108 条
改善。剩余 `thrw` 与 `rest` 变体继续沿同一模型收口。

B9-IteratorClose-eval-order（2026-12-13）：`thrw` 用例的失败点首先不是关闭，
而是求值顺序：赋值解构的成员目标在 `IterateNext` 之后才求值 object / computed
key，导致目标求值的 throw 多走一步迭代器（用例期望 `nextCount === 0`）。
现在把 Static/ComputedMember（含默认值包装）的引用求值提前到步之前，写入仍在
取值之后，标识符与嵌套模式保持原路径。定向 51→49，全量
18412-11137-312（98.33%，护栏 0/0/3，墙钟 97.4s / 100.1s），无回退、
2 条改善，for-of 622→623、assignment 348→349，基线已刷新。B9 累计 110 条
改善。剩余 `thrw` 用例现在只剩“异常逃逸时关闭”，可与 `iterator.next()`
抛错豁免一起收口。

B9-IteratorClose-throw（2026-12-13）：异常关闭的两类豁免改用“提前撤销登记”
表达，不再需要跨帧来源标记：调用 `iterator.next()` 前先摘下当前解构迭代器，
只有成功返回才放回（`IteratorStep` 自身抛错不关闭）；rest 目标的 PutValue
之前也撤销登记（赋值抛错不关闭）。其余 throw 在 `handle_throw` 入口以
`over_abrupt` 关闭当前帧仍登记的迭代器，外层 `try` 是否捕获都不影响，
原异常不会被 `return()` 替换。定向 49→48，全量
18413-11137-311（98.34%，护栏 0/0/3，墙钟 115.7s / 100.3s），无回退、
1 条改善，assignment 349→350，基线已刷新。B9 累计 111 条改善。

B9-String/RegExp/iterator（2026-12-14）：围绕 `String.prototype` 与迭代器的基础设施做了一轮纠偏，
面向共享根因而不是逐用例补丁：
① `String.prototype` 改为真正的 `PrimitiveWrapper("")`（与 Boolean/Number.prototype 一致），
不再给内建原型伪造 `class_name`，`String.prototype == ""`、`delete toString` 后的
`[object String]` 都由内部槽自然得出；
② `codePointAt` 改走 WTF-8 码元（孤立代理返回码元值）、`fromCodePoint` 要求整数否则
RangeError、`lastIndexOf` 的 NaN position 取 +∞；
③ `startsWith/includes/endsWith` 的 `IsRegExp` 在 VM 层按 `Get(@@match)` 实现（getter
异常可传播）；新增 `to_string_wtf8` 作为 VM 可见的 ToString 入口；
④ RegExp 反向引用经 `fancy-regex` 支持，`CompiledRegex` 收口两引擎的 Match/Captures/
迭代器 API 并把编译结果装箱（Object 尺寸预算内，允许 `Box` 的构造器由 `Object::RegExp`
持有）；补 ES2015 十进制/八进制转义的 Early Error（先统计捕获组数再校验）；
⑤ 迭代器工厂按身份拆分：`ArrayIteratorFactory`、`StringIteratorFactory`、`IteratorIdentity`
三个 `SpecialOp`，不再靠内部名字判断；String 迭代器先 `ToString(receiver)`，原生迭代器的
`@@iterator()` 返回自身；`arguments` 对象的 `[[Prototype]]` 改为 Object.prototype 并带自有
`@@iterator = Array.prototype.values`（`for-of arguments` 仍可迭代、`ToString` 为
`[object Arguments]`）；
⑥ 回归补丁：`new String(Symbol())` 抛 TypeError；`b7_regexp` 特性测试改为后向引用；
字节码 golden 的 `destructuring.dump` 补上 B9 无条件 `iter_close` 的新输出。
三级 lib 307 / features 719（1 ignored）/ guards 10 / golden 1，全绿；全量
18431-11137-293（98.44%，护栏 0/0/3，墙钟 87.0s），逐 test ID 无回退、+18 改善；
String 1009→1023、arguments-object 91→93、Object 3231→3232、
property-accessors 18→19；基线已刷新。剩余 String 失败 10 条：localeCompare（需规范化
等价比较）、normalize×3（需 Unicode 归一化表）、padStart/padEnd×2（VM 转换顺序）、
replace×2 与 search×1（VM 可重入 ToString）、split×1（@@split 的 sticky 语义）。

B9-String-protocol（2026-12-14）：按可观察顺序与 WTF-8 保真收口 String 协议入口。
① `match`/`search` 先把 `this` 经 VM 的 `ToString` 转成原语 `S` 再交给
`RegExp.prototype[@@match/@@search]`；`replace`/`replaceAll` 的字符串路径按
`ToString(this) → ToString(searchValue) → (非函数时) ToString(replaceValue) → 查找`
执行，非函数替换值不再等到命中循环里才转换（2 条求值顺序用例转通过）；所有转换
都走可重入 ToString，Symbol 抛 TypeError，新增 `Value::string_from_wtf8`、
`Wtf8Buf::push_wtf8` / `find_units` 与 `split_wtf8`，把 padStart/padEnd、charAt、
concat、repeat、trim、includes/indexOf/lastIndexOf 等从 lossy UTF-8 拉回码元语义
（孤立代理不再丢）。② `RegExp.prototype[@@split]` 改为只接受 `start < size` 的
匹配，`"x".split(/$/)` 不再多切一个空串；翻译层补 JS 空字符类 `[]`/`[^]`、非 unicode
模式 Annex B IdentityEscape（`\k<x>`/`\X`/截断 `\x`、`\u`），unicode 模式仍报早期错误；
新增 `tests/features/b9_string_protocol.rs`（4 组断言）。
三级 lib 308 / features 723（1 ignored）/ guards 10，全绿；全量
18438-11137-286（98.47%，护栏 0/0/3，墙钟 85.4s），逐 test ID 无回退、+7 改善；
String 1023→1029、literals/regexp 59→60；基线已刷新。String 剩余 4 条均为
Unicode 归一化/规范化等价比较（normalize×3、localeCompare×1），待引入 Unicode 表。

B9-Coverage（2026-12-14）：把 B0/B7/B9 期间复核已达入册门槛（定向 ≥50%、护栏 0）
的 41 个 ES5/ES2015 套件从 Deferred 转为 Include，进分母：22 个 `language/**`
（asi/comments/directive-prologue/future-reserved-words/global-code/
identifier-resolution/keywords/line-terminators/punctuators/reserved-words/
source-text/statementList/white-space、expressions/{array,assignmenttargettype,
compound-assignment,concatenation,member-expression,relational,super}、statements/
{debugger,labeled}）与 19 个 `built-ins/**`（ArrayBuffer/ArrayIteratorPrototype/
DataView/Date/GeneratorPrototype/Infinity/NaN/RegExp/TypedArrayConstructors/
decodeURI/decodeURIComponent/encodeURI/encodeURIComponent/global/isFinite/isNaN/
parseFloat/parseInt/undefined）。`built-ins/Uint8Array` 的 pinned 用例只有 ES2025
fromBase64/fromHex，改记 Exclude；剩余 Deferred 5 个（GeneratorFunction、
MapIteratorPrototype、SetIteratorPrototype、StringIteratorPrototype、ThrowTypeError）。
全量 21313-13438-1088（95.14%，新增 5978 条用例，其中 2875 通过；护栏 0/0/3，
墙钟 168.2s），逐套件无回退、无失败数增加；基线快照与 README/PROJECT/phase2 已刷新。

B9-Coercion/Reference（2026-12-15）：三组共享转换与引用求值根因一次收口。
① 全局函数：`encodeURI`/`decodeURI` 按 ES2015 `Encode`/`Decode` 逐码元实现
（reserved 集合保留原转义拼写、UTF-8 校验、孤立代理 encode 抛 URIError / decode
原样保留、四个 URI 函数 length=1），`parseInt` 的 radix 改为 ToInt32（`NaN`/
`Infinity`/`4294967298` 正确），`parseFloat` 只接受 `Infinity` 精确拼写与十进制前缀，
空白统一走 `vm::convert::is_js_whitespace`；参数转换全部经 `RuntimeOps`，URI 热点
走 valid-UTF8 快路径并保留 WTF-8。② runner 的 negative Test262Error 识别补上
`constructor.name` 回退（line-terminators 7 条）。③ 赋值引用求值：复合赋值的
`GetValue(lref)`（RequireObjectCoercible + ToPropertyKey）放到 RHS 之前，简单赋值仍按
规范把两处转换推迟到 PutValue；新增 `ToPropertyKey` 指令取代指向
`Object.__toPropertyKey__` / `Object.__requireObjectCoercible__` 的隐藏 native 调用，
同时移除这两个非标准 helper 属性与对应 `VmSlot`（计算键不再依赖可被用户篡改的全局
对象，也解释了 Object/prop-desc 与两条 class 用例的顺带改善）。新增
`b9_global_functions.rs` / `b9_assignment_reference.rs`（共 9 组断言）。
三级 lib 308 / features 730（1 ignored）/ guards 10 / golden 1，全绿；全量
21385-13438-1016（95.46%，护栏 0/0/3，逐套件与逐 test ID 无回退、+72），
decodeURI/decodeURIComponent/encodeURI/encodeURIComponent/parseInt/parseFloat/
line-terminators/compound-assignment 等 11 个套件改善；基线已刷新。
（本轮全量墙钟 669.9s 与同时段本地 cargo 测试并行，属环境离群；快照只记录结果。）

B9-Intrinsics（2026-12-15）：把迭代器/生成器的方法从每个实例的自有虚拟属性搬到
每 realm 一份的内部原型上。新增 `%IteratorPrototype%`（含共享 `@@iterator` identity）、
`%Array/String/Map/SetIteratorPrototype%`（`next` 带 brand check，`@@toStringTag`
与描述符齐全）、`%GeneratorFunction%` / `%GeneratorFunction.prototype%` /
`%Generator.prototype%`（`next/return/throw` length=1、`constructor` 与 tag 属性描述符
按规范），生成器函数实例的 [[Prototype]] 指向 `%GeneratorFunction.prototype%`，生成器
实例的原型在参数 prologue 之后按 `GetPrototypeFromConstructor` 取值（`g.prototype=null`
回退到 `%Generator.prototype%`）。`NativeIteratorObject` 与 `GeneratorObject` 改为
持有 `OrdinaryObject` 属性存储（可扩展、可定义自有属性），删除 per-iterator/per-generator
方法对象、registry id 与 `iterator_registry`；迭代器耗尽后永久 done（ES 23.1.5.2.1
清空 [[IteratedObject]]）、TypedArray 迭代器改为惰性 ArrayLike 并在 detached 时抛
TypeError；`String.prototype` 迭代器与 `Array.from` 等共享同一套原型链。
字符串 `+` 拼接改走 `Wtf8Buf` 码元拼接（孤立代理不再被 lossy 成 U+FFFD）。
新增 `tests/features/b9_iterator_prototypes.rs`（4 组断言）。
入册 `built-ins/{GeneratorFunction,MapIteratorPrototype,SetIteratorPrototype,
StringIteratorPrototype}`（四个套件定向 100%，仅剩 `ThrowTypeError` Deferred）。
三级 lib 308 / features 734（1 ignored）/ guards 10 / golden 1，全绿；全量
21457-13452-982（95.62%，护栏 0/0/3，逐套件与逐 test ID 无回退、+72），
Array 2588→2591、ArrayIteratorPrototype 11→19、GeneratorPrototype 43→60、
statements/expressions generators 各 +3；基线已刷新。

B9-ThrowTypeError（2026-12-15）：把 `%ThrowTypeError%` 从"每次 pending generator
软返回都 new 一个匿名函数"改为**每个 realm 一份**的内建内建函数对象（长度 0、`name`
为空串、`{W:false,E:false,C:false}` 且 [[Extensible]]=false），`Function.prototype`
的 `caller` / `arguments` 访问器与严格代码 `arguments.callee` 共用它；`Realm` 增
加 `intrinsics` 表存放。顺带修掉两个真实根因：脚本顶层 directive 的提升函数在
 `self.strict` 赋值**之前**就被 lowering（P2 §2.1 的逐函数严格性因此漏掉了整个
 推导类），以及 `arguments.callee` 访问器只在 strict 帧安装。入册
`built-ins/ThrowTypeError`（目标 13/0/0）。
三级 lib 308 / features 734（1 ignored）/ guards 10 / golden 1，全绿；全量
21478-13453-974（95.66%，护栏 0/0/3，逐套件与逐 test ID 无回退、+8），
arguments-object 93→100、statements/class 1199→1200；基线已刷新。

B9-Date（2026-12-15）：把 `Date` 的全族算法重写为**按规范分层**的实现，收口
转换可观察性与极值语义。核心是把 `MakeDay`/`MakeTime`/`MakeDate`/`TimeClip`
做成纯浮点管线（`vm::exotic::date::time_from_numbers`）：分量统一为
`Option<f64>`（None = 未提供，与"提供了 NaN"严格区分 —— `Date.UTC(1970)` 的
month 缺省为一月而 `Date.UTC(1970, NaN)` 是 NaN）、日历用整数
`days_from_civil`/`civil_from_days` 自算（chrono 年域 ±262143 装不下 ES 的
275760-09-13 = 8.64e15）、`MakeDate` 按规范分组做 float 算术（`fp-evaluation-order`
用 2.1e11 天 + −2^64 ms 的灾难性抵消钉求值顺序）、最后 `TimeClip` 收口
（|t| > 8.64e15 → NaN；-0 归 +0）。`parts` 同步改纯整数（旧版走 chrono，
极端年份静默回退 1970）。setter/static 全部改走 VM 驱动的
`NativeEntry::VmDate(DateOp)`：接收者校验先于实参转换、[[DateValue]] 先读后
转换（`date-value-read-before-tonumber` 族）、每实参恰好一次可重入 ToNumber
（`arg-to-number` / `arg-coercion-order` 族）、缺首实参 = NaN、其余缺省保留
当前分量、越界分量按规范进位（`setDate(0)` / `setMonth(12)` / `setHours(25)`）；
`setTime` 补 `TimeClip`。修复 `getTime`/`valueOf` 只返回毫秒分量的老 bug
（分量表 index 8 语义），`Date.length` = 7、`Date.parse` = 1、`Date.UTC` = 7，
构造器多参在 VM 侧逐分量 ToNumber。补 `Date.prototype[Symbol.toPrimitive]`
（hint "default" ≡ "string"，描述符 {W:false,E:false,C:true}）。新增
`tests/features/b9_date.rs`（7 组断言）钉住以上全部语义。
三级 lib 308 / features 741（1 ignored）/ guards 10 / golden 1，全绿；全量
21644-13453-808（96.40%，护栏 0/0/3，逐套件与逐 test ID 无回退、+34 对比
上一轮基线）——本批累计 Date 380→546（+166），UTC/TimeClip/Symbol.toPrimitive/
coercion-order/read-before-tonumber/getTime 各族全绿；基线已刷新。
Date 剩余 37 条：parse 的年份 0 / −000001 与时间值上限（`parse_date_string`
需按 21.4.1.15 全量重写）、setFullYear 对 invalid date 的分量写入语义、
toJSON 的品牌检查顺序、toDateString 负年份四位补零 —— 下一批按根因拆分。

B9-DataView（2026-12-15）：把 `DataView.prototype.get*/set*` 从"内建层纯算子"
改成 **VM 驱动的 `NativeEntry::VmDataView(DataViewOp)`**，因为它们的
byteOffset / value 转换全部可观察：ES 24.2.1.1/2 的步骤序是
brand → `ToNumber(byteOffset)`（用户代码，Symbol 抛 TypeError）→ `ToIndex`
（负数 / ±∞ → RangeError）→（set：`ToNumber(value)`）→ detached → TypeError
→ 越界 → RangeError → 读写。修掉三个真根因：① littleEndian 取错了实参下标
（get 是索引 1、set 是索引 2），导致**所有大端读取都被读成小端**
（`getInt16(0, false)` 期望 32767 得到 -129）；② `read` 把大端字节反转后
又交给 `from_le_bytes`，等于把大端又读成小端（现在大端走 `from_be_bytes`）；
③ 构造器的原型查找用 `property_get` 读自有属性描述符，**不执行 accessor**，
所以 `GetPrototypeFromConstructor` 里会 detach buffer 的 getter 被跳过 ——
新增 `prototype_from_constructor_get` 走 `[[Get]]`。构造器顺序也按规范重排
（ToNumber(byteOffset) → detached → 取原型 → 再查 detached → 越界），
`byteOffset-validated-against-initial-buffer-length` 要求越界检查先于取原型。
另：`DataView.length` = 1、`DataView.prototype[Symbol.toStringTag] = "DataView"`、
`buffer` getter 在 detached 后仍返回 buffer（ES 24.2.4.1 无 detached 检查）。
ES2020 的 `getBigUint64` / `setBigUint64` 不在 ES2015 承诺面（BigInt 不实现），
而 pinned test262 的这两条用例**没有**打 BigInt 特征标签（只有
Reflect.construct / DataView / arrow-function / ArrayBuffer），特征门控拦不住，
故按源码模式在 runner 的 `UNSUPPORTED_PATTERNS` 里排除。
新增 `tests/features/b9_dataview.rs`（9 组断言）+ `helpers::eval_js_test262`
（带 Test262Host 的入口，detach 探针需要 `$262.detachArrayBuffer`）。
三级 lib 308 / features 750（1 ignored）/ guards 10 / golden 1，全绿；全量
21752-13455-698（96.89%，护栏 0/0/3，逐套件与逐 test ID 无回退、+108），
DataView 267→375（**375/375 = 100%**）；基线已刷新。

B9-TypedArray（2026-12-16 ~ 12-17）：把 TypedArray 的**构造器**与
**`[[DefineOwnProperty]]`** 两条路径都改成"规范步骤序 + VM 驱动转换"。
构造器（ES 23.2.5.1）拆成四条规范路径，全部由 VM 侧按顺序执行：
`new TA(buffer, byteOffset, length)`（byteOffset / length 走 VM 侧 `ToIndex`，
detached 检查在取原型前后各一次——取 `newTarget.prototype` 会跑用户代码，
可能 detach）、`new TA(length)`（ToIndex + 尺寸上限）、`new TA(arrayLike)`
（`Get(length)` → ToLength → 逐元素 `Get` + `ToNumber`，accessor 会执行）、
`new TA(iterable)`（`GetIterator` + 逐元素 `ToNumber`）。内建层只保留**纯
构建**函数（`typedarray_view` / `typedarray_from_numbers` /
`typedarray_source_elements`），转换一律不进内建层（内建层没有 module，
做不了可重入 ToNumber）。修掉三个真根因：① littleEndian 取错了实参下标
（get 是索引 1、set 是索引 2）——那是 DataView 批；② `@@iterator` 存在但
**不可调用**要 TypeError，而"没有 @@iterator"（含 `null`）要走 array-like
路径——之前把两者混为一谈，`iterator-is-null-as-array-like` 因此回退；
③ `new TA()`（无参）曾落到兜底分支抛 TypeError。
`[[DefineOwnProperty]]`（ES 9.4.5.3）按整数索引 exotic 对象的规则重写：
架构上把"描述符**字段存在性**"提升为一等信息 —— 新增
`PartialPropertyDescriptor`（`Option` 字段 = 存在性）与
`PropertyKey::canonical_numeric_index`（`CanonicalNumericIndexString`），
对象层用 `JSObject::define_integer_indexed` 自己实现数值索引规则（缺省
字段 = 保持元素当前属性、accessor 描述符一律拒绝、显式 false 的属性拒绝、
越界 / 非整数 / `-0` 一律拒绝），而**值的 `ToNumber` 留在 VM 侧**
（`VM::define_integer_indexed_property`）——它是可观察操作（用户的
`valueOf` 会跑、`Symbol` 要抛 TypeError），内建层做不了。普通对象仍走
`apply_property_descriptor`（"缺失 = 不修改"），两条路径各司其职。
顺带修掉 `Reflect.set` 写不进 TypedArray 元素的老 bug（`CreateDataProperty`
走完整描述符路径，漏了整数索引规则）。
另：字符串 `+` 拼接改字节级快路径（`Wtf8Buf::append_wtf8`，省掉一次完整
clone + 逐码元重拷贝），并按 WTF-8 的字节形态判断代理边界（**完整**代理对
是四字节 UTF-8，**孤立**代理才是三字节 —— 用 `units()` 判断会漏）。
新增 `tests/features/b9_typedarray.rs`（7 组）、`b9_typedarray_define.rs`
（8 组）、`b9_string_concat.rs`（4 组）断言。
三级 lib 308 / features 769（1 ignored）/ guards 10 / golden 1，全绿；全量
21794-13455-656（97.08%，护栏 0/0/3，逐套件与逐 test ID 无回退、+8 对比
上一轮基线）——TypedArrayConstructors 234→277（+43），TypedArray 650 无回退；
基线已刷新。
TypedArrayConstructors 剩余 32 条：`from` / `of` 的 `@@species` 语义、
`Set` 族对 Proxy / 原型链的处理、`Get` 族对非规范数值键的 OrdinaryGet、
ES2024 语义的 `key-is-not-canonical-index`（与 ES2016 的
`CanonicalNumericIndexString` 互斥，按承诺面取 ES2016）——下一批按根因拆分。

B9-TypedArray-整数索引（2026-12-17）：把整数索引 exotic 对象（TypedArray）的
四个内部方法按 **ES2016** 的规范补齐，并把"数值索引"这个概念放回它该在的
地方。核心是一次**边界纠正**：`CanonicalNumericIndexString` 只在**整数索引
exotic 对象的算法**里有意义 —— 普通对象上 `"0.3"` 就是普通字符串键。所以数值
索引的判定**不能进键的类型**（试过 `PropertyKey::NumericIndex` 变体，结果
`JSON/stringify/replacer-array-number` 与 `Reflect/ownKeys/…-large-index` 两条
回退：普通对象的键语义与创建顺序都被改了），最终落在**调用点**：
`PropertyKey::canonical_numeric_index(&heap)`，只有 VM 侧（那里有堆）用它。
四个内部方法各归其位：`[[Get]]` / `[[HasProperty]]` / `[[Set]]` 对数值索引键
**不查原型链**（原型上的 getter / setter 因此不可达 —— 规范步骤 i/ii/iii），
`[[GetOwnProperty]]` 只把**有效整数索引**当自有属性（它是"自有属性"语义，
与 `[[Get]]` 的 exotic 语义是两条不同的路，分属对象层与 VM 层）。
`[[Set]]` 按 ES 9.4.5.4 三步：receiver 是自己 → 写元素；索引无效 → 答 true；
否则 → 在 receiver 上按 `OrdinarySetWithOwnDescriptor` 定义属性，**失败只答
false**（`CreateDataProperty` 不抛 —— 只有 `Object.defineProperty` 才把 false
变成 TypeError），普通赋值在 strict mode 下由调用方把它变成 TypeError。
`[[DefineOwnProperty]]`（ES 9.4.5.3）保留上一批的"描述符字段存在性"设计：
`PartialPropertyDescriptor` + `JSObject::define_integer_indexed`，值的
`ToNumber` 留在 VM 侧（可观察）。`TypedArray.from` / `of` 按 ES 22.2.2.1/2
补 `@@species`（实例由它决定）、结果校验（必须是长度足够的 TypedArray）、
元素的 `ToNumber` 与 `length` 的 `ToLength`（可观察）。
pinned test262 的 `key-is-not-canonical-index*` 四条测的是 **ES2024** 的
"整数索引 exotic 对象"语义（把 `"1.0"` 从数值索引里拿掉），与 ES2016 的
`CanonicalNumericIndexString` **互斥**，且没有版本 feature 标签，特征门控
拦不住 —— 按 §5c（范围由版本决定）用源码标记 `"1000000000000000000000"`
排除（该标记只出现在这批用例里）。
新增 `tests/features/b9_typedarray_from.rs`（9 组）、`b9_numeric_index.rs`
（7 组）断言。
三级 lib 308 / features 785（1 ignored）/ guards 10 / golden 1，全绿；全量
21813-13459-633（97.18%，护栏 0/0/3，逐套件与逐 test ID 无回退、+10 对比
上一轮基线）——TypedArrayConstructors 234→295（+61，94.4%），TypedArray 652
无回退；基线已刷新。

B9-RegExp（2026-12-18）：按根因把 RegExp 的 273 条失败（RegExp 258 +
literals/regexp 15）收成一组架构改造，而不是继续补单条算法。① 对象模型：
`RegExpObject` 只保存 source / flags / matcher，flags 改为封闭位集；`lastIndex`
是实例上唯一的 ordinary own data property，source / flags / 各布尔 flag 回到
prototype accessor；顺带修掉 `OrdinaryObject` dictionary `property_set` 更新值
时把 enumerable / configurable 属性重置成默认值的通用缺陷。② 协议层：新增
`vm/exotic/regexp/protocol.rs`，用穷举 `RegExpOp` 统一构造、`exec` / `test`、
`@@match` / `@@search` / `@@split` / `@@replace` 以及 String 原型的委派顺序；
`GetMethod` 的 null 语义、regexp-like 构造、species、lastIndex 推进、函数式
replacer、捕获组和替换模板都按规范步骤实现，旧的名字/形状分派与近似字符串
路径删除。③ 语法层：`regex_translate` 先做 ES2015 Pattern 校验再翻译到
regex / fancy-regex，补齐控制字符、lookahead、量词、Unicode restricted syntax、
Annex B identity / octal / class 规则；ES2024 `v` flag 生成用例与依赖宿主
`print` 的旧用例按版本排除。三级 lib 310 / features 792（1 ignored）/ guards 10 /
golden 1 全绿；全量 22068-13472-365（98.37%，护栏 0/0/3，墙钟 140.2s），
逐套件与逐 test ID 无回退；RegExp 537→772、literals/regexp 60→73，另有
Object +1 / Proxy +3 / class +1；基线已刷新。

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
