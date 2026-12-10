# 架构改造纠偏与解环施工单（2026-12-10）

> 适用对象：继续执行 [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md) 的自动化代理。
> 本文**不改变目标架构**，只纠正执行方式、补上遗漏、并给出"解环"的可执行步骤。
> 冲突处理：目标架构以主计划为准；**批次顺序、判据与验收方式以本文为准**。
> 审计基线：`develop` @ `2b36d18`（2026-12-10 实跑核对）。

---

## 0. 先读这一段

你已经卡在「需要 RuntimeOps 端口注入才能彻底解环」这句话上，并用 4a–4d 四个批次把
`vm → builtins` 的调用数从 237 降到 95。**这个方向必须立刻停止**：

- 判据错了。解环的判据是**依赖方向**，不是调用计数。现在 `vm::convert` 自己又回头调
  `crate::builtins::wrapper_prototype`（`src/vm/convert.rs:660`），而 `builtins` 又把
  `convert` 重导出（`src/builtins/mod.rs:31-34`）——环一点没断，只是绕了一圈。
- 位置错了。真正的端口不是"更多 helper"，是 **`get` / `get_method` / `call` / `construct`
  / `iterator_close` 这几个可重入操作**，加上 **VM 需要的少数内建以函数对象身份存在**。
  这两样都没有，所以你每次都在原地打转。
- 计数别再加。不要出现 4e、4f、4g。下一批按 §5 的 C1–C7 做。

同时有三件事必须一起纠正：

1. **P3 没有完成**。`Value::Function(u32)`、`func_objs` memo、双表示特判都还在（见 §1.2）。
   主计划 §4.4 第 3 条要求"一次性删除"，§9.3 要求"不存在裸函数 ID"。
2. **P1 是半成品**。Realm 只搬了原型表，global/global_env/intrinsics 没搬，且与
   `Builtins` 形成两套所有权（见 §1.2）。
3. **不要再把违规写成"关键教训"**。PLAN.md 第 2 条把"保留 memo 裸引用"总结成经验，
   这是把补丁固化。正确结论是：memo 之所以"必需"，是因为函数被编码成常量操作数；
   要修的是编码，不是 memo。

---

## 1. 审计结论（2026-12-10 实测）

### 1.1 已验证为真，不要重做

| 项 | 证据 |
|---|---|
| P0 验收链路 | `tests/test262_manifest.rs`、`scripts/compare-test262.py`、`docs/test262-baseline.jsonl`（28998 行 = 17929+10655+414）；单套件复现 `for-of 609/99/43` 与 `docs/phase2-status.tsv` 逐位一致 |
| P0 回归探针 | `tests/features/architecture_regressions.rs` 有 10 个用例，R1–R7 + 双 VM + `new.target` + `for-await` |
| P2 strict/Binding | `FnFlags.strict` 逐函数；`Module::strict` 已删；`copy_fallback` 已删；运行期按 binding id 取 cell。R2/R3 探针通过 |
| P4 数组单一模型 | `IndexedElements{slots,holes,entries,sparse}` 是唯一所有者（`src/vm/object.rs:33`），`MAX_DENSE_ELEMENTS` 已删；R5 探针通过 |
| P4 NativeSpec 基本形态 | spec 非 Option；构造走 `NativeConstruct`；`ErrorType`/`RegExpProp`/`TypedArrayProtoOp` 已穷举；`builtin_arity` 已删 |
| 三级快验 | 本轮实测：lib 275、features 679（1 ignored）、guards 7、golden 1，全绿 |

### 1.2 与文档声明不符（本文的主要依据）

| 声明 | 实际 |
|---|---|
| PLAN：P3 "已完成" | `Value::Function(u32)` 仍在 `src/vm/value.rs:44`，`PartialEq` 仍按 id 相等（`src/vm/value.rs:84`）；`func_objs` 仍在 `src/vm/mod.rs:271`，`MakeFuncObj` 每次覆盖 memo（`src/vm/exec.rs:4022`）；全仓 `Value::Function` **142 次，其中 `src/vm/` 125 次**，`exec.rs` 23 处特判 |
| PLAN：P1 "已完成" | `Realm` 只有 `HashMap<&'static str, Gc<Object>>`（`src/vm/realm.rs:20`），VM 上仍有 `Builtins` 23 个强类型字段（`src/builtins/mod.rs:335`）；`trace.rs:124/127` 两处都生根 —— 两套所有权；`to_object` 仍按 `&str` 查原型 |
| PLAN：P4-1 "RuntimeOps 唯一入口" | `src/vm/runtime_ops.rs` 全文 53 行、3 个方法；计划 §4.6 列了 12 个（ToPropertyKey/get/set/has/delete/define/iterator…） |
| PLAN：P4-3d "LegacyProto 改穷举枚举" | 枚举化了，但注册点仍 `LegacyProtoOp::from_name("hasOwnProperty").expect(...)`（`src/builtins/object.rs:966` 等），分派仍 `op.as_str()` → `match name`（`src/vm/native.rs:504/507`，`src/builtins/mod.rs:1233-1325`）。**名字仍参与行为选择** |
| PLAN：P4-4 "继续解环" | `vm::convert` 变成 44 个函数的杂物间（含 `array_constructor` / `object_constructor` / `number_to_fixed_ready` / `quote_json_string` / `global_encode_uri`）；且 `convert.rs:660` 回头调 builtins。计数降了，分层更差 |

### 1.3 release 级风险（最高优先级）

`Gc::live_slot` 用 `assert!` / `assert_eq!`（`src/vm/gc.rs:145,154`），而 release 是
`panic = "abort"`。任何一处漏根或陈旧句柄，都会把"一条用例失败"升级成"整个分片进程消失"。
这与 AGENTS §5.1（崩溃比失败严重）、§5.2（能返回 `Err` 就不 `panic`）直接冲突。

---

## 2. 三条方向纠正

### 2.1 解环 = 消除依赖方向，不是减少调用数

`vm` 与 `builtins` 的正确关系：

```text
builtins ──依赖──▶ vm（对象模型、RuntimeOps、Gc、Value）
vm ──依赖──▶ builtins        ← 除一行启动安装外必须变成 0
```

允许的唯一例外：**启动期安装**。`VM::new` 里调用一次 `builtins::install(&mut heap)`，
`vm` 不持有任何 `builtins` 的实现路径、类型或分派表。除此之外全为 0。

判据（每批都要跑，只许下降）：

```sh
grep -rn "crate::builtins" src/vm/ | wc -l            # 目标 1，当前 95
grep -rn "crate::builtins" src/vm/ | cut -d: -f1 | sort | uniq -c
```

`1` = `src/vm/mod.rs` 里那行安装；出现在其他文件即失败。

### 2.2 P3 的任务是删双表示，不是再修一次 R1

R1 的行为已经对了（`make() === make()` 为 false，我实测）。**剩下的工作是把编码删掉**：

- `src/compiler/codegen.rs:937` 把 `Value::Function(id)` 编成 Symbol 操作数；
- `src/compiler/ir/builder.rs:224`、`src/compiler/ir/instruction.rs:114,129,144` 把函数当常量；
- 运行期于是有 `Value::Function` 这个 JS 不可见、但参与 `===` 的值（`src/vm/value.rs:84`）。

正确修法只有一条：**函数引用一律先物化成对象**（函数入口用一条 `MakeFuncObj` 初始化
绑定，之后所有读取都走绑定/对象），然后 `Value::Function`、`func_objs`、
`function_object_id`、`as_object_value` 一起删除。**不要**为了省事再给 memo 打补丁。

### 2.3 文档状态必须诚实

被改坏或只做一半的项，状态写"部分完成 + 未完成项"，不要写成"完成 + 关键教训"。
弱化状态会让后续批次建立在错误前提上（例如在双表示之上做 P5 的 continuation）。

---

## 3. 卡点诊断：95 处依赖的真实构成

按"为什么 vm 要调 builtins"分类，每类的正确归宿不同 —— **这就是你一直卡住的原因：
你把它当成一个计数器，而它其实是五类不同问题**。

| 类别 | 数量（约） | 典型位置 | 正确归宿 |
|---|---|---|---|
| A. 属性键转换 `reflect::to_key` | 9 | `vm/mod.rs:1177,1192`、`exec.rs:1374`、`proxy.rs:470,476,525,689`、`native_hosts.rs:1606,3407` | `RuntimeOps::to_property_key`（C1） |
| B. 按名字调用内建方法 | 20 + 名字表 93 行 | `native.rs:504/507`、`builtins/mod.rs:1233-1325,1326+`、`vm/native_hosts.rs` 多处 | 函数指针 + `Intrinsics` 函数对象（C2/C5） |
| C. 集合族名字分派 | 19 | `vm/mod.rs:1507-1511,1537-1540,1925-1928,2018-2020` | 纯方法注册为 `NativeSpec`，删 `map_method` 的纯分支（C3） |
| D. exotic 对象内部方法 | ~20 | `typedarray_construct/arraybuffer_construct/dataview_construct`（`vm/mod.rs:6512-6594`）、`proxy_construct`、`ta_*` | 移到 `src/vm/exotic/`（纯移动，C4） |
| E. 内建算法（JSON/RegExp/String/Date） | ~15 | `json_parse`、`regexp_*`、`split_string`、`string_from_char_code`、`date_construct_value` | 纯算法移 `vm::algorithms`；可重入的经 `Intrinsics` 函数对象调用（C5） |
| F. 错误/启动 | 5 | `create_error_object`、`runtime_error_to_js_error`、`use crate::builtins::Builtins` | `Realm`（C6） |

**结论**：所谓"端口注入"不是一个 trait，是四件具体东西：

1. `RuntimeOps` 补齐 `to_property_key / get / get_method / call / construct / iterator_close`；
2. `Intrinsics`（VM 需要的少数内建以 `Gc<Object>` 句柄存在，调用走通用调用路径）；
3. exotic 内部方法归对象模型（移进 `vm/`）；
4. 注册期把实现绑定成函数指针，运行期不再认名字。

---

## 4. 判定树（每个调用点照这个走，不要凭感觉）

对 `src/vm/**.rs` 里每一处 `crate::builtins::X`：

```text
X 会不会执行用户代码（accessor / @@toPrimitive / valueOf / toString / 用户回调）？
├─ 会 ──▶ 它必须以"函数对象"身份存在：
│         · 是某个内建方法/构造器 → 从原型或 Intrinsics 取 Gc<Object>，用 RuntimeOps::call
│         · 是规范抽象操作（ToString 等） → RuntimeOps
│         禁止直接调模块函数（否则 vm 依赖 builtins）
└─ 不会
   ├─ 只依赖 Heap/Value ──▶ 移到 vm（纯移动，逻辑不改）
   ├─ 依赖 VM（帧、module、执行用户代码） ──▶ 它是 VM 操作，不是 builtin，移到 vm
   ├─ 是 exotic 对象的 internal method（[[Get]]/[[Set]]/[[Construct]]） ──▶ 移到 vm/exotic
   └─ 是"用户能看到的方法实现" ──▶ 留在 builtins，注册点绑定函数指针
```

**判定为"留在 builtins"时**：`vm` 侧只能通过 `Gc<Object>` 函数对象 + 通用调用路径接触它，
不得出现 `crate::builtins::…` 路径。

---

## 5. 施工批次

顺序：**C0 → C1 → C2 → C3 →（P3）→ C4 → C5 → C6 → C7**。
每个批次一个提交；同根因的机械步骤可以合批，但批末只跑一次全量（用户已授权合批验证）。
每批开始前重跑计数命令，记录在 PLAN.md。

### C0. 先修 release 风险（半小时，必须最先做）

1. `src/vm/gc.rs:145,154` 的 `assert!` / `assert_eq!` 改 `debug_assert!` / `debug_assert_eq!`。
2. 增加 release 下的受控路径：给需要探测句柄状态的调用者提供
   `fn try_live_slot(&self) -> Option<&Slot>`（或 `is_stale()`），返回 `None` 而不是 abort；
   弱集合、`WeakRef` 一类路径改用它可以返回 `Err`/`undefined`。
3. `Gc::ptr_eq` 改为比较**带 generation 的指针**（现在 `untag_pointer` 后比较，
   槽复用会让两个不同对象"相等"）。`Value::Object` 的 `PartialEq` 自动受益。
4. 新增护栏：`tests/guards.rs` 加一条源码断言，`src/vm/gc.rs` 的 deref 路径不得出现
   裸 `assert!(`（只允许 `debug_assert`）。

验收：三级全绿；`BIUJS_GC_STRESS=1 cargo test --release --test features` 全绿。

### C1. ToPropertyKey 单一入口

现状：`src/builtins/reflect.rs::to_key(heap, value)` 只拿 `&mut Heap`，对象键直接
`to_js_string()` → 静默 `"[object Object]"`。这是 R4 同类缺陷的残留。
**注意它分两半，不要一起硬改**：vm 侧的 9 处有 `VM` 和 `Module`，可以直接迁；
`builtins/object.rs` 的 8 处签名只有 `&mut Heap`，必须等 C2 把入口改成
`NativeEntry::Vm` 才能迁 —— 提前迁只能再造一个近似版，正是当初卡住的原因。

步骤（本批只做前半）：

1. `src/vm/runtime_ops.rs` 增加：

   ```rust
   pub(crate) fn to_property_key(&mut self, value: &Value)
       -> Result<crate::vm::property::PropertyKey, RuntimeError>
   ```
   规则：Symbol → `PropertyKey::Symbol`；String → intern；其余先 `to_primitive(value, "string")`，
   再对结果做同样的 Symbol/String 分流。**禁止**对对象调 `to_js_string`。
2. 删除 `builtins::reflect::to_key`，把 §3 表 A 的 9 处改为 `RuntimeOps`。
   某条路径拿不到 `&Module` 时，把 `&Module` 沿调用链传下去（它只是 `&`）。
3. 回归用例（这些**现在就是对的**，本批只是钉住）：

   ```js
   var k = {toString(){return "k"}}; var o = {}; o[k] = 1; o.k === 1
   Object.defineProperty(o2, {toString(){return "k"}}, {value: 2}); o2.k === 2
   var s = Symbol(); o3[s] = 3; Object.getOwnPropertySymbols(o3).length === 1
   ```

4. 后半（`object.rs` 的 8 处，行号 `:144,181,225,621,770,832,864,911`）
   推迟到 C2 完成后做，见 C2 验收里的 `Object.fromEntries` 两条。

验收：`grep -rn "reflect::to_key" src | wc -l == 0`；三级 + 全量逐 test ID 无回退。
`to_js_string()` 在 object.rs 的计数本批**不要求**下降。

### C2. 删除按名字分派（RuntimeOps 端口的"调用"那一半）

现状：`NativeEntry::LegacyProto(op)` → `op.as_str()` → `call_prototype_method(name)` →
`match name`（93 行表）。注册期还先 `from_name("…")`。名字既进枚举又出枚举，纯属装饰。

更糟的是这套表已经开始和现行实现**分叉**：`builtins::regexp_replace`
（`src/builtins/regexp.rs:649`）对函数 replacer 直接报 "not supported yet"，
而现行 `String.prototype.replace` 走 NativeSpec 路径，实测 `"abc".replace(/b/, fn)`
返回 `aBc` 正常。保留名字表 = 保留第二套语义，必须删。

> 注意：`NativeEntry::Vm(f)` **已经存在**（枚举 `src/vm/native.rs:343`，调用臂 `:496`，类型
> `fn(&mut VM, &Value, &[Value], &Module) -> Result<Value, RuntimeError>`）。
> 所以这一步是类型驱动的机械替换，不需要新机制。

步骤：

1. **枚举直连**：给 `LegacyProtoOp` / `StaticOp` / `TypedArrayProtoOp` 各加一个
   `fn call(self, vm: &mut VM, this: &Value, args: &[Value], module: &Module) -> Result<Value, RuntimeError>`
   （实现放 `src/builtins/`，`match self { … }` 直接调具体函数）。
   删掉所有 `from_name` / `as_str`。
2. **注册点直传**：注册表从 `("hasOwnProperty", LegacyProtoOp::from_name(...))` 改成
   直接写 `NativeEntry::Vm(builtins::object::has_own_property)`；循环注册点把
   `(name, length, NativeEntry::Vm(f))` 写进各自的表。
3. **删变体**：`NativeEntry::LegacyProto` / `NativeEntry::LegacyStatic` 删除；
   `NativeEntry::VmTypedArray(op.as_str())` 改 `op`（枚举 match）；
   `builtins::call_prototype_method` / `call_prototype_method_owned` / `call_static_method`
   三张名字表删除。
4. **"owned" 差异移到注册期**：`Array/String/TypedArray` 同名方法现在靠
   `call_prototype_method_inner` 按接收者形状猜族。改成每个原型方法各自绑定自己的实现
   函数（`Array.prototype.slice` 与 `String.prototype.slice` 本来就是两个函数）。
   VM 内部若确实需要"调用规范的某个内建"，走 `RuntimeOps::get_method` + `call`，
   不要按名字。

验收：`LegacyProto` / `LegacyStatic` 变体与三张名字表删除（
`grep -rn "call_static_method\|call_prototype_method" src/ | wc -l == 0`）；
`from_name` / `as_str` 只剩非分派用途（逐个确认）；
`grep -rn "crate::builtins" src/vm/ | wc -l` 本批必须下降（数值只作附证，不作判据）；
C1 留下的 `object.rs` 8 处键转换改走 `RuntimeOps::to_property_key`，并加两条用例：
`Object.fromEntries([[{toString(){return "k"}},1]]).k === 1`、
`Object.fromEntries([[Symbol(),1]])` 恰有 1 个 symbol 键；
三级 + 全量逐 ID 无回退。

### C2-续5. 最后 1 处兜底：诊断完成，照这个修（2026-12-10 补）

C2-续4 试图删 `exec.rs` 的通用兜底，features 回退 9 条后把兜底恢复了。
**恢复是错的**：那 9 条不是"兜底必需"，是三个真 bug 被兜底遮住。按下面修完，
兜底可以直接删，features 一条不回退。

#### 先看兜底到底接了谁（可复现）

在兜底分支（`exec.rs` 里 `else { crate::builtins::call_prototype_method(...) }`）前面加一行

```rust
eprintln!("TRUE-FALLBACK {:?}.{method_name}", /* 接收者种类 */);
```

跑 `cargo test --release --test features -- --nocapture`，真实命中只有 25 次：

```text
8  Ordinary.hasOwnProperty      7  number.toString        6  symbol.toString
1  string.__lookupGetter__      1  Ordinary.missing       1  Number.concat
1  Ordinary.hasOwnPropertyok
```

（`Ordinary.missing` / `Number.concat` 是负向用例，本来就该落到下面的
`TypeError` 路径，不需要兜底。）

#### 三个根因

1. **引擎造出来的普通对象没有 `[[Prototype]]`。**
   `Heap::with_realm_prototype`（`src/vm/gc.rs:381-393`）只给 `Array` / `Function`
   挂原型，`Object::Ordinary` 原样返回。而
   `descriptor_to_value`（`src/vm/convert.rs:428`）和
   `Object.fromEntries`（`src/builtins/object.rs:156`）都是
   `heap.alloc(Object::Ordinary(...))` 之后不设原型。实测：
   `Object.getPrototypeOf(Object.getOwnPropertyDescriptor({a:1},'a')) === Object.prototype`
   为 false，`d instanceof Object` 为 false。`d.hasOwnProperty(...)` 全靠兜底。
2. **原始值接收者不做 ToObject。**
   `lookup_property_on_object`（`src/vm/mod.rs:4628`）只处理 `Value::Object` 和
   `String.length`，其余返回 `undefined`。于是 `(5).toString()`、
   `Symbol().toString()`、`'ab'.__lookupGetter__` 都落到兜底。
3. **一条测试写的是非规范行为。**
   `tests/features/array_read_methods.rs:178` 期望
   `new Object(42).concat(false, true) === "42falsetrue"`。按规范
   `Number.prototype` / `Object.prototype` 都没有 `concat`，应当 `TypeError`
   （node 同样抛错）。这条期望来自旧的"按接收者形状猜族"逻辑，必须改掉。

#### 已验证的修法（4 个文件；features 680 全绿）

1. `exec.rs`：查属性用 ToObject 后的对象，`this` 仍用原值（否则严格模式
   `this` 会从原始值变成包装对象）：

   ```rust
   let receiver = self.as_object_value(&obj_val);
   let lookup_receiver = match &receiver {
       Value::Object(_) => receiver.clone(),
       _ => crate::vm::convert::to_object(&mut self.heap, &receiver)?,
   };
   let method_val =
       self.lookup_property_on_object(&lookup_receiver, &method_name, module)?;
   ```

   兜底分支改成与下面缺方法路径同一语义：

   ```rust
   } else {
       Err(RuntimeError::TypeError(format!("{method_name} is not a function")))
   };
   ```

   然后删除 `crate::builtins::call_prototype_method` 与它的名字表。
2. `descriptor_to_value`（`src/vm/convert.rs`）：alloc 后补原型

   ```rust
   let proto = heap.realm().prototype("Object");
   let gc = heap.alloc(Object::Ordinary(desc_obj));
   if let Some(p) = proto { gc.borrow_mut().set_prototype(Some(p)); }
   return Value::Object(gc);
   ```
3. `object_from_entries`（`src/builtins/object.rs:156`）：同样补 `Object.prototype`。
4. 测试：把 `new Object(42).concat(false, true)` 换成 `'ab'.concat('c', 4)`，
   期望串改为 `"bc|true|c|bc|abc4"`；另加两条回归：
   `Object.getPrototypeOf(Object.getOwnPropertyDescriptor({a:1},'a')) === Object.prototype`
   与 `Object.fromEntries([]) instanceof Object`。

实测结果（2026-12-10，工作区干净后逐项验证）：

```text
lib 275 / features 680（1 ignored）/ guards 8 / golden 1   全绿
built-ins/Object  3225-152-34   （基线 3223-152-36，+2、0 回退）
built-ins/Symbol    57-33-8     （不变）
新增通过：getOwnPropertyDescriptor/15.2.3.3-4-247.js
          Object/prototype/S15.2.4_A1_T2.js
```

#### 不要做

- **不要**把 `Object::Ordinary` 一律塞进 `with_realm_prototype`：`Object.create(null)`
  在 alloc **之前**就 `set_prototype(None)`，alloc 时无法区分"显式 null"与"没设过"，
  会把它变成非 null（我试过，`Object.getPrototypeOf(Object.create(null))` 立刻变坏）。
  要集中修，先给 `[[Prototype]]` 加"已初始化"标记 —— 那是 C6 的事。
- 不要再因为回退就恢复兜底。兜底是三个 bug 的遮羞布。
- 删完兜底后，`grep -rn "call_prototype_method\|call_static_method" src/` 必须是 0
  （不是只看 `src/vm/`）。

#### 顺带两个必须处理

- `exec.rs` 里 `StringOp::from_name` 的 `if let` 块**重复了一遍**（第二个永远不可达），
  删掉第二个；这是机械改动的残留。
- `src/builtins/dispatch.rs::static_pure_entry` 是假的"注册期直绑"：它把名字映射到
  闭包，闭包里又调 `call_static_method("Object.keys", …)` —— 运行期仍在查名字表，
  只是搬到了 builtins 侧，`grep src/vm` 数不到。改成直接引用
  `super::object::object_keys` 等（签名一致），再删 `call_static_method`。

### C3. 拆掉集合族名字分派

现状：`vm/mod.rs:1491 map_method`、`1523 set_method`、`1916 weakmap_method`、`2011 weakset_method`
按 `&str` 分派到 `builtins::map_get` 等，共 19 处。

步骤：

1. 纯方法（`get/has/set/delete/clear/add`）注册为各自的 `NativeSpec`，
   后端直接是 `builtins::{map,set,weakmap,weakset}::*` 函数（用薄包装成 `NativeEntry::Vm`），
   删掉 `map_method` / `weakmap_method` / `weakset_method` 的纯分支。
2. 需要重入的方法（`forEach`、`getOrInsertComputed`、迭代器 `next`）继续留在 VM，
   但内部对用户函数的调用改走 `RuntimeOps::call`。
3. `set_method` 里若还有 `_ => InternalError("unhandled set method")` 兜底，改成穷举 match
   （漏一个就是编译错误）。

验收：`grep -n "fn map_method\|fn set_method\|fn weakmap_method\|fn weakset_method" src/vm/mod.rs`
为空；集合测试套件（`TEST262_SUITES=Map,Set,WeakMap,WeakSet`）逐 ID 无回退。

### C4. exotic 内部方法移入对象模型（纯移动）

`builtins/typedarray.rs`（1255 行）里有 `[[Get]]`/`[[Set]]`/构造，被 VM 直接调用。
它们是对象模型，不属于 builtins。

步骤（一次只搬一个模块，**逻辑一行不改**，每搬一个跑一次全量）：

1. `builtins/typedarray.rs` 的构造与 internal method → `src/vm/exotic/typedarray.rs`；
   `ArrayBuffer` / `DataView` 同文件或 `exotic/arraybuffer.rs`、`exotic/dataview.rs`。
2. `builtins/proxy.rs::proxy_construct` → `src/vm/proxy.rs`。
3. `builtins` 侧只留注册（`%TypedArray%`、各 `TypedArray` 构造器、原型方法）与薄包装。

验收：`grep -rn "builtins::typedarray\|builtins::proxy" src/vm/ | wc -l == 0`；
`typedarray`/`arraybuffer`/`dataview`/`proxy` 套件逐 ID 无回退；纯移动提交里 diff 只含路径与 `use`。

### C5. 内建算法：纯的移走，可重入的走对象

| 函数 | 现状（按源码核实） | 处理 |
|---|---|---|
| `string_from_char_code` / `string_from_code_point` / `split_string` / `quote_json_string` / `json_number` | 纯 | 移到 `src/vm/algorithms/`（只依赖 `Heap`/`Value`） |
| `json_parse` | 纯：签名是 `json_parse(heap, text)`，注释写明"without a reviver"，reviver 本来就在 VM 里处理 | 移到 `src/vm/algorithms/json.rs` |
| `regexp_construct_value` | 纯（只构造对象） | 移到 `src/vm/exotic/regexp.rs` |
| `date_construct_value` | 纯 | 移到 `src/vm/exotic/date.rs` |
| `regexp_match` / `regexp_search` / `regexp_split` / `regexp_replace` | **legacy 名字表上的残留实现**，与 NativeSpec 现行实现并存（`regexp_replace` 已分叉） | **不要搬**：C2 删除名字表后它们一并消失 |

规则：**现在会执行用户代码、或规范要求将来支持用户代码的，VM 只能把它当函数对象调用**
（例如 `RegExp.prototype[@@replace]` 被替换时必须被观察到）。纯算法才允许下移。
不要因为"现在恰好没调用户代码"就把一个规范上可重入的操作搬进 vm —— `String.prototype.replace`
的函数 replacer 就是按 legacy 路径写的，结果写成了不支持。

### C6. Realm 收编 Builtins（P1 补完）

现状：`Realm{prototypes: HashMap<&'static str, Gc<Object>>}` 与 `Builtins{23 个强类型字段}`
并存，`trace.rs:124/127` 都生根。

步骤：

1. `Builtins` 改名 `Intrinsics`，类型移入 `src/vm/realm.rs`；`Realm` 改为

   ```rust
   pub(crate) struct Realm {
       pub(crate) global: Gc<Object>,
       pub(crate) global_env: GlobalEnv,
       pub(crate) intrinsics: Intrinsics,
   }
   ```
2. 删除 `Realm::prototype(&str)`，`wrapper_prototype(heap, name)` 改按
   `WrapperKind` 枚举取（`Object/Array/Function/String/Symbol/Error…`）。
3. `VM.builtins` 字段删除；用点改成 `let p = self.heap.realm().intrinsics.function_prototype;`
   （`Gc` 是 `Copy`，先把句柄拷出来再借堆，不受 borrowck 影响）。
4. `GlobalObject`/`GlobalEnv` 归 `Realm`；`preventExtensions`/`own_keys` 已可用，不再有第二套。
5. `VM::new` 里只剩一次 `builtins::install(&mut heap)`（内部写 `heap.realm_mut()`）。

验收：`grep -rn "Builtins" src/ | wc -l == 0`；
`grep -rn "HashMap<&'static str, Gc<Object>>" src/ | wc -l == 0`；
`grep -rn "fn prototype(&self, name" src/ | wc -l == 0`；
双 VM 隔离测试、R6/R7 保持通过；全量无回退。

### C7. 架构护栏（最后一批，防回潮）

在 `tests/guards.rs` 加一条源码扫描（仓里已有 `src/bytecode.rs:2377 vm_dispatch_sources`
这种元测试先例，直接复用同样的思路）：

```rust
// 用 read_dir 递归扫目录，而不是手写文件名列表：C4 会新增 vm/exotic/，
// 手写列表会漏掉新文件。
#[test]
fn vm_does_not_depend_on_builtins() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() { walk(&p, out); } else if p.extension().is_some_and(|x| x == "rs") { out.push(p); }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/vm");
    let mut files = Vec::new();
    walk(&root, &mut files);
    assert!(!files.is_empty());

    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let src = std::fs::read_to_string(&path).unwrap();
        // 唯一允许：src/vm/mod.rs 里 VM::new 的 builtins::install 那一行。
        let allowed = if path.ends_with("src/vm/mod.rs") { 1 } else { 0 };
        assert_eq!(src.matches("crate::builtins").count(), allowed,
            "{name}: 依赖 builtins；解环判据是依赖方向，不是计数下降");
    }
}
```

这条测试是解环的完成定义，不是锦上添花 —— 没有它，下一轮又会用"搬代码"来降低计数。

---

## 6. 必修遗漏（与解环并行的独立提交）

### 6.1 P3 补完：删除函数双表示

顺序（每一步都要单独验证身份探针）：

1. `Frame.func` 从 `Value` 收紧为 `Option<Gc<Object>>`（顶层脚本帧是 `None`，
   `current_func()` 据此返回 `undefined` 或对象），不再有裸函数 id。
2. 函数声明的初始化改为在函数入口/块入口发 `MakeFuncObj` 并写入绑定；
   `LoadConst`/操作数不再携带函数 id。
3. 删除 `Value::Function(u32)`；编译器会列出全部位点（142 处，`src/vm/` 125 处），
   逐个改成对象读取或 `MakeFuncObj`。
4. 删除 `func_objs`、`materialize_function`、`function_object_id`、`as_object_value`
   以及 `exec.rs:1120/2742/3167/3371` 一类特判。

保持通过的探针（写成 feature 测试）：

```js
function make(){ return function(){} }        make() === make()          // false
function outer(){ function inner(){} return inner } outer() === outer()  // false
function mkC(){ return class {} }              mkC() === mkC()           // false
var f = function g(){ return g };              f() === f                 // true
function C(){}                                 C.prototype.constructor === C // true
function K(){ this.v = new.target }            new K().v === K           // true
```

验收：`grep -rn "Value::Function" src/ | wc -l == 0`、`grep -rn "func_objs" src/ | wc -l == 0`；
R1 + 上面 6 条；全量逐 ID 无回退。**如果出现大面积回退，先怀疑"声明初始化没有发
MakeFuncObj"，不要回到 memo。**

### 6.2 RuntimeOps 补全

按主计划 §4.6 补齐：`to_property_key`、`to_object`、`get`、`set(receiver)`、
`get_method`、`call`、`construct`、`has_property`、`delete_property`、`define_property`、
`length_of_array_like`、`get_iterator`、`iterator_close`。
每加一个，就把 `builtins` 里对应的直接调用改成入口调用；不要留两套。

### 6.3 删除静默近似

- `Value::to_primitive` 里"失败就用字符串表示"的 fallback（`value.rs:311-327`）删除，
  改成返回 `Err`；调用者被迫走 `RuntimeOps`。
- `Value::to_js_string()` 对对象只允许出现在"已经确认是装箱原语"的分支。

### 6.4 文档

- `PLAN.md`：P1、P3 改"部分完成"，列出未完成项；P4 的进度指标从"调用数"改成
  "C1–C7 完成情况"。
- 历史条目里"环境离群"的墙钟必须补一次同机复测；复测仍异常就按套件二分，
  不得以"环境"结案。

---

## 7. 流程纪律（这次跑偏换来的，新增 6 条）

1. **禁止"计数下降、依赖方向不变"的提交**。判据是 `crate::builtins` 出现次数与
   依赖方向；只是因为文件搬家而下降，不算进度。
2. **纯移动与语义改动分开提交**（原文已有，这次被 4c/4d 破了）。移动提交的 diff
   只允许出现路径、`use`、`pub use`，一旦出现逻辑变化就拆开。
3. **一个根因一个提交，但允许同根因的机械步骤合批验证**。批末一次全量，批中只跑定向。
4. **墙钟超过基线 2 倍必须复测两次并保留 `.jsonl` 制品**；两次都慢就按套件二分定位，
   不得写"环境离群"结案。
5. **状态诚实**：任何"部分完成"都要在 PLAN 里写清缺哪几项；不得用"关键教训"
   把未完成的架构项包装成已完成。
6. **每批结束在 PLAN.md 追加一行固定格式**，缺一项都算没写完：

   ```text
   C?（日期）：改了什么 / 依赖计数 x→y（按文件） / 三级结果 /
   全量 头条-护栏-墙钟 / 逐 test ID 是否无回退 / 未完成项
   ```

---

## 8. 总验收

```powershell
cargo build --release
cargo test --release --lib
cargo test --release --test features
cargo test --release --test guards
cargo test --release --test bytecode_dump
pwsh -File scripts/phase2-status.ps1
```

外加：

```sh
grep -rn "crate::builtins" src/vm/ | wc -l        # 1（仅 VM::new 的 install）
grep -rn "Value::Function" src/ | wc -l          # 0
grep -rn "func_objs" src/ | wc -l                # 0
grep -rn "reflect::to_key" src/ | wc -l          # 0
grep -rn "call_static_method\|call_prototype_method" src/vm | wc -l   # 0
grep -rn "LegacyProto\|LegacyStatic" src/ | wc -l # 0
BIUJS_GC_STRESS=1 cargo test --release --test features   # 全绿
```

同时保持：头条不降、护栏 timeout/step/memory 不增、逐 test ID 无回退、逐套件无回退。

---

## 9. 明确不要做

- 不要再出现"把 builtins 的实现搬进 `vm::convert`"来降计数；`convert` 只放
  规范转换（ToPrimitive/ToString/ToNumber/ToPropertyKey/ToObject/ToLength）。
- 不要新增 `Legacy*` 变体或用字符串做运行期分派。
- 不要把 `Value::Function` 留着过 P5；P5 的 frame-owned continuation 建在双表示上
  会再次返工。
- 不要在 release 路径用 `assert!` 处理可恢复的 GC 问题。
- 不要在 PLAN 里把未完成项写成"已完成/关键教训"。
- 不要为了通过而删测试、缩范围、改 pin。

---

## 10. 停止条件

出现以下任一情况，停止当前批次并报告（给出命令、完整输出、已改文件）：

- 全量出现逐 test ID 回退且两轮无法归因；
- 出现 release abort / 跨堆句柄 / 借用冲突；
- 需要保留旧路径或加兼容层才能通过；
- 某个 C 批次的改动范围扩散到两个以上根因；
- 依赖计数在某批之后回升。
