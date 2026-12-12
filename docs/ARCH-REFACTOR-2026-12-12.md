# biujs 改造计划（2026-12-12）

> 依据：[`REVIEW-2026-12-12.md`](REVIEW-2026-12-12.md)（本轮审查，基线 `c470886`）。
> 本文接替 [`ARCH-REFACTOR-2026-12-05.md`](ARCH-REFACTOR-2026-12-05.md)（P0–P6 已完成）
> 成为**现行施工计划**；2026-12-05 文档保留为目标设计与批次溯源。
> 批次状态同步维护在 [`PLAN.md`](PLAN.md)。
>
> 项目边界不变：**严格模式 ES2015（ES6）**；不做 `eval`、类 eval、`with`、
> 动态 `Function`、模块加载、`Intl`、`BigInt`。后 ES2015 特性即使已实现也不进承诺分母
> （`AGENTS.md` §5c）。

---

## 0. 本轮两个已裁决的方向

| 决策 | 内容 | 影响 |
|---|---|---|
| RegExp | 保留 Rust `regex`，**自建 JS→Rust 语法翻译层**，不支持项显式报错并在文档列明 | B7 |
| 字符串 | **接受 WTF-8 化**：`Value::String` 改为可表示孤立代理位的容器 | B6（核心类型一次铺开） |

两条都不做兼容层、不留半迁移状态。

---

## 1. 批次总览

顺序即依赖顺序。除 B0/B3 外，每批都要求"实现 + 回归 + 该批涉及的入册"同一批完成。

| 批次 | 主题 | 根因 | 规模 | 主要验收 |
|---|---|---|---|---|
| B0 | 覆盖护栏 + 文档纠偏 | 验证面盲区 | 小 | manifest 目录全覆盖断言；ARCHITECTURE/PLAN 与源码一致 |
| B1 | 可重入转换单入口 | §3.1 | 中 | 94+92 处直连转换归零（护栏扫描）；Math/parseInt 族探针通过 |
| B2 | 迭代器关闭与完成 | §3.2 | 中大 | `iter.js` 与 Node 一致；for-of/assignment 定向无回退 |
| B3 | `slice` 的 `end === undefined` | §3.3 | 微 | 2 条探针 + String/Array 各 1 条 feature |
| B4 | class 绑定与描述符 | §3.4 | 中 | 3 条探针；`language/expressions/class` 定向改善 |
| B5 | catch 作用域捕获 | §3.5 | 中 | 5 条 `language/statements/try` |
| B6 | 字符串 WTF-8 化 | §3.6 | 大 | 孤立代理位往返；`length`/`charCodeAt`/`sort` 正确；全量无回退 |
| B7 | RegExp 翻译层 + 入册 | §3.7 | 大 | `.`/取反类/`\D` 可用；构造期 SyntaxError；RegExp 套件 ≥50% |
| B8 | 数字格式化精确化 | §3.8 | 中 | `toExponential/toFixed/toPrecision` 探针矩阵 |
| B9 | 剩余内建语义 | §3.9 | 中 | Symbol/ToObject/unscopables/Proxy 不变量 |

**不要把这些批次的收益加总当目标。** 按 `AGENTS.md` §1 第 3 条，修复语义或改进架构
本身就值得做，个位数收益也接受；反之，通过数不变但架构更干净同样算成功（B0/B1/B6 都是）。

---

## 2. B0：让"漏登记"不可能再静默发生

### 2.1 问题

`tests/test262_manifest.rs` 只维护 100 Include + 12 Exclude，没有任何断言保证
"范围内目录都有决定"。`built-ins/RegExp`、`Date`、`ArrayBuffer`、`DataView`、
`TypedArrayConstructors`、`language/block-scope`、`language/arguments-object`、
`language/function-code`、`language/literals/regexp` 因此静默缺席（覆盖 54.1%）。

### 2.2 设计

1. 在 manifest 中新增 `Decision::Deferred(理由)`（或复用 `Exclude` 但把理由前缀
   规范成 `deferred:` / `out-of-scope:`），语义上区分：
   - `Include`：在分母里；
   - `Exclude`：**有意排除**（后版本、明确不做），必须写理由；
   - `Deferred`：范围内、暂不入册（实现未到门槛），必须写理由 + 计划批次。
2. 新增测试 `manifest_covers_every_suite_directory`：
   - 扫 `tests/test262/test/{language,built-ins}` 下的**一级子目录**（以及 `language/statements`、
     `language/expressions` 等二级目录，按 manifest 现有粒度）；
   - 每个目录必须被某条 `Include`/`Exclude`/`Deferred` 前缀覆盖，否则失败并列出
     未覆盖目录。
   注意 `Exclude` 目前**只是文档决定、不参与运行**（`manifest::included()` 只取 `Include`），
   所以 `Deferred` 也必须不进 `included()`，否则"暂不入册"会变成"入册但全失败"。
3. 补齐本轮发现的 9 个目录：RegExp/DataView/ArrayBuffer/Date/TypedArrayConstructors/
   literals-regexp 先记 `Deferred` + 目标批次（B7、B9），block-scope/arguments-object/
   function-code 评估后 `Include`（ES5 范围，理应在分母）。
4. 不动 pin、不手改通过率；`Deferred` 不计入分母，因此**本轮数字不变**。

### 2.3 文档纠偏（同批，独立提交）

- `docs/ARCHITECTURE.md`：按当前源码重写"已删除设施"段落（`Value::Function`、TLS 原型、
  `Module.strict`、`invoke_boundaries` GC 闸门）。
- `docs/PLAN.md`：P5 状态从"待开始"改为完成，并加一段指向本文的索引。
- `docs/PROJECT.md` 的"已实现"清单加一列"入册状态"，避免再次出现"实现了但测不到"。

### 2.4 验收

```sh
cargo test --release --test test262_manifest
cargo test --release --test test262_runner test262_at_pinned_revision
```

数字：全量不变（Deferred 不进分母）；三级全绿。

---

## 3. B1：把可重入转换变成唯一通路

### 3.1 目标

让"不可重入的近似转换"在**内建层不可达**，而不是逐个调用点补 `RuntimeOps`。

当前：`.to_number()` 94 处、`.to_js_string()` 92 处绕过 `RuntimeOps`（§3.1 of review）。

### 3.2 设计（两步，同一批）

**第一步：给直接转换改名并加契约。**

```rust
impl Value {
    /// 只有在值**已经是原语**（或已走过 ToPrimitive）时才可调用。
    pub(crate) fn to_number_primitive(&self) -> f64 { debug_assert!(self.is_primitive()); ... }
    pub(crate) fn to_js_string_primitive(&self) -> String { debug_assert!(self.is_primitive()); ... }
}
```

- 删除 `Value::to_number()` / `Value::to_js_string()` 的公开形态；编译器会列出全部位点。
- `RuntimeOps::to_number/to_string` 内部继续用 `_primitive` 版本（它们刚做完 ToPrimitive）。
- `debug_assert!` 让"对象误入"在测试/GC-stress 下立刻失败，release 下退化为原行为（不崩）。

**第二步：给需要用户代码的内建补 `RuntimeOps` 通道。**

- 纯函数签名从 `(heap, args)` 改为 `(ops: &mut RuntimeOps, ...)` 或由宿主层
  （`native_hosts.rs` 已有 `&mut self`）在调用前把参数转好再传入。
- 优先修本轮复现的族：`src/builtins/math.rs:126,147,162,177`、
  `src/vm/algorithms/global.rs:13`（`parseInt`/`parseFloat`/`isNaN`/`isFinite`）、
  `src/builtins/mod.rs:1152-1156`。

**第三步：护栏（`tests/guards.rs` 源码扫描，沿用 C7 模式）。**

```
src/builtins/**       不得出现 .to_number() / .to_js_string()
src/vm/**（除 runtime_ops.rs、exec.rs 的原语分支）不得出现 *_primitive 的越界使用
```

### 3.3 同批独立提交：内建身份

`Number.parseInt === parseInt` 必须为 `true`：`src/builtins/number.rs:84` 与
`src/builtins/mod.rs:997` 合并为**同一个函数对象**（注册一次，`Number` 静态属性
指向同一 `NativeFunctionObject`）。同理 `parseFloat`/`isNaN`/`isFinite`。

### 3.4 验收

| 探针 | 期望 |
|---|---|
| `Math.max({valueOf(){return 5}},2)` | `5` |
| `parseInt({toString(){return "42"}})` | `42` |
| `parseFloat({toString(){return "3.5"}})` | `3.5` |
| `isNaN({valueOf(){return 5}})` | `false` |
| `Number.parseInt === parseInt` | `true` |
| `String(sym)` / `Number(sym)` | 双双 TypeError |

数字：`built-ins/Math`、`built-ins/Number` 定向改善；全量无逐套件回退；护栏计数不增。

---

## 4. B2：迭代器关闭与异常完成

### 4.1 现状根因

见 review §3.2：`next` 每步重取、`return` getter 异常被吞、`return: null` 误判、
`IterClose` 恒传 `None,false`、`return`/`throw`/解构异常路径不关闭。

### 4.2 设计

1. **缓存 `next`**：`NativeIteratorState::Js { iterator, next }`，`GetIterator`
   （`get_iterator` / `for-of` 建立处）一次 `Get(next)` 并保存；`iterator_next`
   不再 `get_member`。
2. **`IteratorClose` 按规范实现**（`src/vm/mod.rs` 的 `iterator_close`）：
   - `GetMethod(iterator,"return")`：`undefined`/`null` → 无方法；其它非可调用 → TypeError；
   - getter 抛错 → 传播（不再 `unwrap_or`）；
   - 调用 `return` 抛错时：若既有完成值是 Throw，保留原错误（规范 step 5.c），否则传播新错误；
   - `value` 参数按 `yield*` 语义透传。
3. **指令层**：`Instr::IterClose` 携带 `(iterator_reg, completion_value_reg?, over_abrupt)`，
   `src/vm/exec.rs:2844` 改为真实传参。
4. **lowering**（`src/compiler/lowering/mod.rs` 的 for-of）：
   - `break` 出循环 → 关闭；
   - 循环体内 `return`/`throw` → 关闭（借用 P5 的 frame-owned completion，在退出路径
     插入 `IterClose`，不要新造 EH 模型）；
   - 正常 `done` → 不关闭；
   - 数组解构：模式完成后迭代器未 done → 关闭；`return()` 抛错按 step 5.c 处理。

### 4.3 验收

```sh
./target/release/biujs.exe target/qa/iter.js
# 期望：break 1 throw 1 return 1 cont 0，dstr 关闭，return:null 不抛
node target/qa/iter.js   # 对照组
TEST262_SUITES=for-of,assignment cargo test --release --test test262_runner
```

数字：`language/statements/for-of`、`language/expressions/assignment`、
`language/destructuring` 定向改善 ≥40 条；全量无逐套件回退；护栏 0/0/0。

---

## 5. B3：`slice` 的 `end === undefined`

`src/builtins/array.rs:865`、`src/builtins/string.rs:391` 把 `args.len() < 2`
改为 `args.get(1).map_or(true, Value::is_undefined)`（与同文件 `string.rs:664`
的写法一致）。加 2 条 feature 断言。零风险，可先做。

---

## 6. B4：class 绑定与描述符

1. **绑定可变**：`src/compiler/lowering/mod.rs:172-176, 250-255` 里 class 声明的
   `is_const = true` 改为 `false`，并改掉那段错误注释；TDZ 语义保持不变
   （`class C{}; C;` 前置引用仍 ReferenceError）。
   class **表达式**的内部名保持不可变（这条是对的，别一起改）。
2. **`prototype` 描述符**：`src/vm/object.rs:2235-2249` 区分 class 与普通函数
   （`__isClassCtor__` 标记已在）：class → `writable: false`；普通函数 → `true`。
3. **`extends null`**：`src/compiler/lowering/mod.rs:1500-1512` 在
   `parent == null` 时不执行 `Get(parent,"prototype")`，原型设为 `null`；
   `super()` 走 `OrdinaryCreateFromConstructor` 的 null 分支。

验收：3 条探针 + `language/expressions/class`、`language/statements/class` 定向；
`new.target`/`super` 相关既有用例零回退。

---

## 7. B5：catch 作用域捕获

catch 参数与 catch 块内的 `let` 走与普通块级绑定相同的 cell 化路径
（`src/compiler/lowering/mod.rs` 的 catch 分支 + `symbols` 捕获判定）。
根因是 catch 参数被写进扁平局部槽、未标记 `captured`。

验收：`language/statements/try` 定向 5 条；`var f; try{}catch(e){f=()=>e}` 通过。

---

## 8. B6：字符串 WTF-8 化（核心类型一次铺开）

### 8.1 决策后果

`Value::String(Rc<String>)` 物理上不能保存孤立代理位。WTF-8 是 UTF-8 的放宽：
允许 `ED A0 80 .. ED BF BF` 三字节编码代理位，其余与 UTF-8 完全一致，
因此**合法字符串的字节表示不变**，只有含孤立代理的串变长 3 字节/码元。

### 8.2 类型设计（自研，不引新依赖）

本机 cargo 缓存里没有 `wtf8` crate，离线/CI 都可能装不上；仓库已有自写
`utf16` 层的先例。新增 `src/vm/wtf8.rs`（约 250 行 + 单测）：

```rust
/// WTF-8 字符串。canonical：只允许 UTF-8 的合法编码 + 代理位的三字节形式。
pub struct Wtf8Buf { bytes: Vec<u8> }

impl Wtf8Buf {
    pub fn from_str(s: &str) -> Self;                  // 零拷贝语义，一次分配
    pub fn from_units(units: &[u16]) -> Self;          // 代理对合并，孤立代理保留
    pub fn push_unit(&mut self, unit: u16);
    pub fn units(&self) -> Units<'_>;                  // Iterator<Item = u16>
    pub fn len_units(&self) -> usize;                  // String.prototype.length
    pub fn slice_units(&self, start: usize, end: usize) -> Wtf8Buf;
    pub fn as_str(&self) -> Option<&str>;              // 无孤立代理时零拷贝
    pub fn to_string_lossy(&self) -> Cow<'_, str>;     // 仅用于宿主输出
    pub fn is_ascii(&self) -> bool;
}
```

三条不变量（写进模块文档 + 单测）：

1. **canonical**：同一码元序列只有一种字节形式 ⇒ 字节相等即码元相等（`===`、哈希可用字节）。
2. **序**：字节序 ≠ 码元序（高代理 `D83D` 排在 `U+FFFF` 之前，UTF-8 字节却相反）
   ⇒ 一切"字典序"必须走 `cmp_units`，禁止 `a.as_bytes() < b.as_bytes()`。
3. **宿主边界**：`to_string_lossy()` 只出现在 console/CLI/错误消息/JSON 输出前的
   最后一步；不得回流进 JS 语义。

### 8.3 迁移清单（编译器带着走，一次改完）

| 文件 | 改动 |
|---|---|
| `src/vm/value.rs` | `String(Rc<String>)` → `String(Rc<Wtf8Buf>)`；`Value::string(&str)` 保留，新增 `Value::string_from_units(&[u16])`；`PartialEq` 改字节比较（canonical 保证） |
| `src/vm/utf16.rs` | 改为在 `Wtf8Buf` 上直接按码元读写，`from_units` 不再 `from_utf16_lossy`；删除"U+FFFD 残留"注释 |
| `src/vm/atom.rs` | `Interner` 键从 `Rc<str>` 改为 `Rc<Wtf8Buf>`（属性名允许孤立代理：`o["\uD800"]=1`） |
| `src/vm/property.rs` | `PropertyKey::intern` 增 WTF-8 入口；`well_known(&str)` 不变（全 ASCII） |
| `src/vm/runtime_ops.rs` | `to_string` 返回 `Rc<Wtf8Buf>`（或 `Wtf8Buf`），`to_property_key` 同步 |
| `src/compiler/**` | 字符串常量、模板 cooked/raw、属性键、directive 全部走 §8.4 的 oxc 解码 |
| `src/builtins/string.rs` | `charAt/charCodeAt/fromCharCode/slice/substr/padStart…` 走码元 API |
| `src/vm/algorithms/json.rs` | 输出：含孤立代理的串按 `\udXXX` 转义（ES2015 允许；ES2019 well-formed 是后版本） |
| `src/vm/convert.rs` | 数字→字符串、`to_string_throwing`、JSON 引号 |
| `src/vm/native_hosts.rs:3879` | `sort` 默认比较器改 `cmp_units`（同时修 §3.6 的序不一致） |
| `src/host/console.rs`、CLI、错误消息 | `to_string_lossy()` |
| `src/vm/exotic/regexp.rs` | 主体转 `&str`：`to_string_lossy()`（含孤立代理的主串按 U+FFFD 匹配，登记为已知偏差） |

规模参考：`Value::String(` 110 处、`.as_str()` 148 处、`Value::string(` 251 处、
`utf16::` 28 处。**按 `AGENTS.md` §5.7 一次铺开**，不留"新旧两种字符串"并存的中间态。

### 8.4 同批修复：oxc 孤立代理位约定

oxc 把 cooked 值里的孤立代理编码成 `\u{FFFD}XXXX`（`oxc_ast-0.132.0/src/ast/literal.rs:102-109`），
并置 `lone_surrogates`。新增：

```rust
// compiler/source_text.rs 或 lowering 内
fn decode_oxc_string(atom: &str, lone_surrogates: bool) -> Wtf8Buf;
```

规则：`lone_surrogates == false` → 直接 `Wtf8Buf::from_str`；
`true` → 扫描 `\u{FFFD}` + 4 位十六进制，还原为**一个码元**（`\u{FFFD}fffd` 还原为
字面 U+FFFD）。所有 `lit.value.as_str()` 位点（字面量、模板 cooked、属性键、directive、
`String.raw` 的 raw）统一走它，其中 `raw` 需要 oxc 的 raw 文本（同样按该约定解码）。

**注意 `PropertyKey::StringLiteral` 路径**（`src/compiler/lowering/mod.rs:3908,5135,5534`）
也要过这一层，否则 `o["\uD800"]=1` 会得到错误的键。

### 8.5 分步提交（同一批，逐步保持可构建）

1. `wtf8.rs` + 单测（不接线）→ `cargo test --lib` 绿。
2. `Value::String` 换类型 + `utf16`/`atom`/`runtime_ops` 同步 → 编译器列出全部位点，
   逐个修到 `cargo build --release` 绿（此时全量必然回退，属正常中间态）。
3. builtins/algorithm/JSON/regex/console 收尾 → 三级绿。
4. oxc 解码 + 19 个文件里的 `\uD800` 族断言 → 全量。
5. 单独提交：`sort` 比较器改 `cmp_units`。

### 8.6 验收

```
"\uD800".length === 1 && "\uD800".charCodeAt(0) === 0xD800
String.fromCharCode(0xD800) === "\uD800"
"\uD83D\uDE00" === String.fromCodePoint(0x1F600)
["\uFFFF","\u{1F600}","a"].sort()  →  ["a","😀","￿"]
JSON.parse(JSON.stringify("\uD800")) === "\uD800"
var o={}; o["\uD800"]=1; o["\uD800"] === 1 && Object.keys(o).length === 1
```

定向：`built-ins/String`、`language/literals/string`、`language/types/string`；
`returns-code-unit` 一族（此前因 U+FFFD 失败）应转通过。

**停止条件**：全量逐套件无回退；护栏计数不增；墙钟不超过基线 1.5×。
若墙钟超 1.5×，先补 `Wtf8Buf::len_units` 的缓存或 ASCII 快路径，不得靠放宽护栏过关。

---

## 9. B7：RegExp 翻译层

### 9.1 现状

`RegExpObject::compile`（`src/vm/object.rs:2779-2810`）只做 `\uXXXX`→`\u{XXXX}`，
其余原样交给 `regex::RegexBuilder`，并且 `unicode(flags.contains('u'))`。
无 `u` 时 `regex` 进 ASCII 模式，`.`、`[^a]`、`\D` 编译失败（review §3.7）。
构造失败被 `Option` 吞掉，`new RegExp("[")` 不抛 SyntaxError。

### 9.2 模块与接口

新增 `src/vm/exotic/regexp/translate.rs`（或平级 `src/vm/regex_translate.rs`）：

```rust
pub struct Translated { pub pattern: String, pub notes: Vec<Deviation> }

pub fn translate(source: &str, flags: &str) -> Result<Translated, RegExpSyntaxError>;
```

- 单遍扫描，跟踪"是否在字符类内""是否刚读过 `\`"；**不得引入捕获组**
  （只用 `(?:...)` 与字符类），保证 `RegExp.prototype.exec` 的捕获编号与 `source` 一致。
- **恒以 `unicode(true)` 编译**，JS 语义由翻译表显式表达；`s`/`i` 不再交给 builder 的开关盲用。

### 9.3 翻译表（ES2015 语义）

| JS | 要求 | 现状 | 翻译 |
|---|---|---|---|
| `.`（无 `s`） | 除行终止符外一个码元/码点 | **编译失败** | `[^\n\r\u{2028}\u{2029}]` |
| `.`（有 `s`） | 任意 | 失败 | `[\s\S]` 的等价显式类（含代理位范围不可达，见下） |
| `\d` / `\D` | ASCII `[0-9]` | `unicode(true)` 后会变 Unicode Nd | `[0-9]` / `[^0-9]` |
| `\w` / `\W` | `[0-9A-Za-z_]` | 同上 | 显式类 |
| `\s` / `\S` | ES2015 白空格（**含 U+FEFF**） | 缺 FEFF | 显式码点类：`\t\n\v\f\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}` |
| `\b` / `\B` | 基于 ASCII `\w` 的边界 | 随 `unicode` 漂移 | 先 spike `(?-u:\b)`；不可用则记录偏差 |
| `^` / `$`（无 `m`） | 全文首/尾 | 基本可用 | 译为 `\A` / `\z` |
| `^` / `$`（`m`） | 行终止符 = `\n \r U+2028 U+2029` | 只认 `\n` | `(?m)` 可用 + **明确偏差**：单独 `\r`、U+2028/2029 不匹配（无 lookaround 无法表达） |
| `\uXXXX` | 码元 | 已翻译 | 保留；落在 D800–DFFF 的码元 → 见"不支持" |
| `\xHH` | 码元 | Rust 支持 | 直译 |
| `\cX` | 控制符 | 不支持 | 译为 `\x{1..1F}` |
| `\0` | NUL | 部分 | 译为 `\x00` |
| 惰性量词 `*? +? ??` | — | 支持 | 直译 |
| `[^...]` | 取反类 | **编译失败** | `unicode(true)` 后直接可用（类内先展开 `\d\w\s`） |
| `i` | Unicode 简单折叠 | 与 JS 细节有差 | 保留 `(?i)`，把 `ſ`/`K` 之类的差异登记为偏差 |
| `u` | 码点模式 | — | 恒 `unicode(true)`；`u` 只影响代理对/量词的计数方式（登记偏差） |
| `g` / `y` | `lastIndex` 驱动 | 已实现 | 不动（`matcher_for`/`exec` 层） |

### 9.4 明确不支持（构造期抛 `SyntaxError`，并在文档列明）

- 反向引用 `\1`…`\9` / `\k<name>`；
- 前瞻/后顾 `(?=)` `(?!)` `(?<=)` `(?<!)`；
- 命名捕获 `(?<name>…)`（ES2018，后版本）；
- `\p{…}` / `\P{…}`（ES2018，后版本）；
- 模式中出现代理位码元（`\uD800`、WTF-8 主串中的孤立代理无法交给 `regex`）——
  构造期报错或按文档登记的偏差处理，二者择一，**不能静默误匹配**；
- 超出 `regex` 资源上限的模式：设 `size_limit` / `nest_limit`，超限报 SyntaxError
  而不是 panic（`AGENTS.md` §5.1：崩溃优先于失败）。

### 9.5 引擎集成

1. `RegExpObject::compiled` 从 `Option<Regex>` 改为 `Regex`；
   `RegExpObject::new` 返回 `Result`，构造失败抛 **SyntaxError**；
2. 正则字面量在**编译期**校验（Early Error）：`lower_regexp_literal` 调 `translate`，
   失败转编译诊断；
3. `src/builtins/regexp.rs:48` 的 "pattern … is not supported by this engine" 路径删除；
4. `match_array` / `regexp_split` / `regexp_replace` / `match_all_matches` 不需改语义，
   但 `matcher_for` 每次 clone `Regex` 的成本在 B7 内评估（可先按 pattern 缓存）。

### 9.6 测试与入册

- 新增 `tests/features/regexp.rs`：翻译表逐行一个断言（模式+标志+输入+期望），
  `m`/`s`/`u` 的偏差用带注释的"已知偏差"断言钉住，防止无声漂移。
- 入册顺序：
  1. `language/literals/regexp`（238）——语法层，先入；
  2. `built-ins/RegExp`（1879）——定向跑，通过率 ≥50% 且 0 crash 后从 `Deferred`
     转 `Include`，同批更新 `docs/phase2-status.tsv`；
  3. `built-ins/RegExpStringIteratorPrototype`（若有）按版本判定。
- 入册判据按 `docs/es6-conformance-phase2.md` §3、§6.7；标签匹配注意
  `starts_with`/`contains` 的宽松陷阱（`"Array.prototype.flatMap".contains("Map")`）。

### 9.7 验收

```
/./.test("a") === true
/[^a]/.test("b") === true
/\D/.test("x") === true
new RegExp("[")  → SyntaxError
/\s/.test("\uFEFF") === true
/\d/.test("٥") === false
/^b$/m.test("a\nb") === true
```

数字：RegExp 套件从 0（未入册）到有分母；全量其余套件逐套件无回退；护栏 0/0/0。

---

## 10. B8：数字格式化精确化

`src/vm/convert.rs:478-486` 的 `half_up`（`(x*f + 0.5).floor()/f`）在 f64 上做十进制
进位，超过 ~15 位有效数字必错。改为**精确十进制**：

1. 从 `f64` 的 `(mantissa, exponent)` 生成精确十进制数字串（小整数运算即可，
   不引 BigInt 依赖）；
2. `toFixed`：取 `f` 位，按规范"两个候选里取较大 n"（half-up），再补零；
   `|x| ≥ 1e21` 走 `ToString`；
3. `toExponential` / `toPrecision`：同上，指数格式按规范（`e+0`、无前导零，指数 ≥21 时也照写）；
4. `toString(radix)` 的整数部分保持现有实现，小数部分若仍用近似，一并改精确；
5. 单测矩阵：`0.5`、`1.005`、`2.5`、`1e21`、`1e-7`、`-0`、`5e-324`，
   位数 0/1/17/100（越界仍是 RangeError）。

验收：`(1.23456).toExponential(17)`、`(123.456).toPrecision(2)`、
`(0.5).toFixed(0) === "1"`（Node 对照）；`built-ins/Number` 定向改善。

---

## 11. B9：剩余内建语义

按根因拆成独立提交（每项都可单独回退）：

1. **Symbol**：`Symbol.prototype.toString/valueOf/description` 的 `thisSymbolValue`
   与 `@@toStringTag` 描述符（应可写可配置，delete 后 `Object.prototype.toString`
   不再返回 `[object Symbol]`）。
2. **`ToObject` 缺失**：`Object.defineProperties` / `Object.create` 的属性参数
   （`src/builtins/object.rs:351-368`、`src/vm/exec.rs:1245-1250`）先 `ToObject`。
3. **`Array.prototype[Symbol.unscopables]`**：补对象（ES2015 内建，`with` 虽不做，
   但该属性本身可观测）。
4. **Proxy 不变量**：`defineProperty`/`deleteProperty`/`getOwnPropertyDescriptor`
   三个 trap 的返回值校验（不可配置属性、目标不存在等），按 9.5.х 逐条补。
5. **Promise**：thenable 解析同源 thenable 的死循环/多次 resolve 路径。
6. **`yield*`**：`return`/`throw` 违规处理（与 B2 的 `IteratorClose` 共用实现，
   建议 B2 之后再做）。
7. **TypedArray**：`copyWithin` 等把 detached-buffer 检查移到参数转换之后
   （`src/vm/exotic/typedarray.rs:968`）；补 detached 视图的 `buffer` getter 行为。
8. **class 边界**：`super[super()]`、`this` 检查顺序。
9. **`getOwnPropertyDescriptors`**：返回对象的原型（ES2017 特性，低优先，但既然实现了就修正）。

---

## 12. 验证与回退纪律（每批都适用）

```powershell
cargo build --release
cargo test --release --lib
cargo test --release --test features
cargo test --release --test guards
cargo test --release --test bytecode_dump
pwsh -File scripts/phase2-status.ps1        # 三级 + 全量 + 逐套件对比
```

- 判据是**失败数不增**（逐套件），不是通过数不减；范围收缩单独标注（`AGENTS.md` §5.4）。
- 同时看四个数：头条、护栏三计数、墙钟、范围。
- 数字不手改；只有确实改变了通过率才 `--update` 刷新快照并同步 `README`/`PROJECT`。
- 墙钟 > 2× 基线：按 C5/C6 的先例保留制品、复测两次，不得直接用一次离群值下结论。
- 崩溃优先于失败：任何"模式/长度 → 大分配"路径（B7 的 `size_limit`、
  B8 的位数、B6 的 `from_units`）先给受控错误。
- 一批一提交；结构移动与语义变化分开；`feat/regexp: …`、`refactor: …` 风格。

---

## 13. 明确不做 / 后置

- 自研正则引擎（决策已定：Rust `regex` + 翻译层）；
- 用 lookaround 补 `m` 的行终止符语义（Rust `regex` 无 lookaround，登记偏差替代）；
- ES2018+ 的正则特性（命名组、`\p{}`、`s` 之外的 flag）；
- 双表示兼容层（`Value::String` 新旧并存）、`Value` 上保留"近似转换"入口；
- NaN-boxing、JIT、分代/并发 GC、并行 test262；
- `eval`、`with`、动态 `Function`、模块加载。
