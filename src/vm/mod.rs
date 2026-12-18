pub mod iterator;
pub(crate) mod native_hosts;
pub(crate) mod exec;
pub(crate) mod gc;
pub use gc::Heap;
pub(crate) mod runtime_ops;
pub(crate) mod convert;
pub(crate) mod algorithms;
pub(crate) mod exotic;
pub(crate) mod native;
pub(crate) mod symbols;
pub mod atom;
pub mod object;
pub mod property;
pub(crate) mod shape;
pub mod prototype;
pub(crate) mod proxy;
pub(crate) mod realm;
pub(crate) mod trace;
pub(crate) mod utf16;
pub mod wtf8;
pub mod regex_translate;
pub(crate) mod regexp_flags;
pub mod value;

pub use object::{
    ArrayObject, FunctionObject, JSObject, NativeFunctionObject, OrdinaryObject, new_array_object,
    new_array_object_from_vec, new_function_object, new_ordinary_object,
};
pub use property::{ObjectKind, PropertyDescriptor, PropertyKey};
pub use value::Value;

use crate::vm::gc::{Gc, Object};

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::vm::object::{PromiseObject, PromiseReaction, PromiseState};
use crate::vm::runtime_ops::RuntimeOps;
use crate::vm::iterator::iterator_symbol_key;
use crate::bytecode::{
    Constant, FunctionCode, Instr, Module, Operand, Primitive, Register,
};

/// The shared, mutable cell a **captured** local binding lives in.
///
/// A closure captures the cell, never the value: both the defining frame and
/// every closure that captured it read and write the same `Rc`, which is what
/// makes `function counter() { let c = 0; return () => ++c; }` count instead of
/// answering the frozen creation-time snapshot. `None` is the uninitialised
/// (dead-zone) state; reads through the environment then raise, writes other
/// than the declaration's are refused by the compiler.
///
/// It is deliberately **not** a heap object: cells are VM bookkeeping (frames,
/// function objects, suspended generator frames), never reachable from JS, and
/// the collector reaches them through the `Trace` impls on exactly those
/// containers — `vm/trace.rs` and `vm/object.rs`.
pub type EnvCell = Rc<RefCell<Option<Value>>>;

/// A fresh cell holding `value` (`None` for the uninitialised state).
pub(crate) fn new_env_cell(value: Option<Value>) -> EnvCell {
    Rc::new(RefCell::new(value))
}

/// Size of the pre-allocated value stack. Slots are addressed directly, so the
/// whole frame area is materialized up front (it used to be a tiny 4 KiB stack,
/// which deep programs overflowed instantly).
const STACK_MAX: usize = 1 << 18;

/// Maximum JS call depth. Exceeding it raises `RangeError: Maximum call stack
/// size exceeded` instead of exhausting host memory.
const MAX_CALL_DEPTH: usize = 512;

/// Default instruction budget for a `run`. A runaway `while` loop therefore
/// reports an error instead of spinning forever. `None` disables the budget.
pub const DEFAULT_STEP_LIMIT: u64 = 20_000_000;

/// 取数工具：把 trace 写进**文件**（`File` 的写是无缓冲的系统调用），
/// 所以进程被 SIGABRT（栈溢出）杀掉时输出**不会丢行**。
///
/// 这不是可选的洁癖：`eprintln!` + abort 会**截断也会丢行**，本项目已经栽过三次
/// （`docs/archive/deep-arch-log.md` §24.1 / §38.1 / §41.3，其中 §38 那次据此得出了
/// 错误结论并排查了两轮）。另外 `cargo test` 会捕获通过的测试的 stderr
/// （§24.1），所以 `eprintln!` 还必须配 `--nocapture`。
///
/// 用 `BIUJS_TRACE=<path>` 打开；不开时只有一次 `OnceLock` 的原子读。
fn vm_trace<F: FnOnce(&mut std::fs::File)>(f: F) {
    vm_trace_with(false, f)
}

/// 同上，但只在 `BIUJS_TRACE_STEPS` 也打开时写。
///
/// 分成两个开关是实测需要：逐条指令那一行在 526 条 feature 上就是 63629 行、
/// 在一个 test262 分片上是**千万行**量级 —— 与探针混在同一个开关里，
/// 想在全量上量一把尺子就得先写几个 GB 的步骤日志。探针本身只在命中时才写，
/// 所以"全量 + 探针"是廉价的，"全量 + 逐条"才是贵的。
fn vm_trace_steps<F: FnOnce(&mut std::fs::File)>(f: F) {
    vm_trace_with(true, f)
}

fn vm_trace_with<F: FnOnce(&mut std::fs::File)>(steps: bool, f: F) {
    static TRACE: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> =
        std::sync::OnceLock::new();
    // 逐条那个开关**必须**也只读一次：它在 `step` 里被问了几百万次，
    // 而 `env::var_os` 每次都要走一遍环境表 + 加锁 —— 实测让 `language/statements`
    // 整个慢 29%（70s → 90s），连带把两条"又分配又死循环"的用例从"撞内存上限"
    // 推到"撞墙钟"（护栏 7/0/22 → 11/0/18，见 §44.3）。一次 `OnceLock` 读是纳秒级。
    static STEPS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let slot = TRACE.get_or_init(|| {
        std::env::var("BIUJS_TRACE")
            .ok()
            .map(|p| std::sync::Mutex::new(std::fs::File::create(p).expect("open trace file")))
    });
    if steps
        && !*STEPS.get_or_init(|| std::env::var_os("BIUJS_TRACE_STEPS").is_some())
    {
        return;
    }
    if let Some(m) = slot {
        if let Ok(mut file) = m.lock() {
            f(&mut file);
        }
    }
}

/// How many instructions may pass between two polls of the wall-clock and
/// memory guards. `Instant::now()` costs orders of magnitude more than a
/// bytecode step, so polling every step would tax every test; a runaway loop
/// still gets stopped after at most this many instructions.
const GUARD_CHECK_INTERVAL: u64 = 4096;

/// Set by a host-side allocation hook when a soft memory budget is crossed.
///
/// The engine never aborts the process on its own: a `GlobalAlloc` cannot
/// report failure, so the runner installs an allocator that *flags* the
/// overshoot and the VM turns the flag into an ordinary `RangeError` for the
/// running test (`VM::run` clears it on entry, so one bad test cannot poison
/// the next). Without this, a runaway allocation either got killed by the
/// OS/`ulimit` — losing the whole run's results — or paged the machine.
static MEMORY_PRESSURE: AtomicBool = AtomicBool::new(false);

/// Flag that the host's memory budget has been crossed (see `MEMORY_PRESSURE`).
pub fn note_memory_pressure() {
    MEMORY_PRESSURE.store(true, Ordering::Relaxed);
}

/// Whether the host reported memory pressure since the current `run` started.
pub fn memory_pressure() -> bool {
    MEMORY_PRESSURE.load(Ordering::Relaxed)
}

/// Clear the memory-pressure flag. `VM::run` does this on entry.
pub fn clear_memory_pressure() {
    MEMORY_PRESSURE.store(false, Ordering::Relaxed);
}

/// Which guard ended the current `run`.
///
/// The answer is *sticky*: once the clock or the heap budget is spent, every
/// later instruction fails with the same error instead of re-evaluating the
/// guard. Otherwise a test that catches the guard's `RangeError` in JS — common
/// in test262, where `assert.throws` and `try/finally` abound — would keep
/// running (and, for the heap guard, keep allocating) until the *step* budget
/// ran out as well: the failure then names the wrong culprit, and a tiny budget
/// turned a 0.3 s suite into a multi-minute one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GuardFired {
    Timeout,
    Memory,
}

impl GuardFired {
    fn message(self, budget: Option<Duration>) -> String {
        match self {
            GuardFired::Timeout => format!(
                "execution timeout exceeded after {} ms (possible infinite loop)",
                budget.map_or(0, |d| d.as_millis())
            ),
            GuardFired::Memory => {
                "memory budget exceeded (possible runaway allocation)".to_string()
            }
        }
    }
}

/// Prefix of the synthetic name given to bound-function wrappers.
const BOUND_PREFIX: &str = "__bound__";

/// Prefix of the synthetic name given to the `revoke` function of
/// `Proxy.revocable`. The id after it indexes [`VM::revocable_proxies`]: the
/// function has to know *which* proxy it revokes, and a native's only state is
/// its name.
const REVOKE_PREFIX: &str = "__revoke__";

/// Whether an operand denotes a writable storage location.
fn is_addressable(operand: Operand) -> bool {
    matches!(operand, Operand::Register(_) | Operand::Stack(_))
}

/// Whether `val` is a string primitive or a String wrapper object.
///
/// `Array.prototype.indexOf.call(value, …)` and `value.indexOf(…)` reach the
/// same dispatch site, so the string case has to be told apart: strings use
/// substring search, arrays use per-element comparison.
fn receiver_is_string(val: &Value) -> bool {
    match val {
        Value::String(_) => true,
        Value::Object(obj_ref) => {
            obj_ref.borrow().kind() == crate::vm::property::ObjectKind::String
        }
        _ => false,
    }
}



/// JavaScript Virtual Machine
///
/// Executes bytecode modules produced by the Compiler.
/// Ported from evalit's register-based VM with JS-specific Value semantics.
pub struct VM {
    state: State,
    /// 宿主能力（console / 测试 hook）；语言 VM 只经此接口接触外部环境。
    host: Box<dyn crate::host::Host>,
    /// `GetTemplateObject` 的缓存：下标是**调用点**的 site id。
    ///
    /// 规范要求同一个站点每次求值都得到**同一个**（已冻结的）模板对象，
    /// 所以缓存活在 VM 上、按 `run` 重置（一个 module 一套 site id）。
    template_objects: Vec<Option<Value>>,
    /// Live generator objects, keyed by registry id. `gen.next()` is a native
    /// (`__gen_next__<id>`), so the resume path has to find the object here.
    generator_registry: HashMap<u64, Value>,
    next_generator_id: u64,
    /// The value the *current* resume supplied (`next(v)`), consumed by
    /// `Opcode::Yield` as the value of the `yield` expression.
    generator_send: Value,
    /// Set while a nested generator loop runs: `None` until the body suspends,
    /// then `Some(yielded value)`.
    generator_yielded: Option<Value>,
    /// Whether `generator_yielded` came from `YieldDelegate` and must be
    /// reported as an iterator result object instead of being re-wrapped.
    generator_yielded_raw: bool,
    /// Index of the `Yield` instruction that suspended the frame. Captured
    /// before the handler jumps past the last instruction, so the resume path
    /// can continue at `pc + 1`.
    generator_yield_pc: usize,
    /// Iterators opened by `yield*` in the frames currently running, innermost
    /// last. An abrupt completion of a generator closes everything it opened.
    delegate_stack: Vec<Value>,
    /// 本次运行所用模块的**每函数描述**（`FunctionCode` 的副本）。
    ///
    /// 存在的理由：`make_capturing_function_object` / 函数源码查询需要
    /// "这个函数叫什么、几个形参"，而它们的调用点会经 `get_member` / `set_member` /
    /// `delete_member` 级联出去 —— 把 `module: &Module` 穿进那条链是一次几十处的扇出。
    /// 所以先留一份**运行期快照**：它的类型与 `Module::functions` 完全一致，
    /// 于是"按函数属性"只有一个类型、一种形状。
    ///
    /// **迁移中的中间态**：M2 让帧自己持有 `code: Rc<FunctionCode>` 之后，
    /// 这份快照就该删掉（那时 `self.code()` 读当前帧，不再需要 VM 级副本）。
    /// 见 `architecture-redesign.md` §3.4 / §4.10。
    current_code: Option<Vec<FunctionCode>>,
    /// Memoized `FunctionObject` per bytecode function id.
    ///
    /// 每个 bytecode 函数的源码（`Function.prototype.toString` 用）。
    /// 单独放 VM 上而不是 FunctionObject 里：Object 有 256 B 硬预算。
    function_sources: HashMap<u32, Rc<str>>,
    /// Instruction budget for the current run (`None` = unlimited).
    step_limit: Option<u64>,
    /// Instructions executed so far in the current run.
    steps: u64,
    /// Wall-clock budget for the current run (`None` = unlimited).
    timeout: Option<Duration>,
    /// Instant the current run must finish by (`None` = no clock guard).
    deadline: Option<Instant>,
    /// Step count at which the clock / memory guards are polled next.
    next_guard_check: u64,
    /// Sticky guard failure for the current run (see `GuardFired`).
    guard_fired: Option<GuardFired>,
    /// Set while a generator's *parameter* prologue runs eagerly (see
    /// `create_generator`): `Opcode::PrologueEnd` then parks the frame and stops
    /// the nested loop instead of being a no-op.
    running_generator_prologue: bool,
    /// Bound functions created by `Function.prototype.bind`, keyed by a
    /// synthetic id that is embedded in the wrapper's name.
    bound_functions: HashMap<u32, BoundFunction>,
    next_bound_id: u32,
    /// The proxy each `revoke` function of `Proxy.revocable` belongs to, keyed
    /// by the id embedded in the function's synthetic name.
    revocable_proxies: HashMap<u32, Value>,
    next_revoke_id: u32,
    /// Control-stack depth of the caller for each frame driven by
    /// `invoke_with_new_target` / `invoke_construct` (Rust-driven calls: native
    /// callbacks, `call`/`apply`, `new` from a native).    ///
    /// An exception raised inside such a frame must *not* be dispatched to a
    /// handler in the outer frame from within the nested loop: the native that
    /// requested the call (e.g. `Array.prototype.forEach`) has to see the error
    /// so it can abandon its own work. Records at or below the boundary are
    /// therefore turned back into `RuntimeError::Thrown` and propagated.
    invoke_boundaries: Vec<usize>,
    /// 宿主侧根栈（`docs/GC-DESIGN.md` §6.2）。
    ///
    /// 收集器**看不见机器栈**，所以原生内建握在 Rust 局部变量里的 `Value`
    /// 必须显式登记到这里。持有 `Rc`（而不是内嵌值）是为了让 `Root` 守卫
    /// 不借任何东西 —— 否则一个存活的守卫会把整个 VM 锁住，native 就再也
    /// 调不了 `self.invoke(..)`。
    scope: std::rc::Rc<crate::vm::gc::Scope>,
    /// 对象堆（含 realm 原型表）。**声明在最后**，因此按字段声明顺序析构时
    /// heap 晚于 `state` / `builtins` 释放 —— 这是 `Gc` 句柄不悬垂的前提。
    heap: Heap,
}

impl VM {
    /// 替换宿主能力并重新安装其全局（嵌入 API；默认宿主见 `host::StdHost`）。
    pub fn with_host(mut self, host: Box<dyn crate::host::Host>) -> Self {
        self.host = host;
        self.host
            .as_ref()
            .install_globals(&mut self.heap, &mut self.state.globals.borrow_mut());
        self
    }

    /// builtins 侧的 `NativeEntry::Vm(f)` 入口需要直接分配/读取对象；
    /// 只暴露可变堆句柄，不暴露 VM 的其他内部状态。
    pub(crate) fn heap_mut(&mut self) -> &mut Heap {
        &mut self.heap
    }

    /// builtins 安装的唯一入口：VM 的构造与每次 `run` 都经这里。
    fn install_builtins(
        host: &dyn crate::host::Host,
        heap: &mut Heap,
        globals: &mut HashMap<PropertyKey, PropertyDescriptor>,
    ) {
        crate::builtins::install(globals, heap);
        host.install_globals(heap, globals);
    }

    /// 内建原型句柄：注册后必然存在；极端情况下退回 global object，避免
    /// 在 release 路径用 `unwrap` 把可恢复问题升级成 abort。
    /// 把完成方式寄存在当前帧（P5 frame-owned completion）。
    fn set_completion(&mut self, completion: crate::vm::object::FrameCompletion) {
        if let Some(frame) = self.state.frames.last_mut() {
            frame.completion = Some(completion);
        }
    }

    /// 取出当前帧的完成方式（finally 出口消费）。
    fn take_completion(&mut self) -> Option<crate::vm::object::FrameCompletion> {
        self.state.frames.last_mut()?.completion.take()
    }

    fn builtin_proto(&self, name: &'static str) -> Gc<Object> {
        // 注册后 prototype 表必然含所有内建原型；缺失只可能是安装流程被破坏。
        self.heap.realm().prototype(name).expect("built-in prototype installed")
    }

    /// Control-stack depth outside the innermost Rust-driven call frame, if any.
    fn invoke_boundary(&self) -> Option<usize> {
        self.invoke_boundaries.last().copied()
    }

    /// Run `f` with one `invoke_boundaries` entry and pop it on the way out.
    ///
    /// The entry is the exception dispatcher's frame boundary (P3 §3.6 后它
    /// 不再是 GC 闸门 —— 跨安全点的局部值一律显式入根)。It used to be
    /// pushed/popped by hand around fallible setup (`state.push` / `open_frame`);
    /// any early `?` there left the entry behind, which disabled collection for
    /// the rest of the run and made `handle_throw` use a stale boundary.
    ///
    /// The pop runs for both `Ok` and `Err`. A panic still aborts in release
    /// (`panic = "abort"`), so it cannot leak a half-collected heap.
    fn with_invoke_boundary<R>(&mut self, boundary: usize, f: impl FnOnce(&mut Self) -> R) -> R {
        // 0.2 收尾：真正的 Drop 型守卫。闭包里的 `?` / 早退 / panic unwind
        // 都绕不过 `drop`；深度互校顺带抓嵌套调用里多推少推一层。
        struct BoundaryGuard<'a> {
            vm: &'a mut VM,
            depth: usize,
        }
        impl Drop for BoundaryGuard<'_> {
            fn drop(&mut self) {
                debug_assert_eq!(
                    self.vm.invoke_boundaries.len(),
                    self.depth,
                    "invoke_boundaries 嵌套失衡"
                );
                self.vm.invoke_boundaries.pop();
            }
        }
        self.invoke_boundaries.push(boundary);
        let guard = BoundaryGuard {
            depth: self.invoke_boundaries.len(),
            vm: self,
        };
        // 通过守卫重新借用 VM，避免把 `&mut VM` 从守卫里移走。
        f(&mut *guard.vm)
    }

    /// 把一个 `Value` 登记为**宿主侧根**，返回 RAII 守卫。
    ///
    /// 收集器看不见机器栈，所以原生内建握在 Rust 局部变量里的 `Value`
    /// （跨一次"回调进 JS"仍然要用的那些）必须显式登记。守卫 `Drop` 时自动注销，
    /// 且不借任何东西（持 `Rc`），所以登记后照样能继续调 `self.invoke(..)`。
    fn root(&self, v: &Value) -> crate::vm::gc::Root {
        std::rc::Rc::clone(&self.scope).root_value(v)
    }

    /// 一次登记多个 `Value`（例如原生留在本地的快照）。
    fn root_all(&self, vs: &[Value]) -> crate::vm::gc::Roots {
        std::rc::Rc::clone(&self.scope).root_all(vs)
    }

    /// 一个**可增长**的根组：原生边算边累积时，每产出一个值就 `push` 一次。
    fn roots(&self) -> crate::vm::gc::Roots {
        std::rc::Rc::clone(&self.scope).root_all(&[])
    }

    /// Whether `val` carries the `length` + integer-key shape the
    /// `Array.prototype` methods operate on (real arrays, array-likes, string
    /// wrappers). Strings are excluded: they use substring search.
    fn receiver_is_array_like(&mut self, val: &Value) -> bool {
        if receiver_is_string(val) {
            return false;
        }
        // Primitive receivers count too: they are boxed by ToObject, and the
        // wrapper's prototype may carry the `length` *and* the index properties
        // (`Boolean.prototype.length = 1` is exactly how
        // `Array.prototype.reduce.call(false, cb, 1)` is set up to have one
        // element).
        let boxed;
        let target = match val {
            Value::Object(_) => val,
            Value::Undefined | Value::Null => return false,
            other => {
                boxed = crate::vm::convert::to_object(&mut self.heap, other).ok();
                match &boxed {
                    Some(value) => value,
                    None => return false,
                }
            }
        };
        match target {
            Value::Object(obj_ref) => crate::vm::prototype::internal_has_property(
                *obj_ref,
                &PropertyKey::well_known("length").expect("well-known name"),
            )
            .unwrap_or(false),
            _ => false,
        }
    }
}

/// Result of `Function.prototype.bind`: a target plus the pre-bound `this` and
/// leading arguments.
struct BoundFunction {
    target: Value,
    this_arg: Value,
    bound_args: Vec<Value>,
}

/// 一帧是怎么开的：`[[Call]]` 还是 `[[Construct]]`。
///
/// 差别只有四处，见 [`Self::drive_bytecode_frame`] 的说明。把"哪种模式"做成枚举
/// （而不是再抄一份 100 行的驱动代码）就是 P1 的目的。
pub(crate) enum FrameMode {
    Call {
        /// 传进来的 `this`（绑定函数/箭头函数解析之后的）。
        this_val: Value,
        /// 箭头函数捕获的 `new.target`（ES 9.2.2）。
        captured_new_target: Option<Value>,
        /// `super(...)` 带来的显式 `new.target`。
        new_target_override: Option<Value>,
    },
    Construct {
        /// 新建的实例，也就是构造器的 `this`。
        new_obj: Value,
        /// 帧的函数对象与 `new.target`（`Reflect.construct` 的第三个参数）。
        new_target: Value,
    },
}

/// 一次 `[[Call]]` 的结果（P1-2c，见 `docs/archive/interpreter-refactor.md` §3.3.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    /// 帧已压好（`open_frame` 做过）：**回到分派循环**去跑被调方。
    ///
    /// 普通调用走这一条 —— 所以它不能变成"起一层嵌套 `step` 循环"：这些 opcode
    /// 的 arm 里 `drive_bytecode_frame` 出现 0 次就是为了这个。
    Entered,
    /// 这条指令已经算完（代理陷阱 / 原生 / 生成器 / async：这些都必须重入）。
    /// 结果已由 `enter_call` 写进 `dst`。
    Done,
}

/// 参数从哪来。**这是统一调用路径时最容易忽略、也最要命的一半**（§3.3.4）。
#[derive(Debug, Clone, Copy)]
pub(crate) enum CallArgs<'a> {
    /// 已在数据栈上：opcode 的内联路径。参数是 lowering 事先 `Push` 上去的，
    /// 帧按 `arg0 = [rbp-1]` 原地读，**开帧时一个都不能碰**。
    OnStack(usize),
    /// 同样留在栈上（`argc` 个），但调用方**已经备好一份收集好的副本**给重入分支用。
    ///
    /// `CallMethod` 需要这个：它把每个参数按对象形态交给内建层（内建层按
    /// `Value::Object` 匹配），而装箱不能发生在"帧原地读"的那条路上。
    OnStackWithCopy { argc: usize, args: &'a [Value] },
    /// 已经收集成切片（`invoke` / 原生回调 / 代理陷阱转发）。`invoke` 侧改道到这里
    /// 时才会有调用点。
    #[allow(dead_code)]
    Collected(&'a [Value]),
}

/// 一个可调用体的种类（P1-2a）。判定的**唯一**出口是 [`VM::callee_kind`]。
///
/// 以前"是不是原生 / 代理 / 生成器 / async"这套判断散在 `invoke_with_new_target`、
/// `CallEx`、`CallMethod`、`New`、`Call` 五处，**每处写法还不一样**。B45（代理可调用）
/// 与 B46（`Reflect.construct` 的 `new.target`）之所以要在好几处分别接线，就是从这些
/// 分叉漏出去的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CalleeKind {
    /// 代理：`[[Call]]`/`[[Construct]]` 由陷阱决定（ES 10.5.12）。
    Proxy,
    /// 原生内建（含绑定函数：它们的名字带 `__bound__` 前缀），按名字分发。
    Native,
    /// 生成器函数：调用只造迭代器、不跑函数体，而且**不是构造器**。
    Generator,
    /// `async` 函数：调用答一个 promise。
    Async,
    /// 普通字节码函数。
    Bytecode,
    /// 不可调用。
    NotCallable,
}

impl VM {
    pub fn new() -> Self {
        // 堆先建：`state` / `builtins` 的构造都要往里分配对象。
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        Self::install_builtins(
            &crate::host::StdHost,
            &mut heap,
            &mut state.globals.borrow_mut(),
        );
        // `globalThis.globalThis === globalThis`, as in every host.
        state
            .globals
            .borrow_mut()
            .insert(
                PropertyKey::intern(&mut heap, "globalThis"),
                crate::vm::convert::method_descriptor(state.global_object.clone()),
            );
        // The global object is an ordinary object with `Object.prototype` as its
        // prototype, not a bare property bag.
        state.set_global_prototype(heap.realm().prototype("Object").expect("Object.prototype installed"));
        Self {
            state,
            host: Box::new(crate::host::StdHost),
            template_objects: Vec::new(),
            generator_registry: HashMap::new(),
            next_generator_id: 0,
            generator_send: Value::Undefined,
            generator_yielded: None,
            generator_yielded_raw: false,
            generator_yield_pc: 0,
            delegate_stack: Vec::new(),
            current_code: None,
            function_sources: HashMap::new(),
            step_limit: Some(DEFAULT_STEP_LIMIT),
            steps: 0,
            timeout: None,
            deadline: None,
            next_guard_check: GUARD_CHECK_INTERVAL,
            guard_fired: None,
            running_generator_prologue: false,
            bound_functions: HashMap::new(),
            next_bound_id: 0,
            revocable_proxies: HashMap::new(),
            next_revoke_id: 0,
            invoke_boundaries: Vec::new(),
            scope: std::rc::Rc::new(crate::vm::gc::Scope::new()),
            heap,
        }
    }

    /// test262 runner 专用：换用会安装 `$262` 的测试宿主。
    pub fn with_test_hosts(self) -> Self {
        self.with_host(Box::new(crate::host::Test262Host))
    }

    /// Builder-style override of the instruction budget.
    ///
    /// A budget turns a runaway loop (usually an engine bug) into a
    /// `RangeError` instead of an unbounded spin.
    pub fn with_step_limit(mut self, limit: Option<u64>) -> Self {
        self.step_limit = limit;
        self
    }

    /// Builder-style override of the wall-clock budget.
    ///
    /// A *counted* budget (steps) and a *timed* one catch different runaways:
    /// a loop that is slow because each iteration does real work still burns
    /// steps fast, but a test that blocks in a long native routine does not.
    /// This is the guard a test harness needs — without it a hung test simply
    /// never returns and the whole run has to be killed by hand.
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Execute a bytecode module and return the result
    pub fn run(&mut self, module: &Module) -> Result<Value, RuntimeError> {
        // 换 realm：整个 `State` 换成新的（堆不换，它归 VM）。
        self.state = State::new(&mut self.heap);
        self.function_sources.clear();
        self.current_code = Some(module.functions.clone());
        self.bound_functions.clear();
        self.next_bound_id = 0;
        // Same reason as above: a revoked proxy from the previous run must not
        // survive into the next one.
        self.revocable_proxies.clear();
        self.next_revoke_id = 0;
        self.invoke_boundaries.clear();
        // Everything else a run *touches* has to be reset too, or a reused VM
        // carries the previous program across. These five were the leak: the
        // registries hold every iterator / generator the program made, so a host
        // that reuses one VM (which the contract says it may) accumulated the
        // whole object graph of every run — measured as a shard that could not
        // finish under a 1 GiB `ulimit`, and as *different results* when the
        // runner was switched to reuse (15972 → 14002 passing).
        // Site ids belong to the module, so the cache is per `run` as well.
        self.template_objects.clear();
        self.generator_registry.clear();
        self.next_generator_id = 0;
        self.generator_send = Value::Undefined;
        self.generator_yielded = None;
        self.generator_yielded_raw = false;
        self.generator_yield_pc = 0;
        self.delegate_stack.clear();
        // A prologue that was interrupted left this set; the next program's
        // first generator would then stop at its own `PrologueEnd`.
        self.running_generator_prologue = false;
        self.steps = 0;
        self.next_guard_check = GUARD_CHECK_INTERVAL;
        self.guard_fired = None;
        // The clock guard is armed per `run`, not per `VM`: a host reuses the
        // VM across tests, and each test should get the full budget.
        self.deadline = self.timeout.map(|budget| Instant::now() + budget);
        // A flag left over from `run` *preparation* (harness setup, the previous
        // test's teardown) must not be blamed on the program about to run.
        clear_memory_pressure();
        // Re-register builtins into the fresh state
        Self::install_builtins(
            self.host.as_ref(),
            &mut self.heap,
            &mut self.state.globals.borrow_mut(),
        );
        self.state
            .globals
            .borrow_mut()
            .insert(
                PropertyKey::intern(&mut self.heap, "globalThis"),
                crate::vm::convert::method_descriptor(self.state.global_object.clone()),
            );
        self.state.set_global_prototype(self.builtin_proto("Object"));
        let object_proto = self.builtin_proto("Object");
        self.host.as_ref().install_test_globals(
            &mut self.heap,
            &mut self.state.globals.borrow_mut(),
            object_proto,
        );

        // **顶层脚本也是一个帧**（`architecture-redesign.md` §4.3 陷阱 5）。
        // 这条不是锦上添花：`pc` 现在住在 `Frame` 里，如果脚本没有帧，`pc` 就没有
        // 唯一的家 —— 于是"读 pc / 写 pc"会分叉成两条路径，正是本次深改要消灭的东西。
        // 顺带把"最外层"这个概念从"控制栈空不空"变成 `frames.len() == 1`，
        // 与 `PushC`/`PopC` 在控制栈上的簿记彻底分开。
        self.state.open_script_frame()?;

        while self.step(module)? {}

        // Promises settle through jobs, and there is no event loop: the end of
        // the top-level run is the point where the microtask queue drains.
        self.run_promise_jobs(module)?;

        // If we run out of instructions, return Rv
        Ok(self
            .state
            .get_register(Register::Rv)
            .unwrap_or(Value::Undefined))
    }

    /// Read a global by name from the state left behind by the last `run`.
    ///
    /// The state (and so every `var` / function declaration the program made) is
    /// reset at the *start* of a run, so after `run` returns this reflects the
    /// program that just finished — including mutations the drained microtask
    /// queue performed. That is how a host observes an async outcome: the test
    /// records it in a global, then the host reads that global.
    /// 把一个属性名驻留成 [`PropertyKey`]。
    ///
    /// 宿主嵌入时读对象属性需要它（`PropertyKey` 是驻留 id，不能凭空构造）；
    /// 常用名（`length` / `next` / …）走静态表，不需要这个调用。
    pub fn property_key(&mut self, name: &str) -> PropertyKey {
        PropertyKey::intern(&mut self.heap, name)
    }

    pub fn global(&self, name: &str) -> Option<Value> {
        // 只读查找：名字没驻留过就不在表里，顺带避免把宿主的任意查询灌进驻留表。
        let atom = self.heap.lookup(name)?;
        self.state
            .globals
            .borrow()
            .get(&PropertyKey::Str(atom))
            .map(|descriptor| descriptor.value.clone())
    }

/// Drain the cells pushed by `ClosureVar` for the function object being
    /// created, in the order the lowering emitted them.
    ///
    /// The pending stack is **separate** from the environment: draining it never
    /// touches the frame's own cells or the ones it inherited (see
    /// [`State::pending_captured`]).
    fn take_pending_captured_vars(&mut self) -> Vec<(u32, EnvCell)> {
        std::mem::take(&mut self.state.pending_captured)
    }

    /// A fresh (never memoized) function object carrying `captured_vars`.
    ///
    /// Only used when a `function` expression actually captures something: the
    /// 声明的规范对象由入口的 `MakeFuncObj` 建立，这里的对象只服务于
    /// 单次求值，不能承载跨求值的
    /// captures.
    /// 当前帧正在执行的函数 id（局部 pc 的坐标）。
    fn current_func_id(&self) -> u32 {
        self.state.frames.last().map_or(0, |f| f.func_id)
    }

    /// 本次运行的每函数描述（`FunctionCode` 的运行期快照，见 `current_code`）。
    fn code(&self, func_id: u32) -> Option<&FunctionCode> {
        self.current_code.as_ref()?.get(func_id as usize)
    }

    /// 当前帧所属函数是否严格代码。严格性属于**函数**（自身 directive 或继承），
    /// 编译期写进 `FnFlags.strict`，不再由整个模块共用一个 bool（P2 §2.1）。
    fn current_strict(&self) -> bool {
        // 顶层脚本帧的 `func` 是 `Undefined`（`open_script_frame`），但它就是
        // main（func_id 0）—— 顶层 directive 写在它的 `FnFlags.strict` 上。
        let id = self.current_function_id().unwrap_or(0);
        self.code(id).is_some_and(|block| block.flags.strict)
    }

    fn make_capturing_function_object(
        &mut self,
        func_id: u32,
        captured_vars: Vec<(u32, EnvCell)>,
    ) -> Value {
        let (name, arity, source, is_method, is_generator) = self
            .code(func_id)
            .map(|block| {
                (
                    block.name.clone(),
                    block.arity,
                    block.source.clone(),
                    block.flags.method,
                    block.flags.generator,
                )
            })
            .unwrap_or_default();
        if !source.is_empty() {
            self.function_sources.insert(func_id, Rc::from(source));
        }
        let obj =
            crate::vm::object::new_function_object(&mut self.heap, func_id, &name, arity, is_method, is_generator);
        if let Value::Object(ref obj_ref) = obj {
            let mut borrowed = obj_ref.borrow_mut();
            // Generator functions are instances of %GeneratorFunction%, not
            // plain Function.prototype children.
            let function_proto = if is_generator {
                self.heap
                    .realm()
                    .prototype("GeneratorFunctionPrototype")
                    .unwrap_or_else(|| self.builtin_proto("Function"))
            } else {
                self.builtin_proto("Function")
            };
            borrowed.set_prototype(Some(function_proto));
            if let Some(func_obj) = borrowed.as_function_mut() {
                func_obj.captured_vars = captured_vars;
            }
        }
        obj
    }

/// ES `SetFunctionName(fn, name)` — redefine the `name` own property
    /// `{ writable: false, enumerable: false, configurable: true }`.
    ///
    /// Only functions and classes have a `name` to set, and the lowering emits
    /// this instruction only for the anonymous function/class forms, so anything
    /// else is left untouched. Redefinition is legal because the spec makes
    /// `name` configurable — that is what lets `SetFunctionName` work at all.
    fn set_function_name(&mut self, func: &Value, name: &str) {
        let obj_val = func.clone();
        if let Value::Object(obj_ref) = obj_val {
            let key = PropertyKey::well_known("name").expect("well-known name");
            // ES 19.2.4.2 step 5–6: an own `name` that the object already
            // carries wins over the inferred one — `class { static name() {} }`
            // keeps the method, it is *not* renamed to the binding it lands in.
            //
            // Every function/class is created with an own `name` of `""` (the
            // placeholder an anonymous form shows until `NamedEvaluation` runs),
            // so "own property present" alone cannot be the test; that empty
            // placeholder is exactly what this instruction exists to replace.
            {
                let borrowed = obj_ref.borrow();
                if borrowed.kind() != ObjectKind::Function {
                    return;
                }
                if let Some(desc) = borrowed.property_get(&key) {
                    let is_placeholder =
                        matches!(&desc.value, Value::String(text) if text.is_empty());
                    if !is_placeholder {
                        return;
                    }
                }
            }
            obj_ref
                .borrow_mut()
                .define_property(
                    &mut self.heap,
                    key,
                    PropertyDescriptor {
                        value: Value::string(name),
                        writable: false,
                        enumerable: false,
                        configurable: true,
                        getter: None,
                        setter: None,
                    },
                )
                .ok();
        }
    }

    /// Coerce a value that is about to be used as an object into a `Value::Object`
    /// where possible (currently: bare function references).
/// Snapshot of an array-like receiver's elements (arrays and strings).
    fn array_like_elements(&self, val: &Value) -> Option<Vec<Value>> {
        match val {
            Value::Object(obj_ref) => {
                if let Some(arr) = obj_ref.borrow().as_array() {
                    return Some(
                        (0..arr.len())
                            .map(|i| arr.get(i).cloned().unwrap_or(Value::Undefined))
                            .collect(),
                    );
                }
                // A TypedArray view: its `length` is a *prototype getter*, so
                // reading it as an own property (what the array-like path below
                // does) answers `undefined`, and iterating a view yielded
                // nothing at all — `[...new Uint8Array([1,2,3])]` was `[]`.
                if let Some(view) = obj_ref
                    .borrow().as_typed_array()
                {
                    return Some((0..view.length).map(|i| view.get_element(i)).collect());
                }
                // Generic array-like: `length` plus integer-keyed properties.
                // `Array.prototype.every.call({length:2, 0:'a', 1:'b'}, …)` and
                // friends rely on this; it is the spec's ListFromLength path.
                let borrowed = obj_ref.borrow();
                let len_desc = borrowed.property_get(&PropertyKey::well_known("length").expect("well-known name"))?;
                let len = len_desc.value.to_number_primitive();
                if !len.is_finite() || len < 0.0 {
                    return None;
                }
                let len = len.min((1u64 << 24) as f64) as usize;
                Some(
                    (0..len)
                        .map(|i| {
                            // 下标受 2^24 上限约束 ⇒ 一定落在 `Index` 范围，不需要堆。
                            borrowed
                                .property_get(&PropertyKey::from_index(i as u32))
                                .map(|d| d.value)
                                .unwrap_or(Value::Undefined)
                        })
                        .collect(),
                )
            }
            Value::String(s) => Some({
                    let units: Vec<u16> = s.units().collect();
                    let mut chars = Vec::new();
                    let mut i = 0;
                    while i < units.len() {
                        if (0xD800..=0xDBFF).contains(&units[i])
                            && i + 1 < units.len()
                            && (0xDC00..=0xDFFF).contains(&units[i + 1])
                        {
                            chars.push(Value::string_from_units(&[units[i], units[i + 1]]));
                            i += 2;
                        } else {
                            chars.push(Value::string_from_units(&[units[i]]));
                            i += 1;
                        }
                    }
                    chars
                }),
            _ => None,
        }
    }

    /// Element list of an array-like receiver, hole-aware.
    ///
    /// `None` marks an index with no property: the ES callback methods skip
    /// holes rather than visiting `undefined`. Three details make the generic
    /// (`Array.prototype.filter.call(x, …)`) path work:
    ///
    /// * primitives are boxed first, so `filter.call(false, cb)` reads
    ///   `length`/`0` off `Boolean.prototype`;
    /// * `length` and the index keys are read through the prototype chain
    ///   (`[[Get]]`) — inherited array-like shapes are the norm in test262;
    /// * `length` goes through ToLength (clamped, non-negative).
    fn array_like_entries(
        &mut self,
        receiver: &Value,
        module: &Module,
    ) -> Result<Vec<Option<Value>>, RuntimeError> {
        // ToObject: a primitive receiver is boxed so its wrapper's prototype
        // supplies `length` and the index properties.
        let boxed = match receiver {
            Value::Object(_) => None,
            _ => Some(crate::vm::convert::to_object(&mut self.heap, receiver)?),
        };
        let target = boxed.as_ref().unwrap_or(receiver);

        let Value::Object(obj_ref) = target else {
            return Ok(Vec::new());
        };
        let obj = *obj_ref;
        // Fast path: a plain dense array (no holes, no accessor elements) — the
        // dense slots *are* the `[[Get]]` results, so the whole walk below can be
        // skipped. Holes/accessors fall through to the generic path.
        {
            let borrowed = obj_ref.borrow();
            if let Some(dense) = borrowed.as_array().and_then(|a| a.dense_elements()) {
                return Ok(dense.iter().cloned().map(Some).collect());
            }
        }
        // The full `[[Get]]`: `length` may live on the prototype chain *and* be
        // an accessor (`Array.prototype.indexOf.call(instance)` where the
        // constructor's prototype defines `get length()`). Reading it with
        // `internal_get` skipped the accessor, so those receivers looked
        // zero-length and every element was skipped.
        let len_value = self.get_member(target, &PropertyKey::well_known("length").expect("well-known name"), module)?;
        // ToLength: `length` 本身可以是带 `valueOf`/`toString` 的对象，转换必须
        // 走可重入的 RuntimeOps，不能在这里近似成 NaN。
        let len = RuntimeOps::new(self, module).to_number(&len_value)?;
        // Clamp negatives to 0 and cap the allocation, which keeps a bogus
        // `length` from trying to materialize billions of slots.
        if !len.is_finite() || len <= 0.0 {
            return Ok(Vec::new());
        }
        let len = (len.trunc() as u64).min(1u64 << 24) as usize;

        let mut entries: Vec<Option<Value>> = Vec::with_capacity(len);
        for i in 0..len {
            let key = PropertyKey::element(&mut self.heap, i as u64);
            let present = crate::vm::prototype::internal_has_property(obj, &key)
                .map_err(RuntimeError::TypeError)?;
            if present {
                // Through `[[Get]]`, so an accessor element is *invoked*.
                entries.push(Some(self.get_member(target, &key, module)?));
            } else {
                entries.push(None);
            }
        }
        Ok(entries)
    }

    /// `LengthOfArrayLike(O)`: `ToLength(? Get(O, "length"))`, capped so a bogus
    /// `length` cannot materialise billions of slots.
    ///
    /// The iteration methods only need the length up front — their elements are
    /// read one step at a time (`array_live_at`). Materialising the whole list
    /// there would invoke every accessor element *twice* (once for the snapshot,
    /// once per step) and allocate O(n) for nothing.
    fn array_like_length(
        &mut self,
        receiver: &Value,
        module: &Module,
    ) -> Result<usize, RuntimeError> {
        let boxed = match receiver {
            Value::Object(_) => None,
            _ => Some(crate::vm::convert::to_object(&mut self.heap, receiver)?),
        };
        let target = boxed.as_ref().unwrap_or(receiver);
        let len_value = self.get_member(target, &PropertyKey::well_known("length").expect("well-known name"), module)?;
        // `ToLength(ToNumber(…))` and `ToNumber` runs `ToPrimitive(hint number)`,
        // which is *user code*: `{ length: { toString() { accessed = true; return
        // "2" } } }` must be observed (`Array.prototype.map - value of 'length' is
        // an Object which has an own toString method`). `Value::to_number()`
        // cannot run it, so the conversion happens here, where `module` is.
        // 与 `array_like_entries` 共用 RuntimeOps：对象 length 要跑用户代码，
        // Symbol length 必须是 TypeError。
        let len = RuntimeOps::new(self, module).to_number(&len_value)?;
        if !len.is_finite() || len <= 0.0 {
            return Ok(0);
        }
        Ok((len.trunc() as u64).min(1u64 << 24) as usize)
    }

    /// `LengthOfArrayLike`，但**不**把长度截到 `1<<24`。
    ///
    /// `concat` 需要用真实长度判断 `n + len > 2**53-1` 的 TypeError；截断会让
    /// 这个检查永远不触发（`arg-length-exceeding-integer-limit` 得到 RangeError
    /// 而不是 TypeError）。真正的迭代另有上限，见调用点。
    fn array_like_length_raw(
        &mut self,
        receiver: &Value,
        module: &Module,
    ) -> Result<u64, RuntimeError> {
        let boxed = match receiver {
            Value::Object(_) => None,
            _ => Some(crate::vm::convert::to_object(&mut self.heap, receiver)?),
        };
        let target = boxed.as_ref().unwrap_or(receiver);
        let key = PropertyKey::well_known("length").expect("well-known name");
        let len_value = self.get_member(target, &key, module)?;
        let len = RuntimeOps::new(self, module).to_number(&len_value)?;
        // `ToLength`：NaN / 负数 → 0，`+∞` → **2**53-1**（不是 0）——
        // `map.call({length: Infinity}, …)` 要拿 2^53-1 去 `ArraySpeciesCreate`，
        // 于是抛 RangeError（`map/15.4.4.19-3-8`）。
        if len.is_nan() || len <= 0.0 {
            return Ok(0);
        }
        if len.is_infinite() {
            return Ok(9_007_199_254_740_991);
        }
        Ok(len.min(9_007_199_254_740_991.0) as u64)
    }

    /// ES 7.2.2 `IsArray`：**Proxy 递归看 target**（revoked 是 TypeError）。
    ///
    /// `obj.borrow().kind() == Array` 只能看穿一层，`new Proxy([], {})` 因此被
    /// 当成"不是数组"（`concat/is-concat-spreadable-proxy` 期望它是）。
    fn is_array_including_proxies(&mut self, value: &Value, module: &Module) -> Result<bool, RuntimeError> {
        match value {
            Value::Object(obj_ref) => {
                let is_proxy = obj_ref.borrow().is_proxy();
                if is_proxy {
                    let (target, _handler) = self.proxy_parts(value, "IsArray")?;
                    return self.is_array_including_proxies(&target, module);
                }
                let borrowed = obj_ref.borrow();
                // rguments 在本引擎里是 ArrayObject，但 IsArray 必须是 false。
                Ok(matches!(borrowed.as_array(), Some(arr) if !arr.is_arguments()))
            }
            _ => Ok(false),
        }
    }

    /// ES 23.1.3.1.1 `IsConcatSpreadable(O)`.
    fn is_concat_spreadable_value(
        &mut self,
        value: &Value,
        module: &Module,
    ) -> Result<bool, RuntimeError> {
        let Value::Object(obj_ref) = value else {
            return Ok(false);
        };
        // 快路径：普通对象（非 Proxy）用**结构**查找 `@@isConcatSpreadable`。
        // 常见情形（数组，没人覆盖过这个符号）连符号键都不用建、也不用走一次
        // `[[Get]]` —— 每次 `concat` 的每个元素都省一笔，实测是墙钟的大头。
        if !obj_ref.borrow().is_proxy() {
            match crate::vm::prototype::find_descriptor(
                *obj_ref,
                &crate::vm::symbols::is_concat_spreadable_symbol_key(),
            ) {
                Ok(None) => return self.is_array_including_proxies(value, module),
                Ok(Some((_, desc))) if !desc.is_accessor_descriptor() => {
                    // 数据属性：`undefined` 仍然回落到 `IsArray`。
                    return if desc.value.is_undefined() {
                        self.is_array_including_proxies(value, module)
                    } else {
                        Ok(desc.value.to_boolean())
                    };
                }
                // 访问器 / 出错：交给 `[[Get]]`（getter 可能抛）。
                _ => {}
            }
        }
        let flag = self.get_member(
            value,
            &crate::vm::symbols::is_concat_spreadable_symbol_key(),
            module,
        )?;
        if !flag.is_undefined() {
            return Ok(flag.to_boolean());
        }
        self.is_array_including_proxies(value, module)
    }

    /// One step of the array iteration protocol: `HasProperty(O, index)`
    /// **re-checked every time**, then `[[Get]]`.
    ///
    /// The spec puts the presence check *inside* the loop (`Array.prototype.map`
    /// step 6.a.ii, `forEach` step 5.a.ii, …), so a callback that deletes a later
    /// element makes it skipped, and one that adds an element makes it visited.
    /// A snapshot of the element list cannot express either (`values-are-not-
    /// cached` / `callCnt` 那一族用例).
    fn array_live_at(
        &mut self,
        target: &Value,
        index: usize,
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        let Value::Object(obj_ref) = target else {
            return Ok(None);
        };
        // Fast path: a plain dense array (no holes, no accessor elements) answers
        // `HasProperty` with "present" and the value is the dense slot. Without
        // this every step pays two generic property walks — measured +15–20% on
        // a 5k-element callback loop.
        {
            let borrowed = obj_ref.borrow();
            if let Some(arr) = borrowed.as_array()
                && arr.dense_elements().is_some()
                && let Some(value) = arr.get(index)
            {
                return Ok(Some(value.clone()));
            }
        }
        let key = PropertyKey::element(&mut self.heap, index as u64);
        // `HasProperty`：**自身**是 Proxy 时走 VM 的链式实现，让 `has` trap 接管
        // （ES 10.5.7）；普通对象走纯描述符 walk。
        //
        // 这条路上每个元素都要判一次，而回调族是测试里最热的路径。全走
        // `object_has_property`（逐跳 `is_proxy()` + 借出）实测全量墙钟涨了
        // 约 15%。已知边角：**原型链上游**的 Proxy 的 `has` trap 仍然看不到
        // （自身是 Proxy 的情形是 `map`/`flat` 那一族用例真正覆盖的）。
        let is_proxy_self = obj_ref.borrow().is_proxy();
        let present = if is_proxy_self {
            self.object_has_property(*obj_ref, &key, module)?
        } else {
            crate::vm::prototype::internal_has_property(*obj_ref, &key)
                .map_err(RuntimeError::TypeError)?
        };
        if !present {
            return Ok(None);
        }
        // Through `[[Get]]`, so an accessor element is invoked at *this* step.
        self.get_member(target, &key, module).map(Some)
    }

    /// The half of `Reflect` that runs user code: `get` / `set` run accessors,
    /// `apply` / `construct` call functions, and `defineProperty`'s attributes
    /// may be accessors. `Reflect.ownKeys` and the rest are pure data and live in
    /// the builtin layer.
    ///
    /// Two arguments are accepted but not honoured yet, both of them rare in
    /// daily code: `Reflect.get`'s `receiver` (the VM's `get_member` always
    /// passes the target) and `Reflect.construct`'s `newTarget`. `Reflect.set`
    /// answers `true` whenever the write is not refused outright — `set_member`
    /// does not report whether it landed.
    fn reflect_static(
        &mut self,
        name: &str,
        args: &[Value],
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        use crate::vm::algorithms::object::target_of;
        match name {
            "Reflect.get" => {
                target_of(args, "get")?;
                let target = args[0].clone();
                let key = RuntimeOps::new(self, module).to_property_key(args.get(1).unwrap_or(&Value::Undefined))?;
                // The third argument is the *receiver*: the `this` an accessor
                // is invoked with (ES 28.1.9 / 10.1.8). Absent, it is the target.
                let receiver = if args.len() > 2 {
                    args[2].clone()
                } else {
                    target.clone()
                };
                Ok(Some(
                    self.get_with_receiver(&target, &key, &receiver, module)?,
                ))
            }
            "Reflect.set" => {
                target_of(args, "set")?;
                let target = args[0].clone();
                let key = RuntimeOps::new(self, module).to_property_key(args.get(1).unwrap_or(&Value::Undefined))?;
                let value = args.get(2).cloned().unwrap_or(Value::Undefined);
                // Same receiver rule, and `[[Set]]` *answers* instead of
                // throwing: a non-writable property, a setter-less accessor or
                // a non-object receiver are all `false` (ES 10.1.9).
                let receiver = if args.len() > 3 {
                    args[3].clone()
                } else {
                    target.clone()
                };
                let ok = self.set_with_receiver(&target, &key, &value, &receiver, module)?;
                Ok(Some(Value::Bool(ok)))
            }
            "Reflect.apply" => {
                let target = args.first().cloned().unwrap_or(Value::Undefined);
                if !target.is_callable() {
                    return Err(RuntimeError::TypeError(
                        "Reflect.apply target is not a function".to_string(),
                    ));
                }
                let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
                let list = self.reflect_argument_list(args.get(2), "apply", module)?;
                Ok(Some(self.invoke(&target, this_arg, &list, module)?))
            }
            "Reflect.construct" => {
                let target = args.first().cloned().unwrap_or(Value::Undefined);
                if !target.is_callable() {
                    return Err(RuntimeError::TypeError(
                        "Reflect.construct target is not a constructor".to_string(),
                    ));
                }
                let list = self.reflect_argument_list(args.get(1), "construct", module)?;
                // `newTarget`, when given, has to be a constructor (ES 28.1.2
                // step 6) — and it decides both the instance's prototype and the
                // callee's `new.target`.
                match args.get(2) {
                    Some(new_target) if !self.is_constructor(new_target, module) => {
                        Err(RuntimeError::TypeError(format!(
                            "Reflect.construct: {new_target} is not a constructor"
                        )))
                    }
                    new_target => Ok(Some(self.construct_with_new_target(
                        &target,
                        &list,
                        new_target,
                        module,
                    )?)),
                }
            }
            "Reflect.defineProperty" => {
                target_of(args, "defineProperty")?;
                let attributes = args.get(2).cloned().unwrap_or(Value::Undefined);
                if !matches!(attributes, Value::Object(_)) {
                    return Err(RuntimeError::TypeError(
                        "Reflect.defineProperty: attributes must be an object".to_string(),
                    ));
                }
                // The attributes have to be *normalised* first (which fields are
                // present decides whether this is a data or accessor descriptor),
                // and that is the VM's `to_property_descriptor`.
                let descriptor = self.to_property_descriptor(&attributes, module)?;
                // 整数索引 exotic 对象（TypedArray）的数值索引要走 VM 路径：
                // 元素值的 `ToNumber` 是可观察操作（用户的 `valueOf` 会跑、
                // Symbol 要抛 TypeError），内建层没有 module 做不了。
                if let Some(result) = self.define_integer_indexed_property(
                    &args[0], args.get(1), &attributes, module,
                )? {
                    return Ok(Some(result));
                }
                // A refused definition answers `false` instead of throwing, which
                // is the point of the `Reflect` form (ES 28.1.4) — so the throw
                // `Object.defineProperty` raises on refusal becomes `false` here.
                let defined = crate::vm::algorithms::object::object_define_property(
                    &mut self.heap,
                    &[args[0].clone(), args[1].clone(), descriptor],
                );
                Ok(Some(Value::Bool(defined.is_ok())))
            }
            _ => Ok(None),
        }
    }

    /// `args` with the key argument (index 1) put through `ToPropertyKey`.
    ///
    /// `Reflect.get(t, {toString(){throw x}})` has to throw `x`, and only the
    /// VM can run the conversion (ES 28.1.6 step 2).
    /// `Reflect.defineProperty` / `Object.defineProperty` 在**整数索引 exotic
    /// 对象**（TypedArray）上的专用路径（ES 9.4.5.3）。
    ///
    /// 返回 `None` 表示"不是整数索引对象"（调用方走普通路径）。否则返回
    /// `Some(结果)`：结果是定义是否**成立**（`Reflect` 答 false，
    /// `Object.defineProperty` 把它变成 TypeError）。
    ///
    /// 为什么必须走 VM：元素值的 `ToNumber` 是可观察操作 —— 用户的
    /// `valueOf` 会跑、`Symbol` 要抛 TypeError。内建层没有 module，做不了。
    fn define_integer_indexed_property(
        &mut self,
        target: &Value,
        key_arg: Option<&Value>,
        attributes: &Value,
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        let Value::Object(target_ref) = target else {
            return Ok(None);
        };
        {
            let borrowed = target_ref.borrow();
            if !borrowed.is_integer_indexed() || borrowed.is_proxy() {
                return Ok(None);
            }
        }
        let key = RuntimeOps::new(self, module)
            .to_property_key(key_arg.unwrap_or(&Value::Undefined))?;
        let Some(index) = key.canonical_numeric_index(&self.heap) else {
            return Ok(None);
        };
        // 描述符的字段**存在性**（`ToPropertyDescriptor` 只复制存在的字段）。
        let desc = crate::vm::property::PartialPropertyDescriptor {
            value: self.desc_field(attributes, "value", module)?,
            writable: self.desc_flag(attributes, "writable", module)?,
            enumerable: self.desc_flag(attributes, "enumerable", module)?,
            configurable: self.desc_flag(attributes, "configurable", module)?,
            getter: self.desc_field(attributes, "get", module)?,
            setter: self.desc_field(attributes, "set", module)?,
        };
        let pending = {
            let mut borrowed = target_ref.borrow_mut();
            borrowed.define_integer_indexed(&mut self.heap, key, index, &desc)
        };
        let pending = match pending {
            Ok(pending) => pending,
            // 拒绝（规范里的 `return false`）→ 定义不成立。
            Err(e) => {
                return Ok(Some(Value::Bool(false)));
            }
        };
        if let Some((element_index, value)) = pending {
            // `IntegerIndexedElementSet` 的 `ToNumber`：可重入。
            let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
            let number = ops.to_number(&value)?;
            let mut borrowed = target_ref.borrow_mut();
            if let Some(ta) = borrowed.as_typed_array_mut() {
                ta.set_element(element_index, Value::Number(number));
            }
        }
        Ok(Some(Value::Bool(true)))
    }

    /// 描述符对象的某个字段（`ToPropertyDescriptor` 的 `[[Get]]`）。
    fn desc_field(
        &mut self,
        attributes: &Value,
        name: &str,
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        let key = PropertyKey::intern(&mut self.heap, name);
        let present = match attributes {
            Value::Object(obj) => {
                crate::vm::prototype::internal_has_property(*obj, &key).unwrap_or(false)
            }
            _ => false,
        };
        if !present {
            return Ok(None);
        }
        Ok(Some(self.get_member(attributes, &key, module)?))
    }

    /// 描述符对象的某个布尔字段。
    fn desc_flag(
        &mut self,
        attributes: &Value,
        name: &str,
        module: &Module,
    ) -> Result<Option<bool>, RuntimeError> {
        Ok(self.desc_field(attributes, name, module)?.map(|v| v.to_boolean()))
    }

    fn reflect_key_args(
        &mut self,
        args: &[Value],
        module: &Module,
    ) -> Result<Vec<Value>, RuntimeError> {
        let mut converted = args.to_vec();
        let key = match args.get(1) {
            Some(value) => self.to_property_key_value(value, module)?,
            None => Value::string("undefined"),
        };
        if converted.len() > 1 {
            converted[1] = key;
        } else {
            converted.push(key);
        }
        Ok(converted)
    }

    /// `ToPropertyKey` answering the key as a **value** (a string or a symbol),
    /// for the builtins that take a key argument and store it as one.
    fn to_property_key_value(
        &mut self,
        value: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        match value {
            Value::Symbol(_) | Value::String(_) => Ok(value.clone()),
            other => {
                let primitive = self.to_primitive(other, "string", module)?;
                match &primitive {
                    Value::Symbol(_) => Ok(primitive),
                    other => Ok(Value::string(&other.to_js_string_primitive())),
                }
            }
        }
    }

    /// `CreateListFromArrayLike` for `Reflect.apply` / `Reflect.construct`: the
    /// argument list has to be an object with a usable `length`.
    ///
    /// `length` and every index are read through real `[[Get]]`, so an accessor
    /// that throws is observed (`Reflect.apply(fn, null, { get length() { throw } })`).
    fn reflect_argument_list(
        &mut self,
        value: Option<&Value>,
        method: &str,
        module: &Module,
    ) -> Result<Vec<Value>, RuntimeError> {
        let Some(value) = value else {
            return Err(RuntimeError::TypeError(format!(
                "Reflect.{method}: arguments list is required"
            )));
        };
        match value {
            // `CreateListFromArrayLike` insists on an object — unlike
            // `Function.prototype.apply`, `Reflect.apply(f, null, null)` throws.
            Value::Object(_) => {
                let length = self.get_member(value, &PropertyKey::well_known("length").expect("well-known name"), module)?;
                let len = crate::vm::convert::to_length_throwing(&length)?;
                let mut items = Vec::with_capacity(len as usize);
                for index in 0..len {
                    let key = PropertyKey::element(&mut self.heap, index as u64);
                    items.push(self.get_member(value, &key, module)?);
                }
                Ok(items)
            }
            _ => Err(RuntimeError::TypeError(format!(
                "Reflect.{method}: arguments list must be an array-like object"
            ))),
        }
    }




    /// The ReferenceError ES raises when a derived constructor touches `this`
    /// before `super()` (ES 12.3.5.1 BindThisValue / 9.2.2).
    fn this_not_initialized(&self) -> RuntimeError {
        RuntimeError::ReferenceError(
            "Must call super constructor in derived class before accessing 'this' or returning from derived constructor".to_string(),
        )
    }

    /// ES 9.4.2.3 `ArraySpeciesCreate(O, len)`.
    ///
    /// Only the VM can run this one: both `Get`s go through `[[Get]]` (a
    /// poisoned `@@species` getter must be observable and abrupt — see
    /// `create-species-poisoned.js`) and `Construct` may re-enter user code.
    ///
    /// Returns `Ok(None)` for "build an ordinary array of `len`", which is what
    /// the spec does for a non-array receiver, an absent `constructor`, and a
    /// nullish `@@species`. Everything else is the object the species
    /// constructor produced (or a TypeError when it is not constructible).
    fn array_species_create(
        &mut self,
        receiver: &Value,
        len: usize,
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        // Step 2-3: `IsArray(originalArray)` —— **看穿 Proxy**（ES 7.2.2 明确
        // 递归到 target，revoked 抛 TypeError）。以前用 `kind() == Array`，
        // 于是 `Array.prototype.concat.call(new Proxy([], {}))` 不走 species
        // （`concat/create-proxy`），revoked 也不抛（`create-revoked-proxy`）。
        let is_array = self.is_array_including_proxies(receiver, module)?;
        if !is_array {
            return self.array_species_ordinary(len);
        }

        // Step 5: `? Get(O, "constructor")` — abrupt completions propagate.
        let mut species =
            self.get_member(receiver, &PropertyKey::well_known("constructor").expect("well-known name"), module)?;
        // Step 7: only an *object* `constructor` is asked for `@@species`, and
        // a nullish result falls back to an ordinary array.
        if species.is_object() {
            species = self.get_member(&species, &crate::vm::symbols::species_symbol_key(), module)?;
            if species.is_null() {
                return self.array_species_ordinary(len);
            }
        }
        if species.is_undefined() {
            return self.array_species_ordinary(len);
        }
        // `Array[Symbol.species]` returns its receiver, so the common case
        // resolves back to `Array`: build it directly instead of routing every
        // `slice` through Construct.
        if crate::vm::convert::native_function_name(&species).as_deref() == Some("Array") {
            return self.array_species_ordinary(len);
        }
        // Step 10: `? Construct(C, «len»)` — a non-constructible species is the
        // TypeError `create-ctor-non-object.js` expects. A custom `@@species`
        // constructor decides the length policy for itself, so it is *not* subject
        // to the ordinary-array cap `array_species_ordinary` enforces below.
        let target = self.construct(&species, &[Value::Number(len as f64)], module)?;
        Ok(Some(target))
    }

    /// `ArraySpeciesCreate`'s ordinary-array result: `ArrayCreate(len)`, which ES
    /// 9.4.2.2 throws `RangeError` for `len > 2**32 - 1`. This engine's arrays are
    /// `Vec`-backed and top out at `MAX_MATERIALIZED_LEN`, so the cap fires far
    /// earlier — but it must fire *here*, before the caller materializes
    /// `vec![Value::Undefined; len]`, otherwise `Array.prototype.map.call({length: 2**32}, ...)`
    /// (and every other species-backed method) attempts a ~16 GiB allocation and
    /// crashes the whole process. That is the same "crash beats failure" hazard
    /// the TypedArray slice fixed; both stem from an unbounded `len` reaching a
    /// `Vec` materialization.
    fn array_species_ordinary(&self, len: usize) -> Result<Option<Value>, RuntimeError> {
        if len > crate::vm::algorithms::MAX_MATERIALIZED_LEN {
            return Err(RuntimeError::RangeError(
                "Invalid array length".to_string(),
            ));
        }
        Ok(None)
    }

    /// ES `Array.prototype.indexOf` / `lastIndexOf` over the hole-aware element
    /// list, so generic array-likes (`indexOf.call({length: 2, 0: 'a'}, 'a')`)
    /// and primitives work the same way as real arrays.
    fn array_index_of(
        &self,
        entries: &[Option<Value>],
        method: &str,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        /// SameValueZero: like `===`, but `NaN` matches itself.
        fn same_value_zero(a: &Value, b: &Value) -> bool {
            if let (Value::Number(x), Value::Number(y)) = (a, b) {
                if x.is_nan() && y.is_nan() {
                    return true;
                }
            }
            a.strict_eq(b)
        }

        let search = args.first().cloned().unwrap_or(Value::Undefined);
        let len = entries.len() as i64;
        // `? ToIntegerOrInfinity(fromIndex)`: ToNumber(Symbol) is abrupt, while
        // an absent argument reads as ToIntegerOf(undefined) = 0.
        let from = match args.get(1) {
            Some(v) if !v.is_undefined() => {
                crate::vm::convert::to_integer_or_infinity_throwing(Some(v))?
            }
            _ => {
                if method == "indexOf" {
                    0
                } else {
                    len - 1
                }
            }
        };

        if method == "indexOf" {
            let start = from.max(0);
            if start >= len {
                return Ok(Value::Number(-1.0));
            }
            for i in start..len {
                if let Some(element) = &entries[i as usize] {
                    if same_value_zero(element, &search) {
                        return Ok(Value::Number(i as f64));
                    }
                }
            }
        } else {
            let mut i = if from < 0 { -1 } else { from.min(len - 1) };
            while i >= 0 {
                if let Some(element) = &entries[i as usize] {
                    if same_value_zero(element, &search) {
                        return Ok(Value::Number(i as f64));
                    }
                }
                i -= 1;
            }
        }
        Ok(Value::Number(-1.0))
    }

    /// `Map.prototype` methods (ES 23.1.3). Dispatched under
    /// `MAP_METHOD_PREFIX`, so the receiver check is exact: an object that is
    /// not a Map raises, even when the method name also exists elsewhere.
    fn map_method(
        &mut self,
        this: &Value,
        op: crate::vm::native::CollectionOp,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::native::CollectionOp as C;
        let is_map = matches!(this, Value::Object(o) if o.borrow().kind() == ObjectKind::Map);
        if !is_map {
            return Err(RuntimeError::TypeError(format!(
                "Map.prototype.{} called on an incompatible receiver",
                op.as_str()
            )));
        }
        match op {
            C::MapForEach => self.map_for_each(this, args, module),
            C::MapGetOrInsert => self.map_get_or_insert(this, args),
            C::MapGetOrInsertComputed => self.map_get_or_insert_computed(this, args, module),
            C::MapGet | C::MapHas | C::MapSet | C::MapDelete | C::MapClear => {
                Err(RuntimeError::TypeError(format!(
                    "Map.prototype.{} is a pure method and must not reach the VM host",
                    op.as_str()
                )))
            }
            C::SetAdd | C::SetHas | C::SetDelete | C::SetClear | C::SetForEach
            | C::SetUnion | C::SetIntersection | C::SetDifference
            | C::SetSymmetricDifference | C::SetIsSubsetOf | C::SetIsSupersetOf
            | C::SetIsDisjointFrom | C::WeakMapSet | C::WeakMapGet | C::WeakMapHas
            | C::WeakMapDelete | C::WeakMapGetOrInsert | C::WeakMapGetOrInsertComputed
            | C::WeakSetAdd | C::WeakSetHas | C::WeakSetDelete => {
                Err(RuntimeError::TypeError("wrong collection family".to_string()))
            }
        }
    }

    /// `Set.prototype` methods (ES 23.2.3) — the Set-side mirror of
    /// [`Self::map_method`].
    fn set_method(
        &mut self,
        this: &Value,
        op: crate::vm::native::CollectionOp,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::native::CollectionOp as C;
        let is_set = matches!(this, Value::Object(o) if o.borrow().kind() == ObjectKind::Set);
        if !is_set {
            return Err(RuntimeError::TypeError(format!(
                "Set.prototype.{} called on an incompatible receiver",
                op.as_str()
            )));
        }
        match op {
            C::SetForEach => self.set_for_each(this, args, module),
            C::SetUnion | C::SetIntersection | C::SetDifference | C::SetSymmetricDifference
            | C::SetIsSubsetOf | C::SetIsSupersetOf | C::SetIsDisjointFrom => {
                self.set_like_method(this, op.as_str(), args, module)
            }
            C::SetAdd | C::SetHas | C::SetDelete | C::SetClear => {
                Err(RuntimeError::TypeError(format!(
                    "Set.prototype.{} is a pure method and must not reach the VM host",
                    op.as_str()
                )))
            }
            C::MapGet | C::MapHas | C::MapSet | C::MapDelete | C::MapClear
            | C::MapForEach | C::MapGetOrInsert | C::MapGetOrInsertComputed
            | C::WeakMapSet | C::WeakMapGet | C::WeakMapHas | C::WeakMapDelete
            | C::WeakMapGetOrInsert | C::WeakMapGetOrInsertComputed
            | C::WeakSetAdd | C::WeakSetHas | C::WeakSetDelete => {
                Err(RuntimeError::TypeError("wrong collection family".to_string()))
            }
        }
    }

    /// `Set.prototype.forEach(cb, thisArg)` (ES 23.2.3.6): the callback gets
    /// `(value, value, set)`.
    fn set_for_each(
        &mut self,
        set_val: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let callback = args.first().cloned().unwrap_or(Value::Undefined);
        if !callback.is_callable() {
            return Err(RuntimeError::TypeError(
                "Set.prototype.forEach callback is not a function".to_string(),
            ));
        }
        let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
        let Value::Object(obj_ref) = set_val else {
            return Err(RuntimeError::TypeError(
                "Set.prototype.forEach called on a non-object".to_string(),
            ));
        };
        let mut idx = 0;
        loop {
            let step = {
                let borrowed = obj_ref.borrow();
                borrowed.as_set()
                    .and_then(|set| set.entry_from(idx))
            };
            let Some((next, value)) = step else {
                break;
            };
            idx = next + 1;
            self.invoke(
                &callback,
                this_arg.clone(),
                &[value.clone(), value, set_val.clone()],
                module,
            )?;
        }
        Ok(Value::Undefined)
    }

    /// `Set.prototype.values()` / `keys()` / `entries()` (ES 23.2.3.4–8). The
    /// result is live: it holds the set, not a snapshot.
    pub(crate) fn set_iterator(
        &mut self,
        set_val: &Value,
        method: &str,
        _module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::iterator::{NativeIteratorState, SetIterKind};
        let kind = match method {
            "entries" => SetIterKind::Entry,
            _ => SetIterKind::Value,
        };
        let Value::Object(obj_ref) = set_val else {
            return Err(RuntimeError::TypeError(format!(
                "Set.prototype.{method} called on a non-object"
            )));
        };
        if obj_ref.borrow().kind() != ObjectKind::Set {
            return Err(RuntimeError::TypeError(format!(
                "Set.prototype.{method} called on an incompatible receiver"
            )));
        }
        let iter_val = self.new_native_iterator(NativeIteratorState::Set {
                set: *obj_ref,
                kind,
                idx: 0,
                done: false,
            });
        Ok(iter_val)
    }

    /// `new Set([iterable])` (ES 23.2.1.1) — same shape as `map_construct`.
    fn set_construct(
        &mut self,
        constructor_val: &Value,
        args: &[Value],
        new_target: Option<&Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let proto = self.prototype_from_constructor(constructor_val, new_target);
        let prototype = match &proto {
            Some(Value::Object(p)) => Some(*p),
            _ => Some(self.builtin_proto("Set")),
        };
        let set_obj = crate::vm::object::SetObject::new(prototype);
        let set_val = Value::Object(self.heap.alloc(Object::Set(set_obj)));
        let _root_set = self.root(&set_val);

        let iterable = args.first().cloned().unwrap_or(Value::Undefined);
        if !matches!(iterable, Value::Undefined | Value::Null) {
            let iter = self.make_iterator(iterable, module)?;
            // Step 8.a: the adder is fetched once, through `[[Get]]`.
            let adder = match self.get_member(&set_val, &PropertyKey::well_known("add").expect("well-known name"), module) {
                Ok(adder) => adder,
                Err(err) => {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(err);
                }
            };
            if !adder.is_callable() {
                self.iterator_close(iter, None, true, module)?;
                return Err(RuntimeError::TypeError(
                    "Set constructor: 'add' is not callable".to_string(),
                ));
            }
            // `adder` 同为主机侧局部量，整个循环里每次迭代都可能跑用户代码。
            let _root_adder = self.root(&adder);
            loop {
                let (value, done) = match self.iterator_next(iter.clone(), None, module) {
                    Ok(step) => step,
                    Err(err) => {
                        self.iterator_close(iter, None, true, module)?;
                        return Err(err);
                    }
                };
                if done {
                    break;
                }
                if let Err(err) = self.invoke(&adder, set_val.clone(), &[value], module) {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(err);
                }
            }
        }
        Ok(set_val)
    }

    /// `Map.prototype.getOrInsert(key, value)`.
    fn map_get_or_insert(&mut self, this: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
        let key = args.first().cloned().unwrap_or(Value::Undefined);
        let value = args.get(1).cloned().unwrap_or(Value::Undefined);
        let Value::Object(obj_ref) = this else {
            return Err(RuntimeError::TypeError(
                "Map.prototype.getOrInsert called on a non-object".to_string(),
            ));
        };
        let mut borrowed = obj_ref.borrow_mut();
        let map = borrowed.as_map_mut()
            .expect("try_map_method checked the receiver");
        match map.get(&key) {
            Some(existing) => Ok(existing),
            None => {
                // The key is canonicalised (`-0` → `+0`) by `MapObject::set`.
                map.set(key, value.clone());
                Ok(value)
            }
        }
    }

    // ─────────────────────────────────────────────────────────
    // Set methods (`set-methods`, ES2024)
    // ─────────────────────────────────────────────────────────

    /// `Set.prototype.union` / `intersection` / … (ES2024 24.2.3).
    ///
    /// Seven methods share one shape: validate `this` (done by the caller),
    /// turn the argument into a *set record* through `GetSetRecord`, then walk
    /// one side's keys/values. `union` and `difference` were designed to be
    /// order-stable; check each one's doc before "optimising" the walk.
    fn set_like_method(
        &mut self,
        this: &Value,
        method: &str,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let other = args.first().cloned().unwrap_or(Value::Undefined);
        let record = self.get_set_record(&other, method, module)?;
        // 宿主侧入根：下面各分支要么新建 `result` 跨 `iterator_next`/`invoke`
        // 循环存活，要么跨 `invoke` 持有 `this`（isSubsetOf 等）。收集器看不见
        // 机器栈，不登记会被回收（GC stress 下 `set_methods_operate_on_set_like_`
        // `arguments` 输出错位）。
        let _root_this = self.root(this);
        let mut roots = self.roots();
        match method {
            // Copy `this`, then append everything from `other` that is new.
            "union" => {
                let result = self.set_copy_of(this);
                roots.push(&result);
                let iter = self.iter_from_method(&record.object, &record.keys, module)?;
                loop {
                    let (value, done) = self.iterator_next(iter.clone(), None, module)?;
                    if done {
                        break;
                    }
                    if !set_data_has(&result, &value) {
                        set_data_add(&result, value);
                    }
                }
                Ok(result)
            }
            // Spec: when `other` is strictly smaller it is the side that is
            // walked (the result then comes out in `other`'s order), otherwise
            // `this` is walked and filtered through `otherRec.[[Has]]`.
            "intersection" => {
                let this_size = set_data_size(this);
                if record.size >= this_size {
                    let set_proto = self.builtin_proto("Set");
                    let result = set_data_new(&mut self.heap, Some(set_proto));
                    roots.push(&result);
                    for value in set_data_values(this) {
                        let keep = self.invoke(
                            &record.has,
                            record.object.clone(),
                            std::slice::from_ref(&value),
                            module,
                        )?;
                        if keep.to_boolean() {
                            set_data_add(&result, value);
                        }
                    }
                    Ok(result)
                } else {
                    let set_proto = self.builtin_proto("Set");
                    let result = set_data_new(&mut self.heap, Some(set_proto));
                    roots.push(&result);
                    let iter = self.iter_from_method(&record.object, &record.keys, module)?;
                    loop {
                        let (value, done) = self.iterator_next(iter.clone(), None, module)?;
                        if done {
                            break;
                        }
                        if set_data_has(this, &value) {
                            set_data_add(&result, value);
                        }
                    }
                    Ok(result)
                }
            }
            // Same size rule as `intersection`, mirrored: when `this` is the
            // smaller side it is walked and each element asked of
            // `otherRec.[[Has]]`; `other`'s keys iterator is not even created
            // (`difference/allows-set-like-*.js` asserts exactly that).
            "difference" => {
                if set_data_size(this) <= record.size {
                    let set_proto = self.builtin_proto("Set");
                    let result = set_data_new(&mut self.heap, Some(set_proto));
                    roots.push(&result);
                    for value in set_data_values(this) {
                        let found = self.invoke(
                            &record.has,
                            record.object.clone(),
                            std::slice::from_ref(&value),
                            module,
                        )?;
                        if !found.to_boolean() {
                            set_data_add(&result, value);
                        }
                    }
                    Ok(result)
                } else {
                    let result = self.set_copy_of(this);
                roots.push(&result);
                    let iter = self.iter_from_method(&record.object, &record.keys, module)?;
                    loop {
                        let (value, done) = self.iterator_next(iter.clone(), None, module)?;
                        if done {
                            break;
                        }
                        set_data_delete(&result, &value);
                    }
                    Ok(result)
                }
            }
            // Copy `this`; each of `other`'s keys toggles membership.
            "symmetricDifference" => {
                let result = self.set_copy_of(this);
                roots.push(&result);
                let iter = self.iter_from_method(&record.object, &record.keys, module)?;
                loop {
                    let (value, done) = self.iterator_next(iter.clone(), None, module)?;
                    if done {
                        break;
                    }
                    if !set_data_delete(&result, &value) {
                        set_data_add(&result, value);
                    }
                }
                Ok(result)
            }
            // `isSubsetOf` walks `this` and asks `otherRec.[[Has]]` for each
            // element; the size check is only a shortcut (ES 24.2.3.16).
            "isSubsetOf" => {
                if set_data_size(this) > record.size {
                    return Ok(Value::Bool(false));
                }
                for value in set_data_values(this) {
                    let found = self.invoke(
                        &record.has,
                        record.object.clone(),
                        std::slice::from_ref(&value),
                        module,
                    )?;
                    if !found.to_boolean() {
                        return Ok(Value::Bool(false));
                    }
                }
                Ok(Value::Bool(true))
            }
            // …and `isSupersetOf` the other way round: walk `other`'s keys and
            // look each one up in `this`.
            "isSupersetOf" => {
                if record.size > set_data_size(this) {
                    return Ok(Value::Bool(false));
                }
                let iter = self.iter_from_method(&record.object, &record.keys, module)?;
                loop {
                    let (value, done) = self.iterator_next(iter.clone(), None, module)?;
                    if done {
                        break;
                    }
                    if !set_data_has(this, &value) {
                        // The answer is known, so the iterator is abandoned —
                        // and abandoning one is `IteratorClose`
                        // (`isSupersetOf/set-like-iter-return.js` counts the
                        // `return()` calls).
                        self.iterator_close(iter.clone(), None, false, module)?;
                        return Ok(Value::Bool(false));
                    }
                }
                Ok(Value::Bool(true))
            }
            // `isDisjointFrom` walks the smaller side: `this` (asking `has`) or
            // `other` (testing membership in `this`).
            "isDisjointFrom" => {
                if set_data_size(this) <= record.size {
                    for value in set_data_values(this) {
                        let found = self.invoke(
                            &record.has,
                            record.object.clone(),
                            std::slice::from_ref(&value),
                            module,
                        )?;
                        if found.to_boolean() {
                            return Ok(Value::Bool(false));
                        }
                    }
                    Ok(Value::Bool(true))
                } else {
                    let iter = self.iter_from_method(&record.object, &record.keys, module)?;
                    loop {
                        let (value, done) = self.iterator_next(iter.clone(), None, module)?;
                        if done {
                            break;
                        }
                        if set_data_has(this, &value) {
                            self.iterator_close(iter.clone(), None, false, module)?;
                            return Ok(Value::Bool(false));
                        }
                    }
                    Ok(Value::Bool(true))
                }
            }
            _ => Err(RuntimeError::InternalError(format!(
                "unhandled set method: {method}"
            ))),
        }
    }

    /// `WeakMap.prototype` methods (ES 23.3.3) — pure, but dispatched here so
    /// the receiver check is exact (`get`/`set`/`has`/`delete` are ordinary
    /// property names elsewhere).
    fn weakmap_method(
        &mut self,
        this: &Value,
        op: crate::vm::native::CollectionOp,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::native::CollectionOp as C;
        match op {
            C::WeakMapGetOrInsert => {
                let key = args.first().cloned().unwrap_or(Value::Undefined);
                let value = args.get(1).cloned().unwrap_or(Value::Undefined);
                if !crate::vm::convert::can_be_held_weakly(&key) {
                    return Err(RuntimeError::TypeError(
                        "Invalid value used as weak map key".to_string(),
                    ));
                }
                let Value::Object(obj_ref) = this else {
                    return Err(RuntimeError::TypeError(
                        "WeakMap.prototype.getOrInsert called on a non-object".to_string(),
                    ));
                };
                if obj_ref.borrow().kind() != ObjectKind::WeakMap {
                    return Err(RuntimeError::TypeError(
                        "WeakMap.prototype.getOrInsert called on an incompatible receiver"
                            .to_string(),
                    ));
                }
                let mut borrowed = obj_ref.borrow_mut();
                let map = borrowed.as_weak_map_mut().expect("kind checked above");
                match map.get(&key) {
                    Some(existing) => Ok(existing),
                    None => {
                        map.set(key, value.clone());
                        Ok(value)
                    }
                }
            }
            C::WeakMapGetOrInsertComputed => {
                let key = args.first().cloned().unwrap_or(Value::Undefined);
                let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
                if !crate::vm::convert::can_be_held_weakly(&key) {
                    return Err(RuntimeError::TypeError(
                        "Invalid value used as weak map key".to_string(),
                    ));
                }
                if !callback.is_callable() {
                    return Err(RuntimeError::TypeError(
                        "WeakMap.prototype.getOrInsertComputed callback is not a function"
                            .to_string(),
                    ));
                }
                let Value::Object(obj_ref) = this else {
                    return Err(RuntimeError::TypeError(
                        "WeakMap.prototype.getOrInsertComputed called on a non-object"
                            .to_string(),
                    ));
                };
                if obj_ref.borrow().kind() != ObjectKind::WeakMap {
                    return Err(RuntimeError::TypeError(
                        "WeakMap.prototype.getOrInsertComputed called on an incompatible receiver"
                            .to_string(),
                    ));
                }
                let existing = obj_ref.borrow().as_weak_map().and_then(|map| map.get(&key));
                if let Some(existing) = existing {
                    return Ok(existing);
                }
                let value = self.invoke(&callback, Value::Undefined, std::slice::from_ref(&key), module)?;
                let mut borrowed = obj_ref.borrow_mut();
                borrowed.as_weak_map_mut().expect("kind checked above").set(key, value.clone());
                Ok(value)
            }
            _ => Err(RuntimeError::TypeError("wrong collection family".to_string())),
        }
    }

    /// `WeakSet.prototype` methods (ES 23.4.3).
    /// `new WeakMap([iterable])` (ES 23.3.1.1): same shape as `map_construct`,
    /// with the object-key rule enforced by the adder.
    fn weakmap_construct(
        &mut self,
        constructor_val: &Value,
        args: &[Value],
        new_target: Option<&Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let proto = self.prototype_from_constructor(constructor_val, new_target);
        let prototype = match &proto {
            Some(Value::Object(p)) => Some(*p),
            _ => Some(self.builtin_proto("WeakMap")),
        };
        let map_obj = crate::vm::object::WeakMapObject::new(prototype);
        let map_val = Value::Object(self.heap.alloc(Object::WeakMap(map_obj)));
        let _root_wm = self.root(&map_val);
        let iterable = args.first().cloned().unwrap_or(Value::Undefined);
        if !matches!(iterable, Value::Undefined | Value::Null) {
            let iter = self.make_iterator(iterable, module)?;
            // `adder = Get(map, "set")` — a patched `set` is honoured.
            let adder = match self.get_member(&map_val, &PropertyKey::well_known("set").expect("well-known name"), module) {
                Ok(adder) => adder,
                Err(err) => {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(err);
                }
            };
            if !adder.is_callable() {
                self.iterator_close(iter, None, true, module)?;
                return Err(RuntimeError::TypeError(
                    "WeakMap constructor: 'set' is not callable".to_string(),
                ));
            }
            let _root_adder = self.root(&adder);
            loop {
                let (item, done) = match self.iterator_next(iter.clone(), None, module) {
                    Ok(step) => step,
                    Err(err) => {
                        self.iterator_close(iter, None, true, module)?;
                        return Err(err);
                    }
                };
                if done {
                    break;
                }
                if !item.is_object() {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(RuntimeError::TypeError(
                        "WeakMap constructor: iterator value is not an entry object".to_string(),
                    ));
                }
                let key = match self.get_member(&item, &PropertyKey::from_index(0), module) {
                    Ok(key) => key,
                    Err(err) => {
                        self.iterator_close(iter, None, true, module)?;
                        return Err(err);
                    }
                };
                let value = match self.get_member(&item, &PropertyKey::from_index(1), module) {
                    Ok(value) => value,
                    Err(err) => {
                        self.iterator_close(iter, None, true, module)?;
                        return Err(err);
                    }
                };
                if let Err(err) = self.invoke(&adder, map_val.clone(), &[key, value], module) {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(err);
                }
            }
        }
        Ok(map_val)
    }

    /// `new WeakSet([iterable])` (ES 23.4.1.1).
    fn weakset_construct(
        &mut self,
        constructor_val: &Value,
        args: &[Value],
        new_target: Option<&Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let proto = self.prototype_from_constructor(constructor_val, new_target);
        let prototype = match &proto {
            Some(Value::Object(p)) => Some(*p),
            _ => Some(self.builtin_proto("WeakSet")),
        };
        let set_obj = crate::vm::object::WeakSetObject::new(prototype);
        let set_val = Value::Object(self.heap.alloc(Object::WeakSet(set_obj)));
        let _root_ws = self.root(&set_val);
        let iterable = args.first().cloned().unwrap_or(Value::Undefined);
        if !matches!(iterable, Value::Undefined | Value::Null) {
            let iter = self.make_iterator(iterable, module)?;
            let adder = match self.get_member(&set_val, &PropertyKey::well_known("add").expect("well-known name"), module) {
                Ok(adder) => adder,
                Err(err) => {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(err);
                }
            };
            if !adder.is_callable() {
                self.iterator_close(iter, None, true, module)?;
                return Err(RuntimeError::TypeError(
                    "WeakSet constructor: 'add' is not callable".to_string(),
                ));
            }
            let _root_adder = self.root(&adder);
            loop {
                let (value, done) = match self.iterator_next(iter.clone(), None, module) {
                    Ok(step) => step,
                    Err(err) => {
                        self.iterator_close(iter, None, true, module)?;
                        return Err(err);
                    }
                };
                if done {
                    break;
                }
                if let Err(err) = self.invoke(&adder, set_val.clone(), &[value], module) {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(err);
                }
            }
        }
        Ok(set_val)
    }

    /// ES 24.2.3.1 `GetSetRecord(obj)`: the `{ size, has, keys }` shape a
    /// set-like argument must expose, validated in the spec's order.
    fn get_set_record(
        &mut self,
        value: &Value,
        method: &str,
        module: &Module,
    ) -> Result<SetRecord, RuntimeError> {
        if !value.is_object() {
            return Err(RuntimeError::TypeError(format!(
                "Set.prototype.{method}: the argument must be an object"
            )));
        }
        let raw_size = self.get_member(value, &PropertyKey::well_known("size").expect("well-known name"), module)?;
        // `ToNumber(rawSize)` runs user code when `size` is an object
        // (`{ valueOf() { … } }`), which is observable — the tests count those
        // coercions — so it cannot be a plain `Value::to_number()`.
        let number = if raw_size.is_object() {
            self.to_primitive(&raw_size, "number", module)?.to_number_primitive()
        } else {
            raw_size.to_number_primitive()
        };
        if number.is_nan() {
            return Err(RuntimeError::TypeError(format!(
                "Set.prototype.{method}: size must be a number"
            )));
        }
        if number < 0.0 {
            return Err(RuntimeError::RangeError(
                "Set-like object's size must not be negative".to_string(),
            ));
        }
        let size = if number.is_finite() && number < usize::MAX as f64 {
            number.trunc() as usize
        } else {
            usize::MAX
        };
        let has = self.get_member(value, &PropertyKey::well_known("has").expect("well-known name"), module)?;
        if !has.is_callable() {
            return Err(RuntimeError::TypeError(format!(
                "Set.prototype.{method}: has must be callable"
            )));
        }
        let keys = self.get_member(value, &PropertyKey::well_known("keys").expect("well-known name"), module)?;
        if !keys.is_callable() {
            return Err(RuntimeError::TypeError(format!(
                "Set.prototype.{method}: keys must be callable"
            )));
        }
        Ok(SetRecord {
            object: value.clone(),
            size,
            has,
            keys,
        })
    }

    /// `GetIteratorFromMethod(obj, method)`: call `method` on `obj` and wrap the
    /// result as a JS iterator, without consulting `@@iterator` (a set-like
    /// object only has `keys`).
    fn iter_from_method(
        &mut self,
        target: &Value,
        method: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::iterator::NativeIteratorState;
        let iterator = self.invoke(method, target.clone(), &[], module)?;
        if !iterator.is_object() {
            return Err(RuntimeError::TypeError(
                "keys() did not return an object".to_string(),
            ));
        }
        let iter_val = self.new_native_iterator(NativeIteratorState::Js { iterator });
        Ok(iter_val)
    }

    /// A fresh `Set` holding the same live entries as `this` (the starting
    /// point of `union` / `difference` / `symmetricDifference`).
    ///
    /// The result always has `%Set.prototype%`: the set methods are specified
    /// to return a plain `Set` even on a subclass receiver, and `@@species` is
    /// never consulted (`union/subclass-symbol-species.js` checks the counter).
    fn set_copy_of(&mut self, this: &Value) -> Value {
        let set_proto = self.builtin_proto("Set");
        let result = set_data_new(&mut self.heap, Some(set_proto));
        for value in set_data_values(this) {
            set_data_add(&result, value);
        }
        result
    }

    /// `Map.prototype.getOrInsertComputed(key, callbackfn)`: the callback
    /// produces the value for a missing key (and is passed the canonical key
    /// only). A value it inserts itself is overwritten by the one it returns.
    fn map_get_or_insert_computed(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let key = args.first().cloned().unwrap_or(Value::Undefined);
        let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
        if !callback.is_callable() {
            return Err(RuntimeError::TypeError(
                "Map.prototype.getOrInsertComputed callback is not a function".to_string(),
            ));
        }
        let Value::Object(obj_ref) = this else {
            return Err(RuntimeError::TypeError(
                "Map.prototype.getOrInsertComputed called on a non-object".to_string(),
            ));
        };
        // Canonicalise before the lookup so the callback receives the key the
        // map would store (`-0` becomes `+0`).
        let canonical = match &key {
            Value::Number(n) if *n == 0.0 => Value::Number(0.0),
            other => other.clone(),
        };
        let existing = obj_ref
            .borrow().as_map()
            .and_then(|map| map.get(&canonical));
        if let Some(existing) = existing {
            return Ok(existing);
        }
        let value = self.invoke(
            &callback,
            Value::Undefined,
            std::slice::from_ref(&canonical),
            module,
        )?;
        let mut borrowed = obj_ref.borrow_mut();
        let map = borrowed.as_map_mut()
            .expect("try_map_method checked the receiver");
        map.set(canonical, value.clone());
        Ok(value)
    }

    /// `Map.groupBy(items, callbackfn)` (ES2024 `array-grouping`).
    ///
    /// Not part of the ES6 target, but the pinned test262 already ships it and
    /// it is the same iteration + callback machinery the `Map` constructor
    /// needs. Keys are used as-is (`SameValueZero`), with `-0` normalised —
    /// there is no `ToPropertyKey` coercion.
    /// `%TypedArray%.from(source, mapfn, thisArg)`（ES 22.2.2.1）。
    ///
    /// 三步：迭代出元素 → 可选回调（会跑用户代码）→ `new C(len)` 再写入。
    /// 回调期间 `items` 只活在 Rust 局部，故必须入根（收集器看不见机器栈）。
    /// `CreateDataPropertyOrThrow(target, k, value)` (ES 7.3.3) —— `Array.from`
    /// 与 `Array.of` 往结果里放元素用的就是它（不是 `[[Set]]`：子类构造器把
    /// 索引 0 定义成不可写/不可配置时，这里必须抛 TypeError）。
    fn create_data_property_or_throw(
        &mut self,
        target: &Value,
        index: usize,
        value: Value,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        let Value::Object(obj_ref) = target else {
            return Err(RuntimeError::TypeError(
                "CreateDataProperty on a non-object".to_string(),
            ));
        };
        let obj_ref = *obj_ref;
        let key = PropertyKey::element(&mut self.heap, index as u64);
        // Proxy：`[[DefineOwnProperty]]` 会跑 `defineProperty` trap，trap 抛就抛、
        // 答 falsish 就是 TypeError（`of/return-abrupt-from-data-property-using-proxy`）。
        // 这条只有 VM 能走，内置的 `define_property` 看不到 trap。
        let is_proxy = obj_ref.borrow().is_proxy();
        if is_proxy {
            if let Some((proxy_target, _handler, trap)) =
                self.proxy_trap(target, "defineProperty", module)?
            {
                let key_value = Self::key_to_value(&mut self.heap, &key);
                let desc = crate::vm::convert::descriptor_to_value(
                    &mut self.heap,
                    Some(crate::vm::property::PropertyDescriptor::data_descriptor(
                        value,
                    )),
                );
                let ok = self.invoke(
                    &trap,
                    proxy_target.clone(),
                    &[proxy_target, key_value, desc],
                    module,
                )?;
                if !ok.to_boolean() {
                    return Err(RuntimeError::TypeError(format!(
                        "'defineProperty' on proxy: trap returned falsish for property '{index}'"
                    )));
                }
                return Ok(());
            }
        }
        obj_ref
            .borrow_mut()
            .define_property(
                &mut self.heap,
                key,
                crate::vm::property::PropertyDescriptor::data_descriptor(value),
            )
            .map_err(|_| {
                RuntimeError::TypeError(format!("Cannot define property '{index}'"))
            })?;
        Ok(())
    }

    /// `LengthOfArrayLike` for `Array.from`'s array-like branch，封顶到迭代预算
    /// （与 `array_like_length` 同一个数）：只声称 `length = 2**32-1` 的接收者
    /// 不该把一次调用变成四十亿次 `[[Get]]`。
    fn array_from_length(&mut self, source: &Value, module: &Module) -> Result<usize, RuntimeError> {
        let key = PropertyKey::well_known("length").expect("well-known name");
        let value = self.get_member(source, &key, module)?;
        let primitive = match &value {
            Value::Object(_) => self.to_primitive(&value, "number", module)?,
            other => other.clone(),
        };
        let len = crate::vm::convert::to_length_throwing(&primitive)?;
        Ok(len.min(1 << 24) as usize)
    }

    /// `Array.from(items, mapfn, thisArg)` (ES 23.1.2.1).
    ///
    /// 两条分支，选择靠 `GetMethod(items, @@iterator)`：
    ///
    /// * **可迭代**：`Construct(C)`（**不带参数**）造结果，逐个
    ///   `CreateDataPropertyOrThrow(A, k, value)`，结束时 `Set(A, "length", k)`；
    ///   任一步抛出要先 `IteratorClose`。
    /// * **类数组**：`ToObject` → `ToLength(Get(…, "length"))` →
    ///   `Construct(C, «len»)` → 逐索引 `[[Get]]` + `CreateDataPropertyOrThrow`。
    ///
    /// `C = this`：`Array.from.call(Object, [])` 得到的是 `Object` 实例
    /// （`source-object-constructor`），非构造器则退回 `ArrayCreate`。
    fn array_from(
        &mut self,
        this: &Value,
        source: &Value,
        mapfn: &Value,
        this_arg: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // 第 2 步：`mapfn` 不是 undefined 时必须可调用（Symbol / null 都是
        // TypeError，不是"忽略"）。
        let mapping = !mapfn.is_undefined();
        if mapping && !(mapfn.is_callable()) {
            return Err(RuntimeError::TypeError(
                "Array.from: the map function is not callable".to_string(),
            ));
        }
        // 第 3/4 步：`GetMethod(items, @@iterator)`；`null`/`undefined` 在这里
        // 就按 `RequireObjectCoercible` 抛 TypeError。
        if matches!(source, Value::Undefined | Value::Null) {
            return Err(RuntimeError::TypeError(
                "Array.from: items is null or undefined".to_string(),
            ));
        }
        let ctor_is_constructor = self.is_constructor(this, module);
        // 引擎内部的**原生迭代器**（`arr.values()`、`matchAll` 的结果）自己就是
        // 迭代器对象（规范里靠 `%IteratorPrototype%[@@iterator]` 返回 `this`），
        // 直接用它当迭代器 —— **不能**在这里抽干：`ArrayLike` 状态要跑
        // `[[Get]]`，那只有 `iterator_next` 能做。
        let is_native_iterator = match source {
            Value::Object(obj_ref) => obj_ref.borrow().as_native_iterator().is_some(),
            _ => false,
        };
        let iterator = if is_native_iterator {
            Some(source.clone())
        } else {
            let factory = self.get_member(source, &iterator_symbol_key(), module)?;
            if factory.is_callable() {
                Some(self.make_iterator_with(source.clone(), factory, module)?)
            } else {
                None
            }
        };
        if let Some(iterator) = iterator {
            let _root_iterator = self.root(&iterator);
            // 5.a：`Construct(C)` —— 规范在这里**不传** length。
            let target = if ctor_is_constructor {
                self.construct(this, &[], module)?
            } else {
                Value::Object(self.heap.alloc(Object::Array(
                    crate::vm::object::ArrayObject::from_vec(Vec::new()),
                )))
            };
            let _root_target = self.root(&target);
            let mut k = 0usize;
            loop {
                let (value, done) = match self.iterator_next(iterator.clone(), None, module) {
                    Ok(step) => step,
                    Err(err) => {
                        let _ = self.iterator_close(iterator.clone(), None, true, module);
                        return Err(err);
                    }
                };
                if done {
                    break;
                }
                let _root_value = self.root(&value);
                let mapped = if mapping {
                    match self.invoke(
                        mapfn,
                        this_arg.clone(),
                        &[value, Value::Number(k as f64)],
                        module,
                    ) {
                        Ok(mapped) => mapped,
                        Err(err) => {
                            let _ = self.iterator_close(iterator.clone(), None, true, module);
                            return Err(err);
                        }
                    }
                } else {
                    value
                };
                if let Err(err) = self.create_data_property_or_throw(&target, k, mapped, module) {
                    let _ = self.iterator_close(iterator.clone(), None, true, module);
                    return Err(err);
                }
                k += 1;
            }
            let length_key = PropertyKey::well_known("length").expect("well-known name");
            self.set_member(&target, length_key, Value::Number(k as f64), module)?;
            return Ok(target);
        }
        // 6. 类数组分支。
        let array_like = crate::vm::convert::to_object(&mut self.heap, source)?;
        let len = self.array_from_length(&array_like, module)?;
        let target = if ctor_is_constructor {
            self.construct(this, &[Value::Number(len as f64)], module)?
        } else {
            Value::Object(self.heap.alloc(Object::Array(
                crate::vm::object::ArrayObject::from_vec(Vec::new()),
            )))
        };
        let _root_target = self.root(&target);
        for k in 0..len {
            let key = PropertyKey::element(&mut self.heap, k as u64);
            let value = self.get_member(&array_like, &key, module)?;
            let mapped = if mapping {
                self.invoke(
                    mapfn,
                    this_arg.clone(),
                    &[value, Value::Number(k as f64)],
                    module,
                )?
            } else {
                value
            };
            self.create_data_property_or_throw(&target, k, mapped, module)?;
        }
        let length_key = PropertyKey::well_known("length").expect("well-known name");
        self.set_member(&target, length_key, Value::Number(len as f64), module)?;
        Ok(target)
    }

    /// `Array.of(...items)` (ES 23.1.2.3)：`Construct(C, «len»)`（非构造器则
    /// `ArrayCreate`），逐索引 `CreateDataPropertyOrThrow`，最后定 `length`
    /// （构造器可能给出一个长度不对的结果对象）。
    fn array_of(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let len = args.len();
        let target = if self.is_constructor(this, module) {
            self.construct(this, &[Value::Number(len as f64)], module)?
        } else {
            Value::Object(self.heap.alloc(Object::Array(
                crate::vm::object::ArrayObject::from_vec(Vec::new()),
            )))
        };
        let _root_target = self.root(&target);
        for (k, value) in args.iter().enumerate() {
            self.create_data_property_or_throw(&target, k, value.clone(), module)?;
        }
        let length_key = PropertyKey::well_known("length").expect("well-known name");
        self.set_member(&target, length_key, Value::Number(len as f64), module)?;
        Ok(target)
    }

    fn typed_array_from(
        &mut self,
        ctor: &Value,
        source: &Value,
        mapfn: &Value,
        this_arg: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // ES 22.2.2.1：mapfn 的可调用性检查在读取 source.iterator 之前。
        if !mapfn.is_undefined() && !mapfn.is_callable() {
            return Err(RuntimeError::TypeError(
                "TypedArray.from: mapfn is not callable".to_string(),
            ));
        }
        // ES 22.2.2.1 步骤 3–6：`this` 是目标构造器，实例由它的 `@@species`
        // 决定（`TypedArray.from.call(MyArray, …)` 因此会造出 MyArray）。
        let ctor = self.typed_array_species_ctor(ctor, module)?;
        let mut items: Vec<Value> = Vec::new();
        // IsArrayLike：先读 length（getter 可抛），有 length 就走下标路径，
        // 否则才取 @@iterator。
        let length = self.get_member(source, &PropertyKey::well_known("length").expect("well-known name"), module)?;
        let array_like = !length.is_undefined();
        if array_like {
            // ES 22.2.2.1 步骤 7：`ToLength(Get(arrayLike, "length"))` ——
            // `length` 可能是对象，它的 `ToNumber` 是可观察操作（用户的
            // `valueOf` 会跑、`Symbol` 要抛 TypeError）。
            let len = {
                let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
                let number = ops.to_number(&length)?;
                crate::vm::convert::to_length_from_number(number)
            };
            for i in 0..len {
                let key = PropertyKey::element(&mut self.heap, i as u64);
                items.push(self.get_member(source, &key, module)?);
            }
        } else {
            let iter = self.make_iterator(source.clone(), module)?;
            loop {
                let (value, done) = self.iterator_next(iter.clone(), None, module)?;
                if done {
                    break;
                }
                items.push(value);
            }
        }
        if mapfn.is_callable() {
            let mut acc = self.roots();
            for v in items.iter() {
                acc.push(v);
            }
            for (i, v) in items.iter_mut().enumerate() {
                let mapped = self.invoke(
                    mapfn,
                    this_arg.clone(),
                    &[v.clone(), Value::Number(i as f64)],
                    module,
                )?;
                *v = mapped;
                acc.push(v);
            }
        }
        let new_ta = self.construct(&ctor, &[Value::Number(items.len() as f64)], module)?;
        // ES 22.2.2.1 步骤 10–11：结果必须是 TypedArray，且长度不能比源短。
        self.check_typed_array_from_result(&new_ta, items.len())?;
        let _root = self.root(&new_ta);
        if let Value::Object(o) = &new_ta {
            // `IntegerIndexedElementSet` 的 `ToNumber` 是可观察操作（用户的
            // `valueOf` 会跑、`Symbol` 要抛 TypeError），必须在 VM 侧做。
            let mut numbers = Vec::with_capacity(items.len());
            for v in items.iter() {
                let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
                numbers.push(ops.to_number(v)?);
            }
            let mut b = o.borrow_mut();
            if let Some(ta) = b.as_typed_array_mut() {
                for (i, n) in numbers.iter().enumerate() {
                    ta.set_element(i, Value::Number(*n));
                }
            }
        }
        Ok(new_ta)
    }

    /// `@@species` 的查找（ES 22.2.2.1 步骤 3–6 / 22.2.2.2 步骤 2–5）：
    /// `S = Get(C, @@species)`；`undefined` / `null` → `S = C`；`S` 不可构造
    /// → TypeError。
    fn typed_array_species_ctor(
        &mut self,
        ctor: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let species = self.get_member(ctor, &crate::vm::symbols::species_symbol_key(), module)?;
        let species = if species.is_undefined() || species.is_null() {
            ctor.clone()
        } else {
            species
        };
        if !self.is_constructor(&species, module) {
            return Err(RuntimeError::TypeError(
                "TypedArray.from/of: @@species is not a constructor".to_string(),
            ));
        }
        Ok(species)
    }

    /// `TypedArray.from` / `of` 的结果校验（ES 22.2.2.1 步骤 10–11 /
    /// 22.2.2.2 步骤 6–7）。
    ///
    /// 自定义的 `@@species` 构造器可能返回**不是** TypedArray 的对象，或者
    /// 长度比源短的 TypedArray —— 两者都是 TypeError。
    fn check_typed_array_from_result(
        &self,
        result: &Value,
        source_len: usize,
    ) -> Result<(), RuntimeError> {
        let Value::Object(obj_ref) = result else {
            return Err(RuntimeError::TypeError(
                "TypedArray.from/of: the constructor did not return an object".to_string(),
            ));
        };
        let borrowed = obj_ref.borrow();
        let Some(ta) = borrowed.as_typed_array() else {
            return Err(RuntimeError::TypeError(
                "TypedArray.from/of: the constructor did not return a TypedArray".to_string(),
            ));
        };
        if ta.length < source_len {
            return Err(RuntimeError::TypeError(
                "TypedArray.from/of: the constructor returned a smaller TypedArray".to_string(),
            ));
        }
        Ok(())
    }

    /// `%TypedArray%.of(...items)`（ES 22.2.2.2）：`new C(items.length)` 后写入。
    fn typed_array_of(
        &mut self,
        ctor: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // ES 22.2.2.2 步骤 2–5：同 `from`，实例由 `@@species` 决定。
        let ctor = self.typed_array_species_ctor(ctor, module)?;
        let new_ta = self.construct(&ctor, &[Value::Number(args.len() as f64)], module)?;
        // ES 22.2.2.2 步骤 6–7：同 `from`。
        self.check_typed_array_from_result(&new_ta, args.len())?;
        let _root = self.root(&new_ta);
        if let Value::Object(o) = &new_ta {
            // 同 `from`：元素的 `ToNumber` 可观察（`Symbol` 要抛 TypeError）。
            let mut numbers = Vec::with_capacity(args.len());
            for v in args.iter() {
                let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
                numbers.push(ops.to_number(v)?);
            }
            let mut b = o.borrow_mut();
            if let Some(ta) = b.as_typed_array_mut() {
                for (i, n) in numbers.iter().enumerate() {
                    ta.set_element(i, Value::Number(*n));
                }
            }
        }
        Ok(new_ta)
    }

    fn map_group_by(
        &mut self,
        items: &Value,
        callback: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if !callback.is_callable() {
            return Err(RuntimeError::TypeError(
                "Map.groupBy callback is not a function".to_string(),
            ));
        }
        let map_obj = crate::vm::object::MapObject::new(Some(self.builtin_proto("Map")));
        let map_val = Value::Object(self.heap.alloc(Object::Map(map_obj)));
        // 宿主侧入根：`map_val` 跨下面的 `invoke` 循环存活，而每次 `invoke` 都会
        // 跑用户回调到达 GC 安全点。收集器看不见机器栈，不登记会被回收。
        let _root_map = self.root(&map_val);
        let iter = self.make_iterator(items.clone(), module)?;
        let mut index = 0usize;
        loop {
            let (value, done) = self.iterator_next(iter.clone(), None, module)?;
            if done {
                break;
            }
            let key = self.invoke(
                callback,
                Value::Undefined,
                &[value.clone(), Value::Number(index as f64)],
                module,
            )?;
            index += 1;
            let Value::Object(obj_ref) = &map_val else {
                unreachable!("Map.groupBy builds its own Map")
            };
            let mut borrowed = obj_ref.borrow_mut();
            let map = borrowed.as_map_mut()
                .expect("Map.groupBy builds its own Map");
            // Each group is a plain array appended to in encounter order.
            let group = map.get(&key);
            match group {
                Some(Value::Object(list)) => {
                    if let Some(arr) = list.borrow_mut().as_array_mut()
                    {
                        arr.push(value)?;
                    }
                }
                _ => {
                    let arr = ArrayObject::from_vec(vec![value]);
                    map.set(key, Value::Object(self.heap.alloc(Object::Array(arr))));
                }
            }
        }
        Ok(map_val)
    }

    /// `Map.prototype.forEach(cb, thisArg)` (ES 23.1.3.5).
    ///
    /// The callback receives `(value, key, map)` — note the order — and the
    /// walk goes through `entry_from` so entries added while it runs are
    /// visited and deleted ones are skipped.
    fn map_for_each(
        &mut self,
        map_val: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let callback = args.first().cloned().unwrap_or(Value::Undefined);
        if !callback.is_callable() {
            return Err(RuntimeError::TypeError(
                "Map.prototype.forEach callback is not a function".to_string(),
            ));
        }
        let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
        let Value::Object(obj_ref) = map_val else {
            return Err(RuntimeError::TypeError(
                "Map.prototype.forEach called on a non-object".to_string(),
            ));
        };
        let mut idx = 0;
        loop {
            // The borrow must end before the callback runs: it may well mutate
            // the map (`m.forEach(function () { m.delete(1) })`).
            let step = {
                let borrowed = obj_ref.borrow();
                borrowed.as_map()
                    .and_then(|map| map.entry_from(idx))
            };
            let Some((next, key, value)) = step else {
                break;
            };
            idx = next + 1;
            self.invoke(
                &callback,
                this_arg.clone(),
                &[value, key, map_val.clone()],
                module,
            )?;
        }
        Ok(Value::Undefined)
    }

    /// `Map.prototype.entries()` / `keys()` / `values()` (ES 23.1.3.4–7).
    ///
    /// The result is *live*: it keeps the map, not a snapshot.
    pub(crate) fn map_iterator(
        &mut self,
        map_val: &Value,
        method: &str,
        _module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::iterator::{MapIterKind, NativeIteratorState};
        let kind = match method {
            "keys" => MapIterKind::Key,
            "values" => MapIterKind::Value,
            _ => MapIterKind::Entry,
        };
        let Value::Object(obj_ref) = map_val else {
            return Err(RuntimeError::TypeError(format!(
                "Map.prototype.{method} called on a non-object"
            )));
        };
        if obj_ref.borrow().kind() != ObjectKind::Map {
            return Err(RuntimeError::TypeError(format!(
                "Map.prototype.{method} called on an incompatible receiver"
            )));
        }
        let iter_val = self.new_native_iterator(NativeIteratorState::Map {
                map: *obj_ref,
                kind,
                idx: 0,
                done: false,
            });
        Ok(iter_val)
    }

    /// `new Map([iterable])` (ES 23.1.1.1).
    ///
    /// The iterable is consumed through the real iteration protocol, and every
    /// item is read with `[[Get]]` — `new Map([{ get 0() {…} }])` runs the
    /// getter.
    fn map_construct(
        &mut self,
        constructor_val: &Value,
        args: &[Value],
        new_target: Option<&Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let proto = self.prototype_from_constructor(constructor_val, new_target);
        let prototype = match &proto {
            Some(Value::Object(p)) => Some(*p),
            _ => Some(self.builtin_proto("Map")),
        };
        let map_obj = crate::vm::object::MapObject::new(prototype);
        let map_val = Value::Object(self.heap.alloc(Object::Map(map_obj)));
        // 宿主侧入根：下面 `make_iterator` / 回调会一路跑字节码到达 GC 安全点，
        // 而这个 map 只活在 Rust 局部变量里（收集器看不见机器栈）。
        let _root_map = self.root(&map_val);

        let iterable = args.first().cloned().unwrap_or(Value::Undefined);
        if !matches!(iterable, Value::Undefined | Value::Null) {
            let iter = self.make_iterator(iterable, module)?;
            // Step 9.a: the adder is looked up *once*, through `[[Get]]`, and
            // it is a subclass's `set` when there is one
            // (`iterable-calls-set.js`, `get-set-method-failure.js`).
            let adder = match self.get_member(&map_val, &PropertyKey::well_known("set").expect("well-known name"), module) {
                Ok(adder) => adder,
                Err(err) => {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(err);
                }
            };
            if !adder.is_callable() {
                self.iterator_close(iter, None, true, module)?;
                return Err(RuntimeError::TypeError(
                    "Map constructor: 'set' is not callable".to_string(),
                ));
            }
            // `adder` 同样是宿主侧局部量，而整个循环里每次 `iterator_next`
            // 都可能跑用户代码 ⇒ 必须入根。
            let _root_adder = self.root(&adder);
            loop {
                // 9.b–d: `IteratorStep` + `IteratorValue`, and 9.l: any abrupt
                // completion closes the iterator before it is propagated.
                let (item, done) = match self.iterator_next(iter.clone(), None, module) {
                    Ok(step) => step,
                    Err(err) => {
                        self.iterator_close(iter, None, true, module)?;
                        return Err(err);
                    }
                };
                if done {
                    break;
                }
                // Step 9.f: a non-object item is a TypeError (unlike
                // `Object.fromEntries`, `Map` takes no primitives).
                if !item.is_object() {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(RuntimeError::TypeError(
                        "Map constructor: iterator value is not an entry object".to_string(),
                    ));
                }
                // 9.g–k: `Get(item, "0")` / `Get(item, "1")` run accessors, and
                // the adder is called with the new map as `this`.
                let key = match self.get_member(&item, &PropertyKey::from_index(0), module) {
                    Ok(key) => key,
                    Err(err) => {
                        self.iterator_close(iter, None, true, module)?;
                        return Err(err);
                    }
                };
                let value = match self.get_member(&item, &PropertyKey::from_index(1), module) {
                    Ok(value) => value,
                    Err(err) => {
                        self.iterator_close(iter, None, true, module)?;
                        return Err(err);
                    }
                };
                if let Err(err) = self.invoke(&adder, map_val.clone(), &[key, value], module) {
                    self.iterator_close(iter, None, true, module)?;
                    return Err(err);
                }
            }
        }
        Ok(map_val)
    }

    /// A promise as a `Value` (the coercion to `dyn JSObject` has to happen
    /// where the target type is known).
    fn promise_value(promise: &Gc<Object>) -> Value {
        Value::Object(*promise)
    }

    /// A fresh promise with the engine's `Promise.prototype`.
    fn new_promise(&mut self) -> Gc<Object> {
        let proto = self.builtin_proto("Promise");
        let id = self.state.next_promise_id;
        self.state.next_promise_id += 1;
        let promise = self
            .heap
            .alloc(Object::Promise(PromiseObject::new(Some(proto), id)));
        self.state.promises.insert(id, promise);
        promise
    }

    /// `Promise.resolve(value)` / `Promise.reject(reason)` / `Promise.all` /
    /// `race` / `allSettled` / `any` — the statics that need the VM (they either
    /// register a promise or have to call user `then` methods).
/// 六个 `Promise` 静态方法各自是一个函数指针，由 `VmSlot::entry()` 在注册期
/// 解析进 `NativeEntry::Vm`。这里不再按名字 `match`——「是哪个方法」在注册
/// 时已经由 `VmSlot` 决定。
pub(crate) fn promise_static_resolve(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    module: &Module,
) -> Result<Value, RuntimeError> {
    // `Promise.resolve` (27.2.4.6) 与 `PromiseResolve` (27.2.4.7):
    // `this` 必须是对象；已经是本构造器的 promise 则原样返回，
    // 其余情况走 capability 的 `[[Resolve]]`。
    if !matches!(this, Value::Object(_)) {
        return Err(RuntimeError::TypeError(
            "Promise.resolve called on a non-object".to_string(),
        ));
    }
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    if let Some(existing) = vm.as_promise(&value) {
        let constructor_key = PropertyKey::intern(&mut vm.heap, "constructor");
        let constructor = vm.get_member(&value, &constructor_key, module)?;
        if constructor.strict_eq(this) {
            return Ok(VM::promise_value(&existing));
        }
    }
    let capability = vm.new_promise_capability(this, module)?;
    vm.invoke(&capability.resolve, Value::Undefined, &[value], module)?;
    Ok(capability.promise)
}

pub(crate) fn promise_static_reject(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    module: &Module,
) -> Result<Value, RuntimeError> {
    let capability = vm.new_promise_capability(this, module)?;
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    vm.invoke(&capability.reject, Value::Undefined, &[value], module)?;
    Ok(capability.promise)
}

// 四个组合方法要读 `this.resolve`（ES 27.2.4.x 第 3 步），所以调用的
// `this` 必须传进来：`Promise.all.call(BadPromise, it)` 用的是 `BadPromise.resolve`。
pub(crate) fn promise_static_all(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    module: &Module,
) -> Result<Value, RuntimeError> {
    vm.promise_aggregate(AggregateKind::All, this, args, module)
}

pub(crate) fn promise_static_race(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    module: &Module,
) -> Result<Value, RuntimeError> {
    vm.promise_aggregate(AggregateKind::Race, this, args, module)
}

pub(crate) fn promise_static_all_settled(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    module: &Module,
) -> Result<Value, RuntimeError> {
    vm.promise_aggregate(AggregateKind::AllSettled, this, args, module)
}

pub(crate) fn promise_static_any(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    module: &Module,
) -> Result<Value, RuntimeError> {
    vm.promise_aggregate(AggregateKind::Any, this, args, module)
}

    /// 只保留可调用的回调（函数现在都是对象）。
    fn box_callable(&mut self, value: Option<&Value>) -> Option<Value> {
        value.filter(|v| v.is_callable()).cloned()
    }

    /// `Promise.prototype.then`（ES 27.2.5.4）。归属由函数身份决定，接收者
    /// 只在这里做 brand check；`this` 是用户方法时根本不会走到这里。
    pub(crate) fn promise_proto_then(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let Some(promise) = self.as_promise(this) else {
            return Err(RuntimeError::TypeError(
                "Promise.prototype.then called on a non-promise".to_string(),
            ));
        };
        let on_fulfilled = self.box_callable(args.first());
        let on_rejected = self.box_callable(args.get(1));
        self.promise_then(&promise, on_fulfilled, on_rejected, module)
    }

    /// `Promise.prototype.catch`（ES 27.2.5.4）：非 promise 接收者也合法 ——
    /// 规范第 2 步直接 `Invoke(this, "then", « undefined, onRejected »)`。
    pub(crate) fn promise_proto_catch(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let Some(promise) = self.as_promise(this) else {
            let then_key = PropertyKey::well_known("then").expect("well-known name");
            let then = self.get_member(this, &then_key, module)?;
            let on_rejected = args.first().cloned().unwrap_or(Value::Undefined);
            return self.invoke(
                &then,
                this.clone(),
                &[Value::Undefined, on_rejected],
                module,
            );
        };
        let on_rejected = self.box_callable(args.first());
        self.promise_then(&promise, None, on_rejected, module)
    }

    /// `Promise.prototype.finally`（ES 27.2.5.3）：回调包成两个 registry id
    /// 的内建包装函数，真正调用发生在 reaction 出队时。
    pub(crate) fn promise_proto_finally(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let Some(promise) = self.as_promise(this) else {
            return Err(RuntimeError::TypeError(
                "Promise.prototype.finally called on a non-promise".to_string(),
            ));
        };
        let Some(callback) = self.box_callable(args.first()) else {
            return self.promise_then(&promise, None, None, module);
        };
        let id = self.state.next_finally_id;
        self.state.next_finally_id += 1;
        self.state.finally_handlers.insert(id, callback);
        let fulfilled = Self::native_state_fn(
            &mut self.heap,
            &format!("__promise_finally__{id}_f"),
            crate::vm::native::NativeState::PromiseFinally { id, on_rejected: false },
        1, "");
        let rejected = Self::native_state_fn(
            &mut self.heap,
            &format!("__promise_finally__{id}_r"),
            crate::vm::native::NativeState::PromiseFinally { id, on_rejected: true },
        1, "");
        self.promise_then(&promise, Some(fulfilled), Some(rejected), module)
    }

    /// 同上，但把状态装进函数对象（id 不再藏在名字里）。
    fn native_state_fn(heap: &mut Heap, name: &str, state: crate::vm::native::NativeState, length: usize, display: &str) -> Value {
        let obj = NativeFunctionObject::new(name, crate::vm::native::NativeEntry::State(state), length, display);
        Value::Object(heap.alloc(Object::NativeFunction(obj)))
    }

    /// `await src` (ES 27.7.5.3): convert `src` to a promise, wait for it, then
    /// answer its fulfilment value or rethrow its reason.
    ///
    /// "Wait" here means draining the microtask queue until the promise settles:
    /// the engine has no event loop, so the only thing that can ever settle a
    /// promise is one of those jobs, which makes the loop convergent. A promise
    /// that can never settle (nothing left in the queue) leaves `undefined`.
    fn await_value(&mut self, src: Value, module: &Module) -> Result<Value, RuntimeError> {
        let promise = match self.as_promise(&src) {
            Some(p) => p,
            None => {
                let p = self.new_promise();
                self.promise_resolve(&p, src, module);
                p
            }
        };
        loop {
            let (state, value) = {
                let borrowed = promise.borrow();
                let p = borrowed.as_promise().expect("promise");
                (p.state, p.value.clone())
            };
            match state {
                PromiseState::Fulfilled => return Ok(value),
                PromiseState::Rejected => return Err(RuntimeError::Thrown(value)),
                PromiseState::Pending => {
                    if self.state.promise_jobs.is_empty() {
                        return Ok(Value::Undefined);
                    }
                    self.run_promise_jobs(module)?;
                }
            }
        }
    }

    /// The promise resolution procedure (`ResolvePromise`, ES 27.2.1.3.2) as
    /// far as this engine can go: adopt a real promise, queue a job for a
    /// foreign thenable, otherwise fulfil.
    pub(crate) fn promise_resolve(
        &mut self,
        promise: &Gc<Object>,
        value: Value,
        module: &Module,
    ) {
        if self.claim_promise_resolution(promise) {
            self.promise_resolve_inner(promise, value, module);
        }
    }

    /// Resolve using a fresh resolving-function pair (the one created by
    /// `PromiseResolveThenableJob`): its own `AlreadyResolved` is unset, so
    /// settlement proceeds even though the original pair was claimed.
    pub(crate) fn claim_promise_job_resolution(&mut self, id: u64) -> bool {
        self.state.promise_job_resolutions.insert(id)
    }

    pub(crate) fn promise_resolve_job(
        &mut self,
        promise: &Gc<Object>,
        value: Value,
        resolution: u64,
        module: &Module,
    ) {
        if self.claim_promise_job_resolution(resolution) {
            self.promise_resolve_inner(promise, value, module);
        }
    }

    fn promise_resolve_inner(
        &mut self,
        promise: &Gc<Object>,
        value: Value,
        module: &Module,
    ) {
        // The Promise Resolve Function follows spec step 6 for self-resolution
        // and then always reads `then` — even for a native promise, whose
        // `then` may have been overridden. The `IsPromise` fast path belongs
        // only to the `PromiseResolve` abstract operation (`Promise.resolve`).
        if let Some(existing) = self.as_promise(&value) {
            if Gc::ptr_eq(&existing, promise) {
                let reason = crate::vm::realm::runtime_error_to_js_error(
                    &mut self.heap,
                    &RuntimeError::TypeError("Chaining cycle detected".to_string()),
                );
                self.promise_settle(promise, PromiseState::Rejected, reason);
                return;
            }
        }
        if matches!(value, Value::Object(_)) {
            match self.get_member(
                &value,
                &PropertyKey::well_known("then").expect("well-known name"),
                module,
            ) {
                Ok(then) => {
                    if then.is_callable() {
                        // ES 27.2.1.9 captures `thenAction` when the job is
                        // enqueued; changing `then` afterwards must not matter.
                        self.state.promise_jobs.push_back(PromiseJob::Thenable {
                            promise: *promise,
                            thenable: value,
                            then,
                        });
                        return;
                    }
                }
                Err(err) => {
                    let reason = self.error_value(err);
                    self.promise_settle(promise, PromiseState::Rejected, reason);
                    return;
                }
            }
        }
        self.promise_settle(promise, PromiseState::Fulfilled, value);
    }

    /// ES 27.2.1.5 `NewPromiseCapability(C)`.
    ///
    /// Constructs `new C(executor)` and answers the `resolve` / `reject` the
    /// constructor handed to the executor. `C` not being a constructor is a
    /// **synchronous** TypeError (step 3.b) — that is why this returns `Result`
    /// rather than rejecting a promise.
    fn new_promise_capability(
        &mut self,
        constructor: &Value,
        module: &Module,
    ) -> Result<PromiseCapability, RuntimeError> {
        // 27.2.1.5 第 3.b 步：`C` 不是构造器时是 **TypeError** —— 不能把
        // `undefined` 直接丢给 `construct`，那会以 ReferenceError 冒出来
        // （`Promise/{all,race,resolve,reject}/ctx-non-ctor`）。
        if !self.is_constructor(constructor, module) {
            return Err(RuntimeError::TypeError(
                "Promise capability: the constructor argument is not a constructor".to_string(),
            ));
        }
        let id = self.state.next_capability_id;
        self.state.next_capability_id += 1;
        let executor =
            Self::native_state_fn(
                &mut self.heap,
                &format!("__promise_capability_executor__{id}"),
                crate::vm::native::NativeState::PromiseCapability(id),
            2, "");
        let promise = self.construct(constructor, &[executor], module)?;
        let capability = self.state.capabilities.remove(&id).ok_or_else(|| {
            RuntimeError::TypeError(
                "Promise constructor did not call the capability executor".to_string(),
            )
        })?;
        let callable = |v: &Value| v.is_callable();
        if !callable(&capability.resolve) || !callable(&capability.reject) {
            return Err(RuntimeError::TypeError(
                "Promise capability executor did not provide callable resolve/reject".to_string(),
            ));
        }
        Ok(PromiseCapability {
            promise,
            ..capability
        })
    }

    /// `Promise.all` / `race` / `allSettled` / `any` (ES 27.2.4.1 … .4).
    ///
    /// Elements are consumed **incrementally**: each `next()` is run through
    /// `C.resolve` and wired with `then` before the following one is pulled, which
    /// is what `PerformPromiseAll` prescribes.
    ///
    /// The old shape materialised the iterable first. That was wrong twice over:
    /// an iterator that never reports `done` grew the element vector without
    /// bound (the memory guard caught 14 test262 cases that way), and `C.resolve`
    /// was never consulted at all, so `Promise.all.call(BadPromise, …)` never
    /// called `BadPromise.resolve` — whose throwing is exactly what those tests
    /// assert on.
    fn promise_aggregate(
        &mut self,
        kind: AggregateKind,
        constructor: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // `NewPromiseCapability(C)` (ES 27.2.1.5). `C` not being a constructor is a
        // synchronous TypeError (step 3.b), not a rejection.
        let capability = self.new_promise_capability(constructor, module)?;
        let promise = capability.promise.clone();
        let id = self.state.next_aggregation_id;
        self.state.next_aggregation_id += 1;
        self.state.aggregations.insert(
            id,
            PromiseAggregation {
                kind,
                capability,
                // 1 = the loop's own share (27.2.4.1.1 step 4: `[[Value]]: 1`).
                remaining: 1,
                values: Vec::new(),
                called: Vec::new(),
                done: false,
            },
        );
        let callable = |v: &Value| v.is_callable();
        // `GetPromiseResolve(C)` (27.2.4.1.1 step 3): a fake constructor may
        // override `resolve`, and its abrupt completion rejects the result.
        let resolve_key = PropertyKey::intern(&mut self.heap, "resolve");
        let resolve_fn = match self.get_member(constructor, &resolve_key, module) {
            Ok(f) if callable(&f) => f,
            Ok(_) => {
                let reason = self.error_value(RuntimeError::TypeError(
                    "Promise resolve is not a function".to_string(),
                ));
                self.settle_aggregate(id, false, reason, module)?;
                return Ok(promise);
            }
            Err(err) => {
                let reason = self.error_value(err);
                self.settle_aggregate(id, false, reason, module)?;
                return Ok(promise);
            }
        };
        let iterable = args.first().cloned().unwrap_or(Value::Undefined);
        let iterator = match self.make_iterator(iterable, module) {
            Ok(iter) => iter,
            Err(err) => {
                let reason = self.error_value(err);
                self.settle_aggregate(id, false, reason, module)?;
                return Ok(promise);
            }
        };
        let then_key = PropertyKey::well_known("then").expect("well-known name");
        let mut index = 0usize;
        loop {
            let (value, done) = match self.iterator_next(iterator.clone(), None, module) {
                Ok(step) => step,
                Err(err) => {
                    // The iterator itself threw: `[[Done]]` is already set, so no
                    // `IteratorClose`; just reject (27.2.4.1.1 step 4.b).
                    let reason = self.error_value(err);
                    self.settle_aggregate(id, false, reason, module)?;
                    return Ok(promise);
                }
            };
            if done {
                break;
            }
            // 4.d: reserve the slot *before* resolving, so the handler can index it.
            // The count is bumped here too (the spec does it after `Invoke(then)`):
            // a thenable that calls its `ok` **synchronously** would otherwise see
            // the sentinel-only count and settle the aggregation with a partial
            // element list. Real promises are always async, so this is invisible
            // for them and strictly safer for hostile thenables.
            if let Some(agg) = self.state.aggregations.get_mut(&id) {
                agg.values.push(Value::Undefined);
                agg.remaining += 1;
            }
            // 4.e: `Call(promiseResolve, C, « next »)`.
            let next_promise =
                match self.invoke(&resolve_fn, constructor.clone(), &[value], module) {
                    Ok(promise) => promise,
                    Err(err) => {
                        let _ = self.iterator_close(iterator.clone(), None, true, module);
                        let reason = self.error_value(err);
                        self.settle_aggregate(id, false, reason, module)?;
                        return Ok(promise);
                    }
                };
            let ok = Self::native_state_fn(
                &mut self.heap,
                &format!("__promise_agg_ok__{id}_{index}"),
                crate::vm::native::NativeState::PromiseAggregate { id, index, fulfilled: true },
            1, "");
            let err_fn = Self::native_state_fn(
                &mut self.heap,
                &format!("__promise_agg_err__{id}_{index}"),
                crate::vm::native::NativeState::PromiseAggregate { id, index, fulfilled: false },
            1, "");
            // 4.g: `Invoke(nextPromise, "then", …)` — `C.resolve` may hand back a
            // thenable, so the method is fetched instead of assuming a promise.
            let then_fn = match self.get_member(&next_promise, &then_key, module) {
                Ok(f) if callable(&f) => f,
                Ok(_) => {
                    let _ = self.iterator_close(iterator.clone(), None, true, module);
                    let reason = self.error_value(RuntimeError::TypeError(
                        "Promise resolve returned a non-thenable".to_string(),
                    ));
                    self.settle_aggregate(id, false, reason, module)?;
                    return Ok(promise);
                }
                Err(err) => {
                    let _ = self.iterator_close(iterator.clone(), None, true, module);
                    let reason = self.error_value(err);
                    self.settle_aggregate(id, false, reason, module)?;
                    return Ok(promise);
                }
            };
            if let Err(err) = self.invoke(&then_fn, next_promise, &[ok, err_fn], module) {
                let _ = self.iterator_close(iterator.clone(), None, true, module);
                let reason = self.error_value(err);
                self.settle_aggregate(id, false, reason, module)?;
                return Ok(promise);
            }
            index += 1;
        }
        // Steps 5-6: drop the loop's own share; zero means every element has
        // already settled (this is also the empty-iterable path).
        let finished = match self.state.aggregations.get_mut(&id) {
            Some(agg) => {
                agg.remaining = agg.remaining.saturating_sub(1);
                agg.remaining == 0
            }
            None => false,
        };
        if finished {
            self.finish_aggregate(id, module)?;
        }
        Ok(promise)
    }

    /// `remainingElementsCount` reached zero: settle the aggregation
    /// (ES 27.2.4.1.1 step 6 / 27.2.4.3 step 5).
    ///
    /// An empty iterable takes this path too — `remaining` starts at 1 and the
    /// end-of-loop decrement brings it to 0, so `all`/`allSettled` fulfil with an
    /// empty array, `any` rejects with an empty `AggregateError`, and `race`
    /// stays pending for ever.
    fn finish_aggregate(&mut self, id: u64, module: &Module) -> Result<(), RuntimeError> {
        let Some(agg) = self.state.aggregations.get(&id) else {
            return Ok(());
        };
        let kind = agg.kind;
        let (fulfilled, value) = match kind {
            AggregateKind::All | AggregateKind::AllSettled => {
                let values = std::mem::take(
                    &mut self
                        .state
                        .aggregations
                        .get_mut(&id)
                        .expect("checked above")
                        .values,
                );
                (
                    true,
                    Value::Object(self.heap.alloc(Object::Array(
                        crate::vm::object::ArrayObject::from_vec(values),
                    ))),
                )
            }
            AggregateKind::Any => {
                let values = std::mem::take(
                    &mut self
                        .state
                        .aggregations
                        .get_mut(&id)
                        .expect("checked above")
                        .values,
                );
                (false, self.aggregate_error(values))
            }
            AggregateKind::Race => {
                // `race` over an empty iterable stays pending for ever.
                self.state.aggregations.remove(&id);
                return Ok(());
            }
        };
        // ES 25.4.1.1.1 `IfAbruptRejectPromise`: an abrupt completion from the
        // capability's `resolve` rejects that same capability instead of
        // escaping to the caller.
        let capability = self
            .state
            .aggregations
            .get(&id)
            .map(|agg| agg.capability.clone());
        match self.settle_aggregate(id, fulfilled, value, module) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Some(capability) = capability {
                    let reason = self.error_value(err);
                    self.invoke(&capability.reject, Value::Undefined, &[reason], module)?;
                }
                Ok(())
            }
        }
    }

    /// Settle an aggregation through its capability's `resolve` / `reject`.
    ///
    /// The two are *functions* (ES 27.2.1.5): calling them is what makes a fake
    /// constructor's own `reject` observable, and it also keeps the intrinsic
    /// path honest (`__promise_resolve__<id>` assimilates thenables).
    fn settle_aggregate(
        &mut self,
        id: u64,
        fulfilled: bool,
        value: Value,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        let Some(agg) = self.state.aggregations.remove(&id) else {
            return Ok(());
        };
        let function = if fulfilled {
            agg.capability.resolve
        } else {
            agg.capability.reject
        };
        if function.is_undefined() {
            return Ok(());
        }
        self.invoke(&function, Value::Undefined, &[value], module)?;
        Ok(())
    }

    /// `AggregateError` with an `errors` array, as a JS error value.
    ///
    /// The full constructor is ES2021 and out of this engine's ES6 target, so
    /// no `AggregateError` global exists; the rejection reason still has the
    /// right shape (`name` `"AggregateError"`, own `errors`) for `Promise.any`.
    fn aggregate_error(&mut self, errors: Vec<Value>) -> Value {
        let mut value = crate::vm::realm::create_error_object(
            &mut self.heap,
            Some("All promises were rejected".to_string()),
            "AggregateError",
        );
        let array = Value::Object(self.heap.alloc(Object::Array(
            crate::vm::object::ArrayObject::from_vec(errors),
        )));
        if let Value::Object(obj) = &mut value {
            obj.borrow_mut()
                .define_property(&mut self.heap, PropertyKey::well_known("name").expect("well-known name"),
                    crate::vm::property::PropertyDescriptor::data_descriptor(Value::string(
                        "AggregateError",
                    )),
                )
                .ok();
            obj.borrow_mut()
                .define_property(&mut self.heap, PropertyKey::well_known("errors").expect("well-known name"),
                    crate::vm::property::PropertyDescriptor::data_descriptor(array),
                )
                .ok();
        }
        value
    }

    /// Run one per-element handler of an aggregation.
    ///
    /// The handler's own return value is irrelevant: what settles the result is
    /// the aggregation's `resolve` / `reject` (see `settle_aggregate`), so every
    /// path here answers `undefined`. A handler whose aggregation is already gone
    /// (settled by an earlier element) is a no-op.
    fn dispatch_aggregation(
        &mut self,
        id: u64,
        index: usize,
        fulfilled: bool,
        args: &[Value],
        module: &Module,
    ) -> Option<Result<Value, RuntimeError>> {
        let argument = args.first().cloned().unwrap_or(Value::Undefined);
        let Some(kind) = self.state.aggregations.get(&id).map(|agg| agg.kind) else {
            // 聚合已经结算（`all` 因某个元素被拒而提前 reject、`race` 已经赢了）：
            // 迟到的元素处理器必须**无操作**返回，不能掉到"未知内建函数"
            // （`all/call-resolve-element-after-return` 就是这条）。
            return Some(Ok(Value::Undefined));
        };
        if kind != AggregateKind::Race {
            let agg = self
                .state
                .aggregations
                .get_mut(&id)
                .expect("checked above");
            if agg.called.len() <= index {
                agg.called.resize(index + 1, false);
            }
            if agg.called[index] {
                return Some(Ok(Value::Undefined));
            }
            agg.called[index] = true;
        }
        // 结算路径统一走这里，省掉四份重复的 "取 result → remove → settle"。
        let settle = |vm: &mut Self, ok: bool, value: Value| -> Option<Result<Value, RuntimeError>> {
            Some(vm.settle_aggregate(id, ok, value, module).map(|()| Value::Undefined))
        };
        match kind {
            AggregateKind::All => {
                if !fulfilled {
                    // 任一元素被拒 ⇒ 结果立刻被拒（27.2.4.1.1 第 4.g.iii 步）。
                    return settle(self, false, argument);
                }
                let complete = {
                    let Some(agg) = self.state.aggregations.get_mut(&id) else {
                        return Some(Ok(Value::Undefined));
                    };
                    set_aggregate_value(&mut agg.values, index, argument);
                    agg.remaining = agg.remaining.saturating_sub(1);
                    agg.remaining == 0
                };
                if complete {
                    // 归零 = 循环已结束且所有元素都落定（见 `finish_aggregate`）。
                    return Some(self.finish_aggregate(id, module).map(|()| Value::Undefined));
                }
            }
            AggregateKind::Race => {
                // Unlike `all`, a race element function has no
                // `[[AlreadyCalled]]`: every call invokes the capability's
                // resolve/reject, even after the race has settled. Keep the
                // aggregation alive so later calls can still find it; the
                // intrinsic promise's own AlreadyResolved ignores duplicates.
                let capability = self
                    .state
                    .aggregations
                    .get(&id)
                    .map(|agg| agg.capability.clone());
                if let Some(capability) = capability {
                    if let Some(agg) = self.state.aggregations.get_mut(&id) {
                        agg.done = true;
                    }
                    let function = if fulfilled {
                        capability.resolve
                    } else {
                        capability.reject
                    };
                    return Some(
                        self.invoke(&function, Value::Undefined, &[argument], module)
                            .map(|_| Value::Undefined),
                    );
                }
                return Some(Ok(Value::Undefined));
            }
            AggregateKind::AllSettled => {
                let complete = {
                    let Some(agg) = self.state.aggregations.get_mut(&id) else {
                        return Some(Ok(Value::Undefined));
                    };
                    let status = Value::string(if fulfilled { "fulfilled" } else { "rejected" });
                    let key = if fulfilled { "value" } else { "reason" };
                    let mut obj = crate::vm::object::OrdinaryObject::new();
                    obj.define_property(&mut self.heap, PropertyKey::well_known("status").expect("well-known name"),
                        crate::vm::property::PropertyDescriptor::data_descriptor(status),
                    )
                    .ok();
                    let key = PropertyKey::intern(&mut self.heap, key);
                    obj.define_property(&mut self.heap, key,
                        crate::vm::property::PropertyDescriptor::data_descriptor(argument),
                    )
                    .ok();
                    let slot = Value::Object(self.heap.alloc(Object::Ordinary(obj)));
                    set_aggregate_value(&mut agg.values, index, slot);
                    agg.remaining = agg.remaining.saturating_sub(1);
                    agg.remaining == 0
                };
                if complete {
                    return Some(self.finish_aggregate(id, module).map(|()| Value::Undefined));
                }
            }
            AggregateKind::Any => {
                if fulfilled {
                    return settle(self, true, argument);
                }
                // `any` 的结算条件同样是 `remaining == 0`：计数里含"循环自己"那一份，
                // 所以它只在**迭代结束且所有元素都被拒绝**时归零（27.2.4.4 第 5 步）。
                let exhausted = {
                    let Some(agg) = self.state.aggregations.get_mut(&id) else {
                        return Some(Ok(Value::Undefined));
                    };
                    set_aggregate_value(&mut agg.values, index, argument);
                    agg.remaining = agg.remaining.saturating_sub(1);
                    agg.remaining == 0
                };
                if exhausted {
                    return Some(self.finish_aggregate(id, module).map(|()| Value::Undefined));
                }
            }
        }
        Some(Ok(Value::Undefined))
    }

    /// Claim a promise's single resolution (ES 27.2.1.3 `AlreadyResolved`).
    /// Resolve and reject share this flag; internal settlements bypass it
    /// because their resolving function already claimed the promise.
    fn claim_promise_resolution(&self, promise: &Gc<Object>) -> bool {
        let mut borrowed = promise.borrow_mut();
        let p = borrowed.as_promise_mut().expect("promise");
        if p.already_resolved {
            false
        } else {
            p.already_resolved = true;
            true
        }
    }

    pub(crate) fn promise_reject(&mut self, promise: &Gc<Object>, value: Value) {
        if self.claim_promise_resolution(promise) {
            self.promise_settle(promise, PromiseState::Rejected, value);
        }
    }

    fn promise_settle(
        &mut self,
        promise: &Gc<Object>,
        state: PromiseState,
        value: Value,
    ) {
        let reactions = {
            let mut borrowed = promise.borrow_mut();
            let p = borrowed.as_promise_mut().expect("promise");
            if !p.is_pending() {
                return;
            }
            p.state = state;
            p.value = value.clone();
            std::mem::take(&mut p.reactions)
        };
        let fulfilled = state == PromiseState::Fulfilled;
        for reaction in reactions {
            self.state.promise_jobs.push_back(PromiseJob::Reaction {
                reaction,
                argument: value.clone(),
                fulfilled,
            });
        }
    }

    /// The receiver as a promise, or None when it is not one.
    fn as_promise(&self, value: &Value) -> Option<Gc<Object>> {
        let Value::Object(obj_ref) = value else {
            return None;
        };
        if obj_ref.borrow().as_promise().is_none() {
            return None;
        }
        Some(*obj_ref)
    }

    /// `promise.then(onFulfilled, onRejected)` — always asynchronous, so a
    /// settled promise still queues its reaction.
    ///
    /// The child is `NewPromiseCapability(SpeciesConstructor(promise, %Promise%))`
    /// (ES 27.2.2.1 step 3), which is what makes `then` on a subclass answer an
    /// instance of that subclass — and what makes the subclass constructor run.
    fn promise_then(
        &mut self,
        promise: &Gc<Object>,
        on_fulfilled: Option<Value>,
        on_rejected: Option<Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let species = self.promise_species_constructor(promise, module)?;
        let capability = self.new_promise_capability(&species, module)?;
        let child = capability.promise.clone();
        let reaction = PromiseReaction {
            on_fulfilled,
            on_rejected,
            capability,
        };
        let settled = {
            let borrowed = promise.borrow();
            let p = borrowed.as_promise().expect("promise");
            if p.is_pending() {
                None
            } else {
                Some((p.state, p.value.clone()))
            }
        };
        match settled {
            None => promise
                .borrow_mut()
                .as_promise_mut()
                .expect("promise")
                .reactions
                .push(reaction),
            Some((state, value)) => {
                self.state.promise_jobs.push_back(PromiseJob::Reaction {
                    reaction,
                    argument: value,
                    fulfilled: state == PromiseState::Fulfilled,
                });
            }
        }
        Ok(child)
    }

    /// `SpeciesConstructor(O, %Promise%)` (ES 7.3.20) for `then`'s child promise.
    fn promise_species_constructor(
        &mut self,
        promise: &Gc<Object>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let default = self.intrinsic_promise(module)?;
        let receiver = Self::promise_value(promise);
        let constructor_key = PropertyKey::intern(&mut self.heap, "constructor");
        let constructor = self.get_member(&receiver, &constructor_key, module)?;
        let constructor = match &constructor {
            Value::Undefined => return Ok(default),
            Value::Object(_) => constructor.clone(),
            other => {
                return Err(RuntimeError::TypeError(format!(
                    "Promise then: constructor is not an object ({})",
                    other.type_of()
                )));
            }
        };
        let species = self.get_member(
            &constructor,
            &crate::vm::symbols::species_symbol_key(),
            module,
        )?;
        if matches!(species, Value::Undefined | Value::Null) {
            return Ok(default);
        }
        if self.is_constructor(&species, module) {
            return Ok(species);
        }
        Err(RuntimeError::TypeError(
            "Promise then: @@species is not a constructor".to_string(),
        ))
    }

    /// `%Promise%` itself — the default of `SpeciesConstructor` /
    /// `NewPromiseCapability` when no subclass is involved.
    fn intrinsic_promise(&mut self, module: &Module) -> Result<Value, RuntimeError> {
        let key = PropertyKey::intern(&mut self.heap, "Promise");
        let global = self.state.global_object.clone();
        self.get_member(&global, &key, module)
    }

    /// A capability that settles an **existing** promise (its resolve/reject
    /// natives are minted from the promise id) — used by `ResolvePromise`'s
    /// forwarding reaction, which settles `promise` itself.
    fn capability_for_promise(&mut self, promise: &Gc<Object>) -> PromiseCapability {
        let id = promise.borrow().as_promise().expect("promise").id;
        PromiseCapability {
            promise: Self::promise_value(promise),
            resolve: Self::native_state_fn(
                &mut self.heap,
                &format!("__promise_resolve__{id}"),
                crate::vm::native::NativeState::PromiseResolve(id),
            1, ""),
            reject: Self::native_state_fn(
                &mut self.heap,
                &format!("__promise_reject__{id}"),
                crate::vm::native::NativeState::PromiseReject(id),
            1, ""),
        }
    }

    /// Drain the microtask queue, running each reaction handler.
    fn run_promise_jobs(&mut self, module: &Module) -> Result<(), RuntimeError> {
        while let Some(job) = self.state.promise_jobs.pop_front() {
            // job 已从被 Trace 的队列里 pop 出来，它持有的 reaction（含
            // capability.resolve/reject）、argument、promise/thenable 现在只是
            // Rust 局部量；下面的 `invoke` 会跑到 GC 安全点，必须整份入根（§3.6）。
            let mut job_values = Vec::new();
            crate::vm::gc::Trace::trace(&job, &mut job_values);
            let job_roots = self.root_all(
                &job_values
                    .iter()
                    .map(|g| Value::Object(*g))
                    .collect::<Vec<_>>(),
            );
            let (reaction, argument, fulfilled) = match job {
                PromiseJob::Reaction {
                    reaction,
                    argument,
                    fulfilled,
                } => (reaction, argument, fulfilled),
                PromiseJob::Thenable { promise, thenable, then } => {
                    // ES 27.2.1.9: call `thenable.then(resolveFn, rejectFn)` with
                    // functions that resolve/reject the adopting promise.
                    let id = promise.borrow().as_promise().expect("promise").id;
                    let resolution = self.state.next_promise_job_resolution_id;
                    self.state.next_promise_job_resolution_id += 1;
                    let resolve =
                        Self::native_state_fn(
                            &mut self.heap,
                            &format!("__promise_resolve__{id}_{resolution}"),
                            crate::vm::native::NativeState::PromiseResolveJob { promise: id, resolution },
                        1, "");
                    let reject =
                        Self::native_state_fn(
                            &mut self.heap,
                            &format!("__promise_reject__{id}_{resolution}"),
                            crate::vm::native::NativeState::PromiseRejectJob { promise: id, resolution },
                        1, "");
                    // ES 27.2.1.9 step 3 rejects through the *same* resolving
                    // pair handed to `then`; if `then` already called resolve,
                    // that reject is ignored by the pair's AlreadyResolved.
                    if let Err(err) = self.invoke(&then, thenable, &[resolve, reject], module)
                        && self.claim_promise_job_resolution(resolution)
                    {
                        let value = self.error_value(err);
                        self.promise_settle(&promise, PromiseState::Rejected, value);
                    }
                    continue;
                }
            };
            let handler = if fulfilled {
                reaction.on_fulfilled.clone()
            } else {
                reaction.on_rejected.clone()
            };
            // 结算走 capability 的两个函数（27.2.2.1 第 9/12 步）：内置 promise 下
            // 它们就是 `__promise_resolve__` / `__promise_reject__`（前者等于
            // `ResolvePromise`，thenable 会被采纳），子类下则是子类自己的函数。
            let settle_through = |vm: &mut Self,
                                   capability: &PromiseCapability,
                                   fulfilled: bool,
                                   value: Value|
             -> Result<(), RuntimeError> {
                let function = if fulfilled {
                    capability.resolve.clone()
                } else {
                    capability.reject.clone()
                };
                match vm.invoke(&function, Value::Undefined, &[value], module) {
                    Ok(_) => Ok(()),
                    // 规范里 job 里抛出的异常不可观察（宿主只报告），不往外传播。
                    Err(_) => Ok(()),
                }
            };
            match handler {
                Some(handler) if handler.is_callable() => {
                    match self.invoke(&handler, Value::Undefined, &[argument], module) {
                        Ok(value) => settle_through(self, &reaction.capability, true, value)?,
                        Err(RuntimeError::Thrown(reason)) => {
                            settle_through(self, &reaction.capability, false, reason)?
                        }
                        Err(other) => {
                            let value = self.error_value(other);
                            settle_through(self, &reaction.capability, false, value)?
                        }
                    }
                }
                // No handler of the matching kind: the settlement passes
                // through to the child (ES 27.2.2.1 step 9).
                _ => settle_through(self, &reaction.capability, fulfilled, argument)?,
            }
        }
        Ok(())
    }

    /// A `RuntimeError` as a JS error value (what a rejection reason should be).
    fn error_value(&mut self, err: RuntimeError) -> Value {
        match err {
            RuntimeError::Thrown(value) => value,
            other => crate::vm::realm::runtime_error_to_js_error(&mut self.heap, &other),
        }
    }

    /// `new Promise(executor)`: build the promise, mint its `resolve` / `reject`
    /// natives (their target is carried in the function name), then run the
    /// executor. A throw from the executor rejects (ES 27.2.3.1 step 11).
    fn promise_construct(
        &mut self,
        executor: &Value,
        proto: Option<Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let promise = match proto {
            Some(Value::Object(p)) => {
                let id = self.state.next_promise_id;
                self.state.next_promise_id += 1;
                let promise = self
                    .heap
                    .alloc(Object::Promise(PromiseObject::new(Some(p), id)));
                self.state.promises.insert(id, promise);
                promise
            }
            _ => self.new_promise(),
        };
        let id = promise.borrow().as_promise().expect("promise").id;
        let resolve = Self::native_state_fn(
            &mut self.heap,
            &format!("__promise_resolve__{id}"),
            crate::vm::native::NativeState::PromiseResolve(id),
        1, "");
        let reject = Self::native_state_fn(
            &mut self.heap,
            &format!("__promise_reject__{id}"),
            crate::vm::native::NativeState::PromiseReject(id),
        1, "");
        match self.invoke(executor, Value::Undefined, &[resolve, reject], module) {
            Ok(_) => {}
            Err(err) => {
                let value = self.error_value(err);
                self.promise_reject(&promise, value);
            }
        }
        Ok(Self::promise_value(&promise))
    }


    /// Read the arguments a caller pushed for a dynamic call.
    ///
    /// 实参仍在栈上、就在 `rsp` 之下：arg0 在 `[rsp-1]`、arg1 在 `[rsp-2]`……
    /// （M2-2a 第 1 步·扩张：以前读 `rbp`，靠"调用点已把 `rbp` 切到实参窗口"。
    ///  此刻 `rsp` 与那个 `rbp` 相等，所以改成 `rsp` 相对是**纯等价** ——
    ///  切换还没搬走，程序行为不变。**同样的读法有三份副本**，三份都要改。） (they were pushed in reverse order).
    fn collect_call_args(&self, arg_count: usize) -> Result<Vec<Value>, RuntimeError> {
        let mut args = Vec::with_capacity(arg_count);
        for i in 0..arg_count {
            let index = self.state.rsp - i - 1;
            args.push(self.state.raw_stack_value(index));
        }
        Ok(args)
    }

    /// Resolve a property key from an operand.
    ///
    /// If the operand is an immediate, it's a constant pool index (static property name).
    /// Otherwise, it's a runtime value (dynamic property name).
    fn resolve_property_key(
        &mut self,
        operand: Operand,
        module: &Module,
    ) -> Result<PropertyKey, RuntimeError> {
        match operand {
            Operand::Immd(id) => match constant_at(module, id, "property key")? {
                Constant::String(s) => Ok(PropertyKey::intern(&mut self.heap, &s.to_string_lossy())),
            },
            _ => {
                let prop_val = self.get_value(operand)?;
                match &prop_val {
                    Value::Symbol(sym) => return Ok(PropertyKey::Symbol(sym.id)),
                    Value::String(s) => return Ok(PropertyKey::intern(&mut self.heap, &s.to_string_lossy())),
                    _ => {}
                }
                // ES `ToPropertyKey` = ToPrimitive(string) then ToString, so a
                // key object's `toString` runs (its side effects are observed
                // by test262) before the key is used.
                let primitive = self.to_primitive(&prop_val, "string", module)?;
                Ok(match &primitive {
                    Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
                    other => PropertyKey::intern(&mut self.heap, &other.to_js_string_primitive()),
                })
            }
        }
    }

    /// Discard the JS frames entered after the `try` that owns the record: an
    /// exception raised in a nested call must be handled in the frame that
    /// wrote the `try`, not in the frame that threw.
    /// **退帧的唯一出口**：退到 `frame_depth`（留下 `frames[..frame_depth]`，于是
    /// `frames[frame_depth - 1]` 成为当前帧），并把两条"按帧存集合"的栈截到水位。
    ///
    /// 走这里的四条路径：`Ret`（正常返回）、异常回退（`handle_throw`）、
    /// Rust 驱动调用的恢复（`drive_bytecode_frame`）、生成器恢复
    /// （`restore_execution_state` / `discard_generator_frame`）。
    ///
    /// **为什么要合并**：以前"退一帧要做哪些 truncate"这个知识被复制了四份，
    /// 而切片 1b 已经吃过一次这个亏 —— 同挤一条 `ctrl_stack` 时一次 truncate 顺手管两样，
    /// 拆开之后那个"顺手"在别的路径上**沉默丢失**（`rbp` 被破坏，§14.3）。
    /// 合并之后这类附带清理只有一处可写。
    ///
    /// **水位由调用点给，不在这里从帧里推**：三路的来源本就不同 ——
    /// `Ret` 用本帧记录的水位，异常回退用 `SehRecord` 在 `try` 处记的水位，
    /// Rust 驱动调用与生成器用 `SavedExecutionState` 记的。统一成"从帧里推"会改语义
    /// （例如 `try` 之后又压了闭包映射，两条水位就不相等了）。
    ///
    /// **`rbp` 反过来**：它是活跃帧的派生值，所以退栈之后由这里一步定到位 ——
    /// 以前这件事靠每个调用点的一对 `PushC rbp` / `PopC rbp` 去搬（M2-2b 之前还
    /// 要靠三位快照），而"退帧"和"搬 `rbp`"是两件事写在两处，谁漏一处就沉默损坏。
    /// 两处**生成器路径**（`handle_throw` / `restore_execution_state`）在调用之后
    /// 用它们的快照覆盖这个值 —— 那些快照属于挂起前那一次几何（§44.2 实测）。
    fn unwind_frames_to(
        &mut self,
        frame_depth: usize,
        closure_depth: usize,
        seh_depth: usize,
    ) {
        // 帧自己带着 `this` / `this_state` / `argc` / `func` / `pc` /
        // `construct` / `new.target`，所以"回退到第几帧"一步到位 ——
        // 切片 1b/1c/1d/1e 之前这里要分别 truncate 七条平行栈。
        // `rsp` 要取**被弹出的那一帧**的出生值（不是留下来的那一帧的）：
        // `frames[d]` 是从 `frames[d-1]` 里被调起来的，它的出生 `rsp` 就是"退回
        // 到 `d-1` 时该有的 `rsp"`。取留下来的那一帧的 `rsp` 是错的 —— 那是它
        // 自己开帧时的值，而它此后早已继续压栈。
        let restore_rsp = if frame_depth < self.state.frames.len() {
            Some(self.state.frames[frame_depth].rsp)
        } else {
            None
        };
        self.state.frames.truncate(frame_depth);
        self.state.closure_var_stack.truncate(closure_depth);
        // `pending_captured` only ever holds entries between a `ClosureVar` and
        // the `Make*FuncObj` that drains it — no user code runs in between, so a
        // frame can only be closing with its *own* (always empty) set here.
        // Clearing is hygiene, not semantics.
        self.state.pending_captured.clear();
        self.state.seh_stack.truncate(seh_depth);
        self.state.rbp = self.state.frame_base();
        if let Some(rsp) = restore_rsp {
            self.state.rsp = rsp;
        }
    }

    fn handle_throw(&mut self, exc_val: Value, module: &Module) -> Result<(), RuntimeError> {
        // A throw leaves any array destructuring still in progress, whether
        // or not a surrounding `try` will catch it. Close with `over_abrupt`
        // so `return()` cannot replace the original error. An abrupt
        // IteratorStep is exempt because `iterator_next` temporarily removes
        // the iterator from this frame before calling `next()`.
        self.close_current_dstr_iterators(true, module)?;
        // An exception raised inside a Rust-driven call frame must not be
        // dispatched to a handler *outside* that frame from here: the native
        // that asked for the call (a callback loop, `new` from a builtin, …)
        // has to see the error so it can stop its own work. Turn it back into
        // a thrown value and let `invoke_*` propagate it to the outer step.
        if let Some(boundary) = self.invoke_boundary() {
            if let Some(top) = self.state.seh_stack.last() {
                if top.saved_frame_depth <= boundary {
                    return Err(RuntimeError::Thrown(exc_val));
                }
            }
        }
        match self.state.seh_stack.pop() {
            Some(mut record) => {
                // 下面这一次 `unwind_frames_to` 就把帧、`closure_var_stack`、
                // `seh_stack` 全截到位 —— 不需要再额外清什么。
                //
                // （控制栈还在的年代这里必须多做一步：被回退的帧会留下没来得及
                // `PopC` 的保存项，外层之后的 `PopC` 会弹到过期值，实测症状是
                // "数组字面量里夹一次会抛异常的调用" 直接报 `ArrayPush on non-object`。
                // 控制栈与 `PushC`/`PopC` 删掉之后，这类残留不再可能存在。）
                self.unwind_frames_to(
                    record.saved_frame_depth,
                    record.saved_closure_depth,
                    // 处理器这条记录刚刚被 `seh_stack.pop()` 掉了，所以"退到哪"就是
                    // 现在的长度（不再额外截）。
                    self.state.seh_stack.len(),
                );
                let finally_pc = record.finally_pc;
                let handler_pc = record.handler_pc;

                // **catch 优先**：先跑 catch，catch 的正常出口（`EndTry` + `Jump`）
                // 再进 finally —— 与规范的顺序一致，也保证 finally 只跑一次
                // （旧顺序是 finally 先行，catch 出口又跳进 finally，实测
                // `try{throw}catch{}finally{}` 的 finally 跑两遍）。
                //
                // 记录在这期间**保持存活**（push 回去）：catch 体仍在同一条区域的
                // 运行时保护之内（`lower_try` 的注释即此意图），由 catch 末尾的
                // `EndTry` 收尾。旧实现在这里不 push，于是那条 `EndTry` 多弹一层，
                // 把**外层**的记录吃掉 —— 已知 bug #4（嵌套 try 内层 catch 真执行过
                // 之后外层 handler 丢失）。
                if handler_pc != 0 && handler_pc != finally_pc && !record.catch_closed {
                    record.catch_closed = true;
                    self.state.seh_stack.push(record);
                    self.state.set_register(Register::Rv, exc_val)?;
                    self.state.jump(handler_pc);
                    Ok(())
                } else if finally_pc != 0 && !record.in_finally {
                    record.in_finally = true;
                    self.set_completion(crate::vm::object::FrameCompletion::Throw(record.region, exc_val.clone()));
                    self.state.seh_stack.push(record);
                    self.state.jump(finally_pc);
                    Ok(())
                } else {
                    self.handle_throw(exc_val, module)
                }
            }
            None => Err(RuntimeError::Thrown(exc_val)),
        }
    }

    fn get_value(&self, operand: Operand) -> Result<Value, RuntimeError> {
        match operand {
            Operand::Primitive(p) => Ok(Self::from_primitive(p)),
            Operand::Register(reg) => self.state.get_register(reg),
            Operand::Stack(offset) => self.state.get_value_from_stack(offset),
            Operand::Immd(_) => {
                // Immd is typically used for block/function IDs, not values
                // In the codegen, Immd is never used as a value operand directly
                Err(RuntimeError::TypeError(format!(
                    "cannot load value from immediate operand: {operand}"
                )))
            }
            Operand::Symbol(_) => Err(RuntimeError::TypeError("bare function operand".to_string())),
        }
    }

    fn set_value(&mut self, operand: Operand, value: Value) -> Result<(), RuntimeError> {
        match operand {
            Operand::Register(reg) => self.state.set_register(reg, value),
            Operand::Stack(offset) => self.state.set_value_to_stack(offset, value),
            _ => Err(RuntimeError::TypeError(format!(
                "cannot store to operand: {operand}"
            ))),
        }
    }

    fn from_primitive(p: Primitive) -> Value {
        match p {
            Primitive::Null => Value::Null,
            Primitive::Undefined => Value::Undefined,
            Primitive::Boolean(b) => Value::Bool(b),
            Primitive::Integer(i) => Value::Number(i as f64),
            Primitive::Float(f) => Value::Number(f),
        }
    }

    fn from_constant(c: &Constant) -> Value {
        match c {
            Constant::String(s) => Value::String(std::rc::Rc::new((**s).clone())),
        }
    }

    /// JS Abstract Relational Comparison (ECMAScript 13.10.1)
    ///
    /// Returns true if x < y using ToPrimitive with number coercion.
    /// ES 的字符串关系比较按 UTF-16 code unit 序列逐位比较，不是 Rust 的
    /// UTF-8 字节序（`"\u{10000}"` 的 UTF-8 比 `"\uFFFF"` 大，但 UTF-16 小）。
    fn js_string_less(xs: &crate::vm::wtf8::Wtf8Buf, ys: &crate::vm::wtf8::Wtf8Buf) -> bool {
        xs.cmp_units(ys) == std::cmp::Ordering::Less
    }

    fn js_abstract_relational(x: &Value, y: &Value) -> Result<bool, RuntimeError> {
        // ToPrimitive: for basic types, use the value directly
        // String comparison has priority when both are strings
        match (x, y) {
            (Value::String(xs), Value::String(ys)) => Ok(Self::js_string_less(xs, ys)),
            _ => {
                // Convert to numbers and compare
                let nx = x.to_number_primitive();
                let ny = y.to_number_primitive();
                // NaN comparisons always return false
                if nx.is_nan() || ny.is_nan() {
                    return Ok(false);
                }
                Ok(nx < ny)
            }
        }
    }

    /// `x < y` 在 ES 里结果是 undefined（NaN 或字符串外的不可比类型）时，
    /// `x >= y` / `x <= y` 必须得到 false，而不是把 `!undefined` 当 true。
    fn js_relational_is_nan(x: &Value, y: &Value) -> bool {
        if matches!((x, y), (Value::String(_), Value::String(_))) {
            return false;
        }
        x.to_number_primitive().is_nan() || y.to_number_primitive().is_nan()
    }

    /// Coerce both operands with ToPrimitive (hint "number") for relational
    /// comparison, returning the coerced values. ES 13.11.1 then applies
    /// ToNumeric to both sides; with no BigInt that only means rejecting a
    /// Symbol primitive. Two strings stay strings for lexicographic comparison.
    fn coerce_for_relational(
        &mut self,
        x: Value,
        y: Value,
        module: &Module,
    ) -> Result<(Value, Value), RuntimeError> {
        let px = self.to_primitive(&x, "number", module)?;
        let py = self.to_primitive(&y, "number", module)?;
        if !matches!((&px, &py), (Value::String(_), Value::String(_))) {
            let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
            ops.to_number(&px)?;
            ops.to_number(&py)?;
        }
        Ok((px, py))
    }

    /// JS Abstract Equality Comparison (`==`, ECMAScript 13.11.1).
    ///
    /// For object operands we first apply ToPrimitive (so `obj == "..."` and
    /// `obj == 42` behave per spec); two objects compare by reference.
    fn abstract_eq(&mut self, x: &Value, y: &Value, module: &Module) -> Result<bool, RuntimeError> {
        if x.is_object() || y.is_object() {
            let px = self.to_primitive(x, "default", module)?;
            let py = self.to_primitive(y, "default", module)?;
            return self.abstract_eq(&px, &py, module);
        }
        Ok(x.abstract_eq(y))
    }

    fn js_prop_get(heap: &mut Heap, obj: &Value, prop: &str) -> Result<Value, RuntimeError> {
        match obj {
            Value::String(s) => {
                // String prototype properties
                match prop {
                    // UTF-16 码元数：`s.len()` 是字节数（"é" 会报 2）。
                    "length" => Ok(Value::Number(s.len_units() as f64)),
                    _ => Ok(Value::Undefined),
                }
            }
            Value::Object(obj_ref) => {
                let key = PropertyKey::intern(heap, prop);
                // `internal_get` 的错误通道仍是 `String`（纯描述符 walk，不涉及
                // `[[Set]]` 的错误分类）。
                crate::vm::prototype::internal_get(obj_ref.clone(), &key, None)
                    .map_err(RuntimeError::TypeError)
            }
            _ => Ok(Value::Undefined),
        }
    }

    /// ES `[[Get]]` 的**链式**实现：读 `start` 及其原型链上的属性。
    ///
    /// 每一跳都先问“这是不是一个 Proxy”。链上任意位置是 Proxy，它的 `get` trap
    /// 就接管整个操作（ES 10.5.8）—— 这正是 `prototype::find_descriptor` 做不到
    /// 的事：那是**纯描述符 walk**，遇到 Proxy 只能看到 `property_get` 转发给
    /// target 的结果，trap 不会触发，于是 `Object.create(proxy).x` 读到的是 target
    /// 上的值而不是 trap 的返回值。
    ///
    /// `receiver` 是**最初**被读的那个值，getter 的 `this` 用它（ES 10.1.8），
    /// 而不是"碰巧持有这个描述符的对象"。
    fn object_get_chain(
        &mut self,
        start: Gc<Object>,
        key: &PropertyKey,
        receiver: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let mut current = Some(start);
        let mut depth = 0usize;
        while let Some(obj_ref) = current {
            if depth > crate::vm::prototype::MAX_PROTO_DEPTH {
                return Err(RuntimeError::TypeError(
                    "Maximum prototype chain depth exceeded".to_string(),
                ));
            }
            if obj_ref.borrow().is_proxy() {
                // `proxy_get` 本身就是完整的 `[[Get]]`：有 trap 用 trap 的返回值，
                // 无 trap 则对 target 重新做一次 `[[Get]]`（target 可能还是 Proxy）。
                let proxy_val = Value::Object(obj_ref);
                return Ok(self
                    .proxy_get(&proxy_val, key, receiver, module)?
                    .unwrap_or(Value::Undefined));
            }
            // ES 9.4.5.2 `[[Get]]`（整数索引 exotic 对象）：键是**数值索引**
            // 时**不查原型链** —— 有效整数索引读元素，非整数 / 越界的数值
            // 索引返回 undefined（原型上的 getter 因此不可达）。
            {
                let borrowed = obj_ref.borrow();
                if borrowed.is_integer_indexed()
                    && let Some(numeric) = key.canonical_numeric_index(&self.heap)
                {
                    let is_element = numeric.fract() == 0.0
                        && !(numeric == 0.0 && numeric.is_sign_negative())
                        && numeric >= 0.0
                        && numeric < borrowed.as_typed_array().map(|ta| ta.length).unwrap_or(0) as f64;
                    drop(borrowed);
                    if !is_element {
                        return Ok(Value::Undefined);
                    }
                    let borrowed = obj_ref.borrow();
                    let Some(ta) = borrowed.as_typed_array() else {
                        return Ok(Value::Undefined);
                    };
                    return Ok(ta.get_element(numeric as usize));
                }
            }
            let desc = obj_ref.borrow().property_get(key);
            if let Some(desc) = desc {
                if desc.is_accessor_descriptor() {
                    return match desc.invoked_getter() {
                        Some(getter) => self.invoke(getter, receiver.clone(), &[], module),
                        None => Ok(Value::Undefined),
                    };
                }
                return Ok(desc.value);
            }
            current = obj_ref.borrow().get_prototype();
            depth += 1;
        }
        Ok(Value::Undefined)
    }

    /// ES `[[HasProperty]]` 的链式实现（`in` 与 `Reflect.has`）。
    ///
    /// 与 `prototype::internal_has_property` 的唯一区别是**每一跳都检查 Proxy**：
    /// 链上任意位置是 Proxy，`has` trap 就接管（ES 10.5.7）。内部读取仍走
    /// `internal_has_property` —— 那是纯 walk，不执行用户代码。
    fn object_has_property(
        &mut self,
        start: Gc<Object>,
        key: &PropertyKey,
        module: &Module,
    ) -> Result<bool, RuntimeError> {
        let mut current = Some(start);
        let mut depth = 0usize;
        while let Some(obj_ref) = current {
            if depth > crate::vm::prototype::MAX_PROTO_DEPTH {
                return Err(RuntimeError::TypeError(
                    "Maximum prototype chain depth exceeded".to_string(),
                ));
            }
            if obj_ref.borrow().is_proxy() {
                let proxy_val = Value::Object(obj_ref);
                return Ok(self.proxy_has(&proxy_val, key, module)?.unwrap_or(false));
            }
            // ES 9.4.5.2 `[[HasProperty]]`（整数索引 exotic 对象）：键是
            // **数值索引**时，答案是"它是有效整数索引吗"——**不查原型链**
            //（原型上的属性因此不可见）。
            {
                let borrowed = obj_ref.borrow();
                if borrowed.is_integer_indexed()
                    && let Some(numeric) = key.canonical_numeric_index(&self.heap)
                {
                    let is_element = numeric.fract() == 0.0
                        && !(numeric == 0.0 && numeric.is_sign_negative())
                        && numeric >= 0.0
                        && numeric < borrowed.as_typed_array().map(|ta| ta.length).unwrap_or(0) as f64;
                    return Ok(is_element);
                }
            }
            if obj_ref.borrow().has_own_property(key) {
                return Ok(true);
            }
            current = obj_ref.borrow().get_prototype();
            depth += 1;
        }
        Ok(false)
    }

    /// Resolve the prototype object that backs a primitive's wrapper type.
    fn primitive_prototype(&self, val: &Value) -> Option<Gc<Object>> {
        match val {
            Value::String(_) => Some(self.builtin_proto("String")),
            Value::Number(_) => Some(self.builtin_proto("Number")),
            Value::Bool(_) => Some(self.builtin_proto("Boolean")),
            Value::Symbol(_) => Some(self.builtin_proto("Symbol")),
            _ => None,
        }
    }

    /// Resolve a global identifier through the global object's real `[[Get]]`.
    ///
    /// The globals map is the same store `Object::Global` wraps, so reading
    /// *through the object* is what makes accessors, Proxy traps and the
    /// prototype chain observable. `None` means an unresolvable name; an
    /// existing property whose value is `undefined` still resolves.
    fn get_global_binding(
        &mut self,
        binding: u32,
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        let name = module
            .bindings
            .get(binding as usize)
            .map(String::as_str)
            .unwrap_or("");
        let key = PropertyKey::intern(&mut self.heap, name);
        let global = self.state.global_object.clone();
        let Value::Object(obj) = global else {
            return Ok(None);
        };
        if !self.object_has_property(obj, &key, module)? {
            return Ok(None);
        }
        self.get_member(&global, &key, module).map(Some)
    }

    /// ES `[[Get]]` over any JS value.
    ///
    /// Objects use the prototype chain; primitives get the automatic wrapper
    /// behaviour (`"abc".length`, `(1).toString`, …); `null`/`undefined` raise
    /// `TypeError` as the spec requires.
    fn get_member(
        &mut self,
        obj: &Value,
        key: &PropertyKey,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        match obj {
            // The receiver is the object itself for an ordinary read.
            Value::Object(obj_ref) => self.object_get_chain(*obj_ref, key, obj, module),
            Value::String(s) => {
                if let Some(name) = key.resolve(&self.heap) {
                    if name == "length" {
                        return Ok(Value::Number(s.len_units() as f64));
                    }
                }
                // 索引键（`Index` 或规范字符串形式）—— `"1"` 与 `1` 是同一个键。
                if let Some(idx) = key.array_index() {
                    // `s[i]` 取的是**码元**：非 BMP 字符会得到半个代理对。
                    return Ok(s.units()
                        .nth(idx as usize)
                        .map(|unit| Value::string_from_units(&[unit]))
                        .unwrap_or(Value::Undefined));
                }
                let proto = self.primitive_prototype(obj);
                self.get_from_prototype(obj, &proto, key, module)
            }
            Value::Number(_) | Value::Bool(_) | Value::Symbol(_) => {
                let proto = self.primitive_prototype(obj);
                self.get_from_prototype(obj, &proto, key, module)
            }
            Value::Undefined => Err(RuntimeError::TypeError(format!(
                "Cannot read properties of undefined (reading '{}')",
                key.display(&self.heap)
            ))),
            Value::Null => Err(RuntimeError::TypeError(format!(
                "Cannot read properties of null (reading '{}')",
                key.display(&self.heap)
            ))),
        }
    }

    /// [[Get]] on a primitive receiver: the property lives on the wrapper's
    /// prototype, and an accessor has to run with the *primitive* as `this`
    /// (`Symbol.prototype.description`, `"x".length` is handled by the caller).
    fn get_from_prototype(
        &mut self,
        receiver: &Value,
        proto: &Option<Gc<Object>>,
        key: &PropertyKey,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        match proto {
            // 链式读取（而不是 `find_descriptor`）：包装对象的原型链上也可能
            // 挂着一个 Proxy，它的 `get` trap 同样必须生效。
            Some(proto_ref) => self.object_get_chain(*proto_ref, key, receiver, module),
            None => Ok(Value::Undefined),
        }
    }

    /// ES `[[Get]]` with an explicit **receiver** (ES 10.1.8).
    ///
    /// The receiver is the `this` an accessor is invoked with, and it travels
    /// unchanged up the prototype chain. Only `Reflect.get`'s third argument can
    /// make it differ from the object being read — every ordinary property read
    /// has the object itself as receiver, which is what `get_member` does.
    fn get_with_receiver(
        &mut self,
        obj: &Value,
        key: &PropertyKey,
        receiver: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let Value::Object(obj_ref) = obj else {
            return self.get_member(obj, key, module);
        };
        // 同 `object_get_chain`：Proxy 的 `get` trap 与链上每一跳都由它处理。
        self.object_get_chain(*obj_ref, key, receiver, module)
    }

    /// ES `[[Set]]` with an explicit **receiver** (ES 10.1.9), answering whether
    /// the write succeeded instead of throwing.
    ///
    /// `Reflect.set` needs the boolean: a non-writable property, an accessor
    /// without a setter, or a non-object receiver are all "returns false", not
    /// errors. An assignment expression is the same operation with the object as
    /// receiver and a TypeError on failure — that is `set_member`.
    ///
    /// The receiver is where the property *lands* when the target only has a
    /// writable data property to offer: `Reflect.set(t, k, v, r)` writes to `r`.
    fn set_with_receiver(
        &mut self,
        obj: &Value,
        key: &PropertyKey,
        value: &Value,
        receiver: &Value,
        module: &Module,
    ) -> Result<bool, RuntimeError> {
        let Value::Object(obj_ref) = obj else {
            return Err(RuntimeError::TypeError(
                "Reflect.set: target is not an object".to_string(),
            ));
        };
        // A `set` trap answers for the whole operation, receiver included.
        if obj_ref.borrow().is_proxy() {
            let proxy_val = Value::Object(*obj_ref);
            return self.proxy_set(&proxy_val, key, value, receiver, module);
        }
        // ES 10.4.5.5 `[[Set]]`（整数索引 exotic 对象）：键是**数值索引**时
        // 不查原型链 —— receiver 不是对象自己就答 true（步骤 3），是对象自己
        // 才写元素（步骤 1）。原型上的 setter 因此不可达。
        {
            let borrowed = obj_ref.borrow();
            if borrowed.is_integer_indexed() {
                drop(borrowed);
                if let Some(numeric) = key.canonical_numeric_index(&self.heap) {
                    return Ok(self.set_integer_indexed(
                        obj, key, numeric, value, receiver, module,
                    )?);
                }
                return self.set_with_receiver_ordinary(obj, key, value, receiver, module);
            }
        }
        self.set_with_receiver_ordinary(obj, key, value, receiver, module)
    }

    /// `[[Set]]` 的普通路径（ES 10.1.9）：自有属性 → 原型链 → 在 receiver 上创建。
    ///
    /// `[[Set]]` 的**整数索引**路径（ES 10.4.5.5，TypedArray）：
    ///
    /// 1. `SameValue(O, Receiver)` → `TypedArraySetElement`（写 O 的元素）。
    /// 2. 否则，索引有效 → `OrdinarySetWithOwnDescriptor`（在 receiver 上定义
    ///    属性，用元素的数据描述符；receiver 上已有的 accessor / 不可写属性
    ///    会让整个操作失败）。
    /// 3. 否则（索引无效）→ 答 true，什么都不做。
    ///
    /// 三条路径都**不查原型链** —— 原型上的 setter 因此不可达。
    fn set_integer_indexed(
        &mut self,
        target: &Value,
        key: &PropertyKey,
        numeric: f64,
        value: &Value,
        receiver: &Value,
        module: &Module,
    ) -> Result<bool, RuntimeError> {
        let Value::Object(target_ref) = target else {
            return Ok(false);
        };
        let (same, valid) = {
            let borrowed = target_ref.borrow();
            let length = borrowed.as_typed_array().map(|ta| ta.length).unwrap_or(0);
            let is_element = numeric.fract() == 0.0
                && !(numeric == 0.0 && numeric.is_sign_negative())
                && numeric >= 0.0
                && numeric < length as f64;
            let same = match receiver {
                Value::Object(recv_ref) => Gc::ptr_eq(target_ref, recv_ref),
                _ => false,
            };
            (same, is_element)
        };
        if same {
            // 步骤 1：`TypedArraySetElement` —— 值的 `ToNumber` 可观察。
            let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
            let number = ops.to_number(value)?;
            let mut borrowed = target_ref.borrow_mut();
            if let Some(ta) = borrowed.as_typed_array_mut() {
                ta.set_element(numeric as usize, Value::Number(number));
            }
            return Ok(true);
        }
        if !valid {
            // 步骤 3：索引无效（越界 / 非整数）→ 答 true，什么都不做。
            return Ok(true);
        }
        // 步骤 2：receiver 不是这个视图 → `OrdinarySetWithOwnDescriptor`：
        // 用**元素的数据描述符**（可写）在 receiver 上定义属性 —— 但要先看
        // receiver 上有没有同名的 accessor / 不可写属性（有 → 答 false），
        // 也不查原型链（数值索引键不在原型链上）。
        let Value::Object(recv_ref) = receiver else {
            return Ok(false);
        };
        // receiver 是 Proxy → 它的 `defineProperty` trap 接管
        // （`CreateDataProperty` 在 Proxy 上要走 trap，而不是直接写属性表）。
        if recv_ref.borrow().is_proxy() {
            let descriptor = PropertyDescriptor::data_descriptor(value.clone());
            let desc_value = crate::vm::convert::descriptor_to_value(
                &mut self.heap,
                Some(descriptor),
            );
            let key_value = Self::key_to_value(&mut self.heap, key);
            let trapped = self.proxy_static_trap(
                "Reflect.defineProperty",
                &[receiver.clone(), key_value, desc_value],
                module,
            )?;
            return Ok(trapped.map(|v| v.to_boolean()).unwrap_or(true));
        }
        {
            let existing = recv_ref.borrow().property_get(key);
            if let Some(existing) = existing
                && (existing.is_accessor_descriptor() || !existing.writable)
            {
                return Ok(false);
            }
        }
        // `CreateDataProperty` 在不可扩展的 receiver 上失败 —— 它**不抛**，
        // 只是答 false（`Reflect.set` 答 false；普通赋值在 strict mode 下
        // 由调用方把它变成 TypeError）。
        //
        // 注意：receiver 可能是**另一个** TypedArray —— 但步骤 2 是
        // `OrdinarySetWithOwnDescriptor`，它按**普通属性**定义（不走接收者的
        // 整数索引 exotic 规则），所以这里不能用 `define_property`
        // （它对 TypedArray 走 `[[DefineOwnProperty]]` 的整数索引分支）。
        let mut borrowed = recv_ref.borrow_mut();
        // `CreateDataProperty` **不抛**：定义失败（receiver 不可扩展、属性
        // 不可写…）只是答 false —— `Reflect.set` 把它答成 false，普通赋值
        // 在 strict mode 下由调用方变成 TypeError。
        let defined = borrowed
            .define_property(
                &mut self.heap,
                key.clone(),
                PropertyDescriptor::data_descriptor(value.clone()),
            )
            .unwrap_or(false);
        Ok(defined)
    }

    fn set_with_receiver_ordinary(
        &mut self,
        obj: &Value,
        key: &PropertyKey,
        value: &Value,
        receiver: &Value,
        module: &Module,
    ) -> Result<bool, RuntimeError> {
        let Value::Object(obj_ref) = obj else {
            return Err(RuntimeError::TypeError(
                "Reflect.set: target is not an object".to_string(),
            ));
        };
        let own = obj_ref.borrow().property_get(key);
        let own = match own {
            Some(desc) => desc,
            None => {
                // Not an own property: the prototype gets the same request, with
                // the *same* receiver (ES 10.1.9 step 4).
                let parent = obj_ref.borrow().get_prototype();
                return match parent {
                    Some(parent) => {
                        self.set_with_receiver(&Value::Object(parent), key, value, receiver, module)
                    }
                    // Step 5: no parent, so the property is created — on the
                    // receiver — with every attribute `true`.
                    None => Ok(Self::create_data_property(&mut self.heap, receiver, key, value)),
                };
            }
        };
        if own.is_data_descriptor() {
            if !own.writable {
                return Ok(false);
            }
            let Value::Object(recv_ref) = receiver else {
                return Ok(false);
            };
            // Step 11: an existing property of the receiver that cannot be
            // overwritten makes the whole operation fail.
            if let Some(existing) = recv_ref.borrow().property_get(key) {
                if existing.is_accessor_descriptor() || !existing.writable {
                    return Ok(false);
                }
            }
            return Ok(Self::create_data_property(&mut self.heap, receiver, key, value));
        }
        match own.invoked_setter() {
            Some(setter) => {
                self.invoke(setter, receiver.clone(), &[value.clone()], module)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// `CreateDataProperty` (ES 7.3.5): `[[DefineOwnProperty]]` of a fresh
    /// all-true data descriptor, answering whether it landed.
    fn create_data_property(
        heap: &mut Heap,
        obj: &Value,
        key: &PropertyKey,
        value: &Value,
    ) -> bool {
        match obj {
            Value::Object(obj_ref) => obj_ref
                .borrow_mut()
                .define_property(heap, key.clone(),
                    crate::vm::property::PropertyDescriptor::data_descriptor(value.clone()),
                )
                .unwrap_or(false),
            _ => false,
        }
    }

    fn lookup_on_prototype(
        &self,
        proto: &Option<Gc<Object>>,
        key: &PropertyKey,
    ) -> Result<Value, RuntimeError> {
        match proto {
            Some(p) => crate::vm::prototype::internal_get(*p, key, None)
                .map_err(RuntimeError::TypeError),
            None => Ok(Value::Undefined),
        }
    }

    /// ES `[[Set]]` over any JS value.
    fn set_member(
        &mut self,
        obj: &Value,
        key: PropertyKey,
        value: Value,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        match obj {
            Value::Object(obj_ref) => {
                let receiver = Value::Object(*obj_ref);
                // 沿链找第一个描述符。**每一跳都检查 Proxy**：链上任意位置是
                // Proxy，它的 `set` trap 就接管整个赋值（ES 10.5.9）——
                // `find_descriptor` 是纯 walk，遇到 Proxy 只会看到转发给 target
                // 的 `property_get`，trap 不触发。
                let mut current = Some(*obj_ref);
                let mut found: Option<PropertyDescriptor> = None;
                let mut depth = 0usize;
                while let Some(owner) = current {
                    if depth > crate::vm::prototype::MAX_PROTO_DEPTH {
                        return Err(RuntimeError::TypeError(
                            "Maximum prototype chain depth exceeded".to_string(),
                        ));
                    }
                    if owner.borrow().is_proxy() {
                        let proxy_val = Value::Object(owner);
                        if self.proxy_set(&proxy_val, &key, &value, &receiver, module)? {
                            return Ok(());
                        }
                        // A trap that answered falsish is a failed assignment,
                        // which strict mode reports as a TypeError.
                        return Err(RuntimeError::TypeError(format!(
                            "'set' on proxy: trap returned falsish for property '{}'",
                            key.display(&self.heap)
                        )));
                    }
                    // 整数索引 exotic 对象（TypedArray）的 `[[Set]]`（ES 10.4.5.5）
                    // 对**数值索引**键接管整个查找：不查原型链 —— receiver 就是
                    // 它自己时写元素，否则按 `OrdinarySetWithOwnDescriptor` 在
                    // receiver 上定义属性（索引无效则什么都不做）。
                    if owner.borrow().is_integer_indexed()
                        && let Some(numeric) = key.canonical_numeric_index(&self.heap)
                    {
                        let ok = self.set_integer_indexed(
                            &Value::Object(owner),
                            &key,
                            numeric,
                            &value,
                            &receiver,
                            module,
                        )?;
                        if !ok {
                            // 普通赋值失败（receiver 不可扩展、属性不可写…）
                            // 在 strict mode 下是 TypeError（ES 13.3.2.2）。
                            return Err(RuntimeError::TypeError(format!(
                                "Cannot assign to read only property '{}'",
                                key.display(&self.heap)
                            )));
                        }
                        return Ok(());
                    }
                    if let Some(desc) = owner.borrow().property_get(&key) {
                        found = Some(desc);
                        break;
                    }
                    current = owner.borrow().get_prototype();
                    depth += 1;
                }
                // An accessor anywhere on the chain intercepts the assignment
                // and routes it to the setter (which needs a re-entrant call).
                if let Some(desc) = found {
                    if desc.is_accessor_descriptor() {
                        // Same receiver rule as `object_get_chain`.
                        return match desc.invoked_setter() {
                            Some(setter) => {
                                self.invoke(setter, receiver, &[value], module)?;
                                Ok(())
                            }
                            // G1 (README target): the engine has no sloppy
                            // mode, so an assignment that nothing can satisfy
                            // is a TypeError rather than a silent no-op.
                            None => Err(RuntimeError::TypeError(
                                "Cannot set property which has only a getter".to_string(),
                            )),
                        };
                    }
                    if !desc.writable {
                        return Err(RuntimeError::TypeError(format!(
                            "Cannot assign to read-only property '{}'",
                            key.display(&self.heap)
                        )));
                    }
                    let mut borrowed = obj_ref.borrow_mut();
                    borrowed
                        .property_set(&mut self.heap, key, value)
                        .map_err(RuntimeError::from)?;
                    return Ok(());
                }
                let mut borrowed = obj_ref.borrow_mut();
                borrowed
                    .property_set(&mut self.heap, key, value)
                    .map_err(RuntimeError::from)?;
                Ok(())
            }
            // Assigning to a property of a primitive has no receiver to hold
            // the property, which strict mode reports as a TypeError (the
            // sloppy-mode silence is not reachable: cf. G1 in the README).
            _ => Err(RuntimeError::TypeError(format!(
                "Cannot create property '{}' on {}",
                key.display(&self.heap),
                match obj {
                    Value::String(_) => "string",
                    Value::Number(_) => "number",
                    Value::Bool(_) => "boolean",
                    Value::Symbol(_) => "symbol",
                    _ => "null or undefined",
                }
            ))),
        }
    }

    /// ES `[[Delete]]` on an object. Returns whether the property was removed.
    fn delete_member(
        &mut self,
        obj: &Value,
        key: &PropertyKey,
        module: &Module,
    ) -> Result<bool, RuntimeError> {
        match obj {
            Value::Object(obj_ref) if obj_ref.borrow().is_proxy() => {
                // A `deleteProperty` trap answers for the whole operation
                // (ES 10.5.10); with no trap the delete is the target's.
                let proxy_val = Value::Object(*obj_ref);
                match self.proxy_delete(&proxy_val, key, module)? {
                    Some(removed) => Ok(removed),
                    None => crate::vm::prototype::internal_delete(&mut self.heap, *obj_ref, key)
                        .map_err(RuntimeError::TypeError),
                }
            }
            Value::Object(obj_ref) => {
                crate::vm::prototype::internal_delete(&mut self.heap, *obj_ref, key)
                    .map_err(RuntimeError::TypeError)
            }
            // `delete "abc"[100]` 先 ToObject 再 [[Delete]]（结果总是 true）；
            // null/undefined 的 ToObject 按规范抛 TypeError。
            other => {
                let boxed = crate::vm::convert::to_object(&mut self.heap, other)?;
                self.delete_member(&boxed, key, module)
            }
        }
    }

    /// Look up a property on an object via its prototype chain.
    /// `&mut self` because a proxy's `get` trap is JavaScript: `obj.m()` has to
    /// read `m` through the trap just like `obj.m` does.
    fn lookup_property_on_object(
        &mut self,
        obj: &Value,
        prop_name: &str,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        match obj {
            Value::Object(obj_ref) => {
                let key = PropertyKey::intern(&mut self.heap, prop_name);
                // 与 `get_member` 完全同一条路径（含链上 Proxy 的 trap）。
                self.object_get_chain(*obj_ref, &key, obj, module)
            }
            Value::String(s) => {
                if prop_name == "length" {
                    Ok(Value::Number(s.len_units() as f64))
                } else {
                    Ok(Value::Undefined)
                }
            }
            _ => Ok(Value::Undefined),
        }
    }

    /// Call a built-in method dispatched via CallMethod opcode.
    ///
    /// Looks up the method through the prototype chain and executes
    /// known methods (toString, valueOf, etc.) directly.
    // ─────────────────────────────────────────────────────
    // Generators (ES 25.4) — M4-G1 subset
    // ─────────────────────────────────────────────────────
    //
    // A generator body runs on the ordinary value stack, so suspending it means
    // copying its frame slice out and resuming means copying it back: no second
    // frame representation, and no change to how the body is compiled. The
    // nested `while self.step(module)?` loop already used by `invoke` provides
    // the "run until this frame finishes" seam; `Opcode::Yield` stops it by
    // jumping past the last instruction, exactly like a `Ret` to the sentinel
    // return address does.

    /// The **cached** template object of a tagged-template call site.
    ///
    /// ES `GetTemplateObject`: one array per *site*, shared by every evaluation,
    /// carrying a `raw` array of the un-escaped strings; both are frozen so the
    /// elements and `length` are non-writable / non-configurable. A fresh object
    /// per evaluation would fail `cache-same-site` (identity) and every
    /// `verifyProperty` on the elements.
    fn make_template_object(
        &mut self,
        site: usize,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if let Some(Some(cached)) = self.template_objects.get(site) {
            return Ok(cached.clone());
        }
        let Some(desc) = module.templates.get(site) else {
            // Only a hand-built module can get here: `codegen` and this table
            // are written by the same lowering pass.
            return Err(RuntimeError::InternalError(format!(
                "unknown template site {site}"
            )));
        };
        let cooked: Vec<Value> = desc
            .cooked
            .iter()
            .map(|cooked| match cooked {
                Some(text) => Value::string(text),
                // Invalid escape: legal in a *tagged* template since ES 2018,
                // and the cooked entry is `undefined`.
                None => Value::Undefined,
            })
            .collect();
        let cooked_val = crate::vm::object::new_array_object_from_vec(&mut self.heap, cooked);
        let raw: Vec<Value> = desc.raw.iter().map(|text| Value::string(text)).collect();
        let raw_val = crate::vm::object::new_array_object_from_vec(&mut self.heap, raw);

        if let Value::Object(raw_ref) = &raw_val {
            raw_ref.borrow_mut().freeze();
        }
        if let Value::Object(strings_ref) = &cooked_val {
            let raw_desc = crate::vm::property::PropertyDescriptor {
                value: raw_val,
                writable: false,
                enumerable: false,
                configurable: false,
                getter: None,
                setter: None,
            };
            strings_ref
                .borrow_mut()
                .define_property(&mut self.heap, PropertyKey::well_known("raw").expect("well-known name"), raw_desc)
                .map_err(RuntimeError::from)?;
            strings_ref.borrow_mut().freeze();
        }

        if self.template_objects.len() <= site {
            self.template_objects.resize(site + 1, None);
        }
        self.template_objects[site] = Some(cooked_val.clone());
        Ok(cooked_val)
    }

    /// Build the generator object a call to `function*` produces.
    ///
    /// The body does not run yet: it starts on the first `next()`.
    pub fn create_generator(
        &mut self,
        func_id: u32,
        constructor: &Value,
        this: Value,
        args: Vec<Value>,
        captured_vars: Vec<(u32, EnvCell)>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let id = self.next_generator_id;
        self.next_generator_id += 1;
        // The prologue below runs *after* the generator object has taken
        // ownership of the arguments, and the object's copies are the ones every
        // later resume rebuilds the frame from.
        let prologue_this = this.clone();
        let prologue_args = args.clone();
        let prologue_captured = captured_vars.clone();
        let mut gobj = crate::vm::object::GeneratorObject::new(id, func_id, args, this);
        gobj.captured_vars = captured_vars;
        let value = Value::Object(self.heap.alloc(Object::Generator(gobj)));
        self.generator_registry.insert(id, value.clone());

        // ES 9.2.12 `FunctionDeclarationInstantiation` runs when the generator is
        // *called*: `function* f([[x]]) {}` must throw `TypeError` out of
        // `f([null])`, and a throwing default must reach the caller, not the first
        // `next()`. Only the parameter prologue runs here — the lowering puts an
        // `Opcode::PrologueEnd` barrier at its end and this parks the frame
        // there. Running the *body* eagerly would be both wrong and a hazard:
        // its first instruction may be a `yield` the caller should never see,
        // and a body that iterates re-enters this function recursively.
        self.run_generator_prologue(
            &value,
            func_id,
            constructor,
            &prologue_this,
            &prologue_args,
            &prologue_captured,
            module,
        )?;
        // ES 14.4.11 step 2: the generator object is created *after*
        // FunctionDeclarationInstantiation, so a parameter default that
        // reassigns `g.prototype` (or makes it non-object) is observed here,
        // with %GeneratorPrototype% as the fallback.
        let mut instance_proto = self.heap.realm().prototype("GeneratorPrototype");
        if let Value::Object(func_ref) = constructor {
            if let Some(desc) = func_ref
                .borrow()
                .property_get(&PropertyKey::well_known("prototype").expect("well-known name"))
            {
                if let Value::Object(proto) = desc.value {
                    instance_proto = Some(proto);
                }
            }
        }
        if let Some(proto) = instance_proto {
            let Value::Object(obj_ref) = &value else {
                unreachable!("generator value is an object");
            };
            obj_ref.borrow_mut().set_prototype(Some(proto));
        }
        Ok(value)
    }

    /// The environment base of the frame currently on top.
    ///
    /// `run_generator_frame*` needs the *base* (what the frame owns), not the
    /// current top: the body may have pushed more cells since it opened.
    fn current_frame_closure_depth(&self) -> usize {
        self.state
            .frames
            .last()
            .map_or(self.state.closure_var_stack.len(), |f| f.closure_depth)
    }

    /// Push a generator frame onto the stacks, positioned at its entry point.
    ///
    /// Shared by the eager parameter prologue (`create_generator`) and by the
    /// first `next()`: the two have to agree on the frame layout down to the
    /// control-stack trio, or a parked frame would resume into a different shape
    /// than the one it was built with.
    fn push_generator_frame(
        &mut self,
        func_id: u32,
        constructor: &Value,
        this: &Value,
        args: &[Value],
        captured_vars: &[(u32, EnvCell)],
        module: &Module,
    ) -> Result<(), RuntimeError> {
        let Some(location) = module.entry_pc(func_id) else {
            return Err(RuntimeError::ReferenceError(format!(
                "undefined function: {func_id}"
            )));
        };
        for arg in args.iter().rev() {
            self.state.push(arg.clone())?;
        }
        self.state.rbp = self.state.rsp;
        self.state.enter_frame()?;
        let callee_func = match constructor {
            other => other.clone(),
        };
        // Same boundary rule as `open_frame`: the frame's environment starts
        // before the inherited cells, so `env_cell` can scan from here.
        let closure_depth = self.state.closure_var_stack.len();
        for (binding, cell) in captured_vars {
            self.state.push_env_cell(*binding, cell.clone());
        }
        let seh_depth = self.state.seh_stack.len();
                        self.state.note_frame(FrameBirth {
                            completion: None,
                            geometry: None,
            pc: location,
            func_id,
            func: callee_func,
            this: this.clone(),
            this_state: THIS_NONE,
            argc: args.len(),
            construct: false,
            new_target: Value::Undefined,
            closure_depth,
            seh_depth,
        });
        Ok(())
    }

    /// Bind a freshly created generator's parameters, then park its frame.
    ///
    /// An error from the parameter prologue is returned to the *caller* — that
    /// is the whole point of running it here (`function* f([[x]]) {}` called as
    /// `f([null])` must throw, per ES 9.2.12).
    fn run_generator_prologue(
        &mut self,
        gen_value: &Value,
        func_id: u32,
        constructor: &Value,
        this: &Value,
        args: &[Value],
        captured_vars: &[(u32, EnvCell)],
        module: &Module,
    ) -> Result<(), RuntimeError> {
        let saved = self.save_execution_state();
        // Same depth bookkeeping as `generator_next`: the frame's own open
        // delegates and closure maps are what the snapshot has to carry.
        let delegate_depth = self.delegate_stack.len();
        self.push_generator_frame(func_id, constructor, this, args, captured_vars, module)?;
        // The prologue's snapshot boundary is the frame's environment *base*,
        // the same value `push_generator_frame` recorded — everything the frame
        // owns (inherited cells and its own `MakeCell`s alike) has to be in it.
        let closure_depth = self
            .state
            .frames
            .last()
            .map_or(self.state.closure_var_stack.len(), |f| f.closure_depth);
        // Save and *restore*: a parameter default may create another generator
        // (`function* g() {…}` called as `[[,] = g()]`), and that nested prologue
        // used to clear this flag on its way out. The outer method's `PrologueEnd`
        // then found it `false` and did nothing — the whole body ran *during*
        // creation, and the first `next()` ran it a second time
        // (`class C { static *m([[,] = g()]) { cc += 1; } }` reported `cc=2`).
        let outer_prologue_flag = self.running_generator_prologue;
        self.running_generator_prologue = true;
        let run = self.run_generator_frame(&saved, closure_depth, delegate_depth, module);
        self.running_generator_prologue = outer_prologue_flag;
        // A parameter binding that threw leaves the generator finished: without
        // this, a later `next()` on it panicked (see
        // `run_generator_frame_or_complete`).
        let run = match run {
            Ok(run) => run,
            Err(err) => {
                self.mark_generator_completed(gen_value);
                return Err(err);
            }
        };
        // Parked at the barrier: the generator is still `suspendedStart` (its
        // body has not run) but owns a frame whose pc sits just past the
        // prologue, so `next()` continues there instead of rebuilding it.
        if let Some(frame) = run.frame {
            self.store_suspended_generator(
                gen_value,
                frame,
                crate::vm::object::GeneratorState::SuspendedStart,
            );
        }
        Ok(())
    }

    /// `gen.next([v])`: resume the body until the next `yield` or the return,
    /// and report `{ value, done }`.
    pub fn generator_next(
        &mut self,
        id: u64,
        send: Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // Saved before anything is pushed, exactly as `invoke` does: the
        // generator frame must not survive the resume.
        let saved = self.save_execution_state();
        // Captured before the frame is set up: the resume path puts the frame's
        // own open delegates back, and those are *this* frame's, not the
        // resumer's.
        let delegate_depth = self.delegate_stack.len();
        let gen_value = match self.generator_registry.get(&id).cloned() {
            Some(v) => v,
            None => {
                return Err(RuntimeError::TypeError(
                    "generator is no longer alive".to_string(),
                ))
            }
        };
        let state = {
            let Value::Object(obj_ref) = &gen_value else {
                return Err(RuntimeError::TypeError("not a generator".to_string()));
            };
            let borrowed = obj_ref.borrow();
            let Some(gobj) = borrowed.as_generator()
            else {
                return Err(RuntimeError::TypeError("not a generator".to_string()));
            };
            gobj.state
        };
        if state == crate::vm::object::GeneratorState::Completed {
            return Ok(Self::iterator_result(&mut self.heap, Value::Undefined, true));
        }

        if state == crate::vm::object::GeneratorState::SuspendedStart {
            // A generator whose *parameter* prologue already ran (at call time,
            // see `create_generator`) parks with a frame in hand: the body still
            // has not started, so this is still the first resume — but the frame
            // exists and `next()` continues right after the barrier instead of
            // building it again.
            let parked = {
                let Value::Object(obj_ref) = &gen_value else {
                    return Err(RuntimeError::TypeError("not a generator".to_string()));
                };
                let mut gobj = obj_ref.borrow_mut();
                match gobj.as_generator_mut()
                {
                    Some(gobj) if gobj.suspended.is_some() => {
                        gobj.state = crate::vm::object::GeneratorState::Executing;
                        gobj.suspended.take().map(|f| *f)
                    }
                    _ => None,
                }
            };
            if let Some(frame) = parked {
                let resume_pc = frame.pc;
                self.restore_generator_frame(&frame, module)?;
                // No value to deliver: nothing is waiting for `next(v)`'s
                // argument, because the barrier is not a `yield`.
                self.state.jump(resume_pc + 1);
                let closure_depth = self.current_frame_closure_depth();
                let run = self.run_generator_frame_or_complete(
                    &saved,
                    closure_depth,
                    delegate_depth,
                    &gen_value,
                    module,
                )?;
                return Ok(self.finish_generator(&gen_value, run));
            }
            // First resume: open a frame exactly like `invoke` does.
            let (func_id, args, this, captured_vars) = {
                let Value::Object(obj_ref) = &gen_value else {
                    return Err(RuntimeError::TypeError("not a generator".to_string()));
                };
                let gobj = obj_ref.borrow();
                let gobj = gobj.as_generator()
                    .unwrap();
                match module.entry_pc(gobj.func_id) {
                    Some(_) => (gobj.func_id, gobj.args.clone(), gobj.this.clone(), gobj.captured_vars.clone()),
                    None => {
                        return Err(RuntimeError::ReferenceError(format!(
                            "undefined function: {}",
                            gobj.func_id
                        )))
                    }
                }
            };
            let gfunc = self.make_capturing_function_object(func_id, Vec::new());
            self.push_generator_frame(
                func_id,
                &gfunc,
                &this,
                &args,
                &captured_vars,
                module,
            )?;
        } else {
            // Resuming at a `yield`: put the frame slice back and hand the
            // sent value to the `Yield` that is waiting for it.
            let frame = {
                let Value::Object(obj_ref) = &gen_value else {
                    return Err(RuntimeError::TypeError("not a generator".to_string()));
                };
                let mut gobj = obj_ref.borrow_mut();
                let gobj = gobj.as_generator_mut()
                    .unwrap();
                gobj.state = crate::vm::object::GeneratorState::Executing;
                match gobj.suspended.take() {
                    Some(frame) => *frame,
                    None => {
                        // Unreachable through the spec's own state machine, but a
                        // panic here aborts the entire run — keep it local to the
                        // test instead. (`next()` on a *completed* generator is
                        // answered above; this one is running.)
                        gobj.state = crate::vm::object::GeneratorState::Completed;
                        drop(gobj);
                        return Err(RuntimeError::TypeError(
                            "generator is already running".to_string(),
                        ));
                    }
                }
            };
            let resume_pc = frame.pc;
            self.restore_generator_frame(&frame, module)?;
            // `yield expr` evaluates to the value the resumer supplied. The
            // instruction itself does not run again, so the destination is read
            // from the bytecode and written here, with the restored `rbp`.
            let gen_func_id = match &frame.function_val {
                    Value::Object(obj) => obj.borrow().as_function().map(|f| f.func_id),
                _ => None,
            };
            let inst = gen_func_id
                .and_then(|id| module.functions.get(id as usize))
                .and_then(|f| f.instructions.get(resume_pc));
            if let Some(inst) = inst {
                // 命名字段解构：目的寄存器是 `Yield` 声明的第一个操作数，
                // 不再依赖"槽位 0"这个位置约定。
                match inst {
                    Instr::Yield { dst, .. } => self.set_value(*dst, send)?,
                    Instr::YieldDelegate { sent, .. } => self.set_value(*sent, send)?,
                    _ => {}
                }
            }
            self.state.jump(resume_pc + 1);
        }

        let closure_depth = self.state.closure_var_stack.len();
        let run = self.run_generator_frame_or_complete(
            &saved,
            closure_depth,
            delegate_depth,
            &gen_value,
            module,
        )?;
        Ok(self.finish_generator(&gen_value, run))
    }

    /// `gen.return(v)` / `gen.throw(e)`: complete the generator with the given
    /// completion instead of resuming it normally (ES 25.4.3.4 / 25.4.3.5).
    ///
    /// The body *is* resumed, which is the whole point:
    ///
    /// * a **return** completion re-enters the frame at the function's trailing
    ///   `Ret` (`CodeBlock::exit_pc`). That is what makes `Opcode::Ret`'s `finally`
    ///   dispatch fire, and it is why the body cannot simply be abandoned — a
    ///   `finally` that pushes to a log has to run;
    /// * a **throw** completion is handed to the resumed frame's SEH machinery,
    ///   so it lands on the `yield` exactly as if the `yield` had thrown and a
    ///   surrounding `try` can catch it.
    ///
    /// A parked `yield*` intercepts the completion first (ES 14.4.14 step 5):
    /// `return(v)` closes the delegate, `throw(e)` calls its `throw` method.
    /// Re-park a generator at its `YieldDelegate` with the value produced by
    /// a delegate's `return`/`throw` result whose `done` is false.
    ///
    /// ES 14.4.14 resumes the same delegation: the value becomes the result of
    /// the `yield*`, so it must be written into the `YieldDelegate` destination
    /// before the frame is stored again.
    fn park_delegate_yield(
        &mut self,
        gen_value: &Value,
        mut frame: crate::vm::object::SuspendedFrame,
        value: Value,
        module: &Module,
    ) -> Value {
        let func_id = match &frame.function_val {
            Value::Object(obj) => obj.borrow().as_function().map(|f| f.func_id),
            _ => None,
        };
        if let Some(dst) = func_id
            .and_then(|id| module.functions.get(id as usize))
            .and_then(|f| f.instructions.get(frame.pc))
            .and_then(|inst| match inst {
                Instr::YieldDelegate { sent, .. } => Some(sent),
                _ => None,
            })
        {
            if let Operand::Register(reg) = dst {
                if let Some(slot) = frame.registers.get_mut(reg.as_usize()) {
                    *slot = value.clone();
                }
            }
        }
        self.store_suspended_generator(
            gen_value,
            frame,
            crate::vm::object::GeneratorState::SuspendedYield,
        );
        Self::iterator_result(&mut self.heap, value, false)
    }

    /// Park at `YieldDelegate` with the raw inner result object still intact.
    /// Used when a delegate `throw` reports `done:false`: ES 14.4.14 step
    /// 5.b.vi re-yields `innerResult` itself and reads no `value` property.
    fn park_delegate_raw_result(
        &mut self,
        gen_value: &Value,
        frame: crate::vm::object::SuspendedFrame,
        result: Value,
    ) -> Value {
        self.store_suspended_generator(
            gen_value,
            frame,
            crate::vm::object::GeneratorState::SuspendedYield,
        );
        result
    }

    /// Resume the body after a delegate result with `done:true`: the inner
    /// `value` is the value of the `yield*` expression, so it goes into the
    /// `YieldDelegate` destination just like `next(v)` would.
    fn resume_delegate_with_value(
        &mut self,
        gen_value: &Value,
        frame: crate::vm::object::SuspendedFrame,
        value: Value,
        saved: &SavedExecutionState,
        delegate_depth: usize,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let (dst, resume_pc) = match &frame.function_val {
            Value::Object(obj) => obj.borrow().as_function().map(|f| f.func_id),
            _ => None,
        }
        .and_then(|id| module.functions.get(id as usize))
        .and_then(|f| f.instructions.get(frame.pc))
        .and_then(|inst| match inst {
            Instr::YieldDelegate { result, resume, .. } => Some((
                Some(*result),
                resume.try_immd().map(|pc| pc as usize).unwrap_or(frame.pc + 1),
            )),
            _ => None,
        })
        .unwrap_or((None, frame.pc + 1));
        self.restore_generator_frame(&frame, module)?;
        if let Some(dst) = dst {
            self.set_value(dst, value)?;
        }
        self.state.jump(resume_pc);
        let closure_depth = self.state.closure_var_stack.len();
        let run = self.run_generator_frame_or_complete(
            saved,
            closure_depth,
            delegate_depth,
            gen_value,
            module,
        )?;
        Ok(self.finish_generator(gen_value, run))
    }

    /// Deliver an abrupt completion from the delegate protocol into the
    /// generator body, so the body's own `try`/`finally` observes it.
    fn resume_generator_after_error(
        &mut self,
        gen_value: &Value,
        frame: crate::vm::object::SuspendedFrame,
        err: RuntimeError,
        saved: &SavedExecutionState,
        delegate_depth: usize,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        self.restore_generator_frame(&frame, module)?;
        match self.deliver_into_frame(err, saved.frame_depth, module) {
            Ok(()) => {
                let closure_depth = self.state.closure_var_stack.len();
                let run = self.run_generator_frame_or_complete(
                    saved,
                    closure_depth,
                    delegate_depth,
                    gen_value,
                    module,
                )?;
                Ok(self.finish_generator(gen_value, run))
            }
            Err(err) => {
                self.discard_generator_frame();
                self.restore_execution_state(saved);
                self.mark_generator_completed(gen_value);
                Err(err)
            }
        }
    }

    fn generator_abrupt(
        &mut self,
        id: u64,
        completion: Result<Value, RuntimeError>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let saved = self.save_execution_state();
        let delegate_depth = self.delegate_stack.len();
        let gen_value = match self.generator_registry.get(&id).cloned() {
            Some(v) => v,
            None => {
                return Err(RuntimeError::TypeError(
                    "generator is no longer alive".to_string(),
                ))
            }
        };

        let (state, func_id, frame) = {
            let Value::Object(obj_ref) = &gen_value else {
                return Err(RuntimeError::TypeError("not a generator".to_string()));
            };
            let mut borrowed = obj_ref.borrow_mut();
            let Some(gobj) = borrowed.as_generator_mut()
            else {
                return Err(RuntimeError::TypeError("not a generator".to_string()));
            };
            let state = gobj.state;
            let func_id = gobj.func_id;
            let frame = if state == crate::vm::object::GeneratorState::SuspendedYield {
                gobj.state = crate::vm::object::GeneratorState::Executing;
                gobj.suspended.take().map(|f| *f)
            } else {
                None
            };
            (state, func_id, frame)
        };

        if state == crate::vm::object::GeneratorState::Executing {
            // GeneratorValidate step 5: resuming an executing generator throws
            // without changing its state; if the body does not catch, the
            // outer resume marks it completed.
            return Err(RuntimeError::TypeError(
                "Generator is already running".to_string(),
            ));
        }
        // A generator that never started, or already finished, has no frame to
        // unwind: the completion is simply what the caller sees.
        let Some(mut frame) = frame else {
            self.mark_generator_completed(&gen_value);
            return match completion {
                Ok(value) => Ok(Self::iterator_result(&mut self.heap, value, true)),
                Err(err) => Err(err),
            };
        };

        match completion {
            Ok(value) => {
                // ES 14.4.14 step 5.c: pass the return completion through the
                // delegates, innermost first. Keep `frame.delegates` intact for
                // the `done:false` case — delegation is still ongoing then.
                let delegates = frame.delegates.clone();
                let value = match self.return_through_delegates(&delegates, value, module) {
                    Ok(DelegateReturnOutcome::Park(result)) => {
                        self.store_suspended_generator(
                            &gen_value,
                            frame,
                            crate::vm::object::GeneratorState::SuspendedYield,
                        );
                        return Ok(result);
                    }
                    Ok(DelegateReturnOutcome::Complete(value)) => value,
                    Err(err) => {
                        self.close_dstr_iterators_in(&mut frame.dstr_iterators, true, module)?;
                        frame.delegates.clear();
                        return self.resume_generator_after_error(
                            &gen_value,
                            frame,
                            err,
                            &saved,
                            delegate_depth,
                            module,
                        );
                    }
                };
                if let Err(err) =
                    self.close_dstr_iterators_in(&mut frame.dstr_iterators, false, module)
                {
                    return self.resume_generator_after_error(
                        &gen_value, frame, err, &saved, delegate_depth, module,
                    );
                }
                frame.delegates.clear();
                self.restore_generator_frame(&frame, module)?;
                self.state.set_register(Register::Rv, value.clone())?;
                // The function's trailing `Ret` makes `Opcode::Ret`'s `finally`
                // dispatch run on the way out. With no tail `Ret`, park at the
                // function's sentinel instead of the caller's current pc.
                let exit_pc = module.func_exit_pc(func_id).unwrap_or_else(|| {
                    module.functions.get(func_id as usize)
                        .map_or(0, |f| f.instructions.len())
                });
                self.state.jump(exit_pc);
                let closure_depth = self.state.closure_var_stack.len();
                let run = self.run_generator_frame_or_complete(
                    &saved,
                    closure_depth,
                    delegate_depth,
                    &gen_value,
                    module,
                )?;
                match run.yielded {
                    // A `finally` that yields keeps the generator alive.
                    Some(_) => Ok(self.finish_generator(&gen_value, run)),
                    // Otherwise the completion's value is what the caller gets.
                    // `run.rv` cannot be used: the function's exit block opens
                    // with the implicit `Mov rv, undefined`, so a `finally` that
                    // merely runs would report `undefined` (see §2.1x).
                    None => {
                        self.mark_generator_completed(&gen_value);
                        Ok(Self::iterator_result(&mut self.heap, value, true))
                    }
                }
            }
            Err(RuntimeError::Thrown(reason)) => {
                self.close_dstr_iterators_in(&mut frame.dstr_iterators, true, module)?;
                // ES 14.4.14 step 5.b: a delegate with its own `throw`
                // consumes the completion; without one, `IteratorClose` runs
                // before the protocol-violation TypeError.
                let Some(wrapped) = frame.delegates.last().cloned() else {
                    return self.resume_generator_after_error(
                        &gen_value,
                        frame,
                        RuntimeError::Thrown(reason),
                        &saved,
                        delegate_depth,
                        module,
                    );
                };
                let iter = self.delegate_js_iterator(&wrapped)
                    .unwrap_or_else(|| wrapped.clone());
                let throw_method = match self.get_member(
                    &iter,
                    &PropertyKey::well_known("throw").expect("well-known name"),
                    module,
                ) {
                    Ok(method) => method,
                    Err(err) => {
                        return self.resume_generator_after_error(
                            &gen_value, frame, err, &saved, delegate_depth, module
                        )
                    }
                };
                if throw_method.is_undefined() || throw_method.is_null() {
                    // Close first, and let a throwing `return()` replace the
                    // protocol violation (ES 14.4.14 step 5.b.iii.2).
                    frame.delegates.pop();
                    let err = match self.iterator_close(wrapped, None, false, module) {
                        Ok(()) => RuntimeError::TypeError(
                            "iterator does not have a throw method".to_string(),
                        ),
                        Err(err) => err,
                    };
                    return self.resume_generator_after_error(
                        &gen_value, frame, err, &saved, delegate_depth, module
                    );
                }
                if !throw_method.is_callable() {
                    let err = RuntimeError::TypeError(
                        "iterator.throw is not a function".to_string(),
                    );
                    return self.resume_generator_after_error(
                        &gen_value, frame, err, &saved, delegate_depth, module
                    );
                }
                let inner = match self.invoke(&throw_method, iter, &[reason], module) {
                    Ok(inner) => inner,
                    Err(err) => {
                        return self.resume_generator_after_error(
                            &gen_value, frame, err, &saved, delegate_depth, module
                        )
                    }
                };
                if !inner.is_object() {
                    let err = RuntimeError::TypeError(
                        "iterator.throw() returned a non-object value".to_string(),
                    );
                    return self.resume_generator_after_error(
                        &gen_value, frame, err, &saved, delegate_depth, module
                    );
                }
                let done = match self.get_member(
                    &inner,
                    &PropertyKey::well_known("done").expect("well-known name"),
                    module,
                ) {
                    Ok(done) => done.to_boolean(),
                    Err(err) => {
                        return self.resume_generator_after_error(
                            &gen_value, frame, err, &saved, delegate_depth, module
                        )
                    }
                };
                if !done {
                    // ES 14.4.14 step 5.b.vi: re-yield the whole result object.
                    // Reading `value` here would observe a getter too early.
                    return Ok(self.park_delegate_raw_result(&gen_value, frame, inner));
                }
                let value = match self.get_member(
                    &inner,
                    &PropertyKey::well_known("value").expect("well-known name"),
                    module,
                ) {
                    Ok(value) => value,
                    Err(err) => {
                        return self.resume_generator_after_error(
                            &gen_value, frame, err, &saved, delegate_depth, module
                        )
                    }
                };
                self.resume_delegate_with_value(
                    &gen_value,
                    frame,
                    value,
                    &saved,
                    delegate_depth,
                    module,
                )
            }
            Err(other) => {
                self.close_dstr_iterators_in(&mut frame.dstr_iterators, true, module)?;
                Err(other)
            }
        }
    }

    /// The bytecode function this frame belongs to, when it is known.
    ///
    /// The current frame's function object (`FunctionObject`, or a bare
    /// 函数对象句柄（用于恢复挂起点）。
    /// 当前帧的函数对象。
    ///
    /// **判定的唯一来源**。以前是 `State::function_val` 外加一条平行的
    /// `function_stack`（存调用方的值）—— 那两套记账与"帧是谁"是分离的，
    /// 一次嵌套运行之后可以对不上（§9.3 实测：`frames.last().func = objFn#5`
    /// 而 `function_val = objFn#1`）。现在它由帧回答，那种分叉按构造消失。
    ///
    /// 没有帧时返回 `undefined`：`run` 在任何指令之前总会压顶层脚本帧，
    /// 所以运行期不该出现空 `frames`（与 `State::pc()` 同一条约定）。
    fn current_func(&self) -> Value {
        self.state
            .frames
            .last()
            .map(|frame| frame.func.clone())
            .unwrap_or(Value::Undefined)
    }

    /// 当前帧的 `this` 绑定。
    ///
    /// **判定的唯一来源**。取代了 `State::this_val` + 平行的 `this_stack` 那两套记账。
    /// 没有帧时返回 `undefined`，与 `State::pc()` / `VM::current_func()` 同一条约定。
    fn current_this(&self) -> Value {
        self.state
            .frames
            .last()
            .map(|frame| frame.this.clone())
            .unwrap_or(Value::Undefined)
    }

    /// 当前帧的实参个数（`Opcode::Arguments` / `MakeRest` 与"没传的形参读 undefined"
    /// 那条规则都靠它）。
    fn current_argc(&self) -> usize {
        self.state.frames.last().map_or(0, |frame| frame.argc)
    }

    /// 当前帧的 `new.target`。箭头函数在创建时快照这个值，所以它也是每帧的。
    fn current_new_target(&self) -> Value {
        self.state
            .frames
            .last()
            .map(|frame| frame.new_target.clone())
            .unwrap_or(Value::Undefined)
    }

    fn current_function_id(&self) -> Option<u32> {
        match &self.current_func() {
            Value::Object(obj_ref) => obj_ref
                .borrow().as_function()
                .map(|f| f.func_id),
            _ => None,
        }
    }

    /// Hand an error to the *enclosing generator frame's* handlers.
    ///
    /// `boundary` is the resumer's control-stack depth: the frame's own handlers
    /// sit above it and win, anything below is left to the caller (returned as
    /// `Err`), which is what keeps the nested loop's bookkeeping sound.
    fn deliver_into_frame(
        &mut self,
        err: RuntimeError,
        boundary: usize,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        let Some(exc) = self.as_js_exception(&err) else {
            return Err(err);
        };
        self.with_invoke_boundary(boundary, |vm| vm.handle_throw(exc, module))
    }

    /// Drive the generator frame that is currently installed until it yields or
    /// returns, then take the frame down and restore the resumer's context.
    ///
    /// On `Err` the caller's context has already been restored.
    fn run_generator_frame(
        &mut self,
        saved: &SavedExecutionState,
        closure_depth: usize,
        delegate_depth: usize,
        module: &Module,
    ) -> Result<GeneratorRunOutcome, RuntimeError> {
        // A generator body is a Rust-driven frame, exactly like the callee of
        // `invoke_with_new_target`: an exception that reaches the frame's
        // bottom must come back as `Err(Thrown(_))` so the *resumer* dispatches
        // it. Letting it jump straight to a handler outside the frame would
        // unwind control-stack entries the nested loop still has to pop.
        let outcome = self.with_invoke_boundary(saved.frame_depth, |vm| {
            vm.generator_yielded = None;
            vm.generator_yielded_raw = false;
            // 出口改成"回到 resumer 那一帧"：生成器**返回**时 `Ret` 把它收掉；
            // 而 `yield` / `PrologueEnd` 泊车时帧**还在**，靠 `step` 返回 `false`
            // （它们把**自己那帧**的 pc 停在哨兵上）退出循环 —— 帧留着是刻意的，
            // 挂起态就是那个没被收掉的帧。
            //
            // 边界取 `saved.frame_depth`（`save_execution_state` 在**装帧之前**取的），
            // 而不是 `frames.len() - 1`：后者等于"假设生成器帧一定装好了"。
            let boundary = saved.frame_depth;
            (|| -> Result<(), RuntimeError> {
                loop {
                    if vm.state.frames.len() <= boundary {
                        break;
                    }
                    if !vm.step(module)? {
                        break;
                    }
                }
                Ok(())
            })()
        });

        // A `yield` left the frame on the value stack: lift it out before the
        // resumer's context is restored (which would rewind `rsp` below it).
        let yielded = self.generator_yielded.take();
        let yielded_raw = std::mem::take(&mut self.generator_yielded_raw);
        let frame = if yielded.is_some() {
            Some(self.extract_generator_frame(closure_depth, delegate_depth, saved.seh))
        } else {
            None
        };
        let rv = self.state.get_register(Register::Rv)?;
        if frame.is_some() {
            self.discard_generator_frame();
        }
        self.restore_execution_state(saved);
        outcome?;
        Ok(GeneratorRunOutcome { yielded, yielded_raw, frame, rv })
    }

    /// Unwind the bookkeeping of a frame that suspended: `Ret` never ran, so its
    /// control entries are gone with `frames` itself. The value
    /// stack and the other stacks are rewound by `restore_execution_state`.
    fn discard_generator_frame(&mut self) {
        // `Ret` 没跑，所以帧的**附带状态**（它自己的闭包映射 / try 记录）也没被收 ——
        // 按本帧记录的水位、走同一个"退帧"助手收掉。
        let (closure_depth, seh_depth) = self
            .state
            .frames
            .last()
            .map(|frame| (frame.closure_depth, frame.seh_depth))
            .unwrap_or((0, 0));
        self.unwind_frames_to(
            self.state.frames.len().saturating_sub(1),
            closure_depth,
            seh_depth,
        );
    }

    /// Report what a finished run means for the generator object.
    /// Run a generator frame, marking the generator **completed** if the body
    /// lets an exception escape.
    ///
    /// The `?` alone is not enough: a generator whose body threw is finished for
    /// good, and leaving it in `Executing` made the *next* `next()` fall into the
    /// "resume at a yield" path with no suspended frame — which hit
    /// `expect("SuspendedYield without a frame")` and **aborted the whole run**
    /// instead of failing one test.
    fn run_generator_frame_or_complete(
        &mut self,
        saved: &SavedExecutionState,
        closure_depth: usize,
        delegate_depth: usize,
        gen_value: &Value,
        module: &Module,
    ) -> Result<GeneratorRunOutcome, RuntimeError> {
        match self.run_generator_frame(saved, closure_depth, delegate_depth, module) {
            Ok(run) => Ok(run),
            Err(err) => {
                self.mark_generator_completed(gen_value);
                Err(err)
            }
        }
    }

    fn finish_generator(
        &mut self,
        gen_value: &Value,
        run: GeneratorRunOutcome,
    ) -> Value {
        match (run.yielded, run.frame) {
            (Some(value), Some(frame)) => {
                self.store_suspended_generator(
                    gen_value,
                    frame,
                    crate::vm::object::GeneratorState::SuspendedYield,
                );
                if run.yielded_raw {
                    value
                } else {
                    Self::iterator_result(&mut self.heap, value, false)
                }
            }
            _ => {
                self.mark_generator_completed(gen_value);
                Self::iterator_result(&mut self.heap, run.rv, true)
            }
        }
    }

    /// Park a generator frame.
    ///
    /// `state` is `SuspendedYield` after a `yield` and `SuspendedStart` when the
    /// frame stopped at the parameter-prologue barrier: both own a resumable
    /// frame (`next()` continues at `frame.pc + 1`), but only the former reports
    /// a value.
    fn store_suspended_generator(
        &mut self,
        gen_value: &Value,
        frame: crate::vm::object::SuspendedFrame,
        state: crate::vm::object::GeneratorState,
    ) {
        if let Value::Object(obj_ref) = gen_value {
            let mut gobj = obj_ref.borrow_mut();
            if let Some(gobj) = gobj.as_generator_mut()
            {
                gobj.state = state;
                gobj.suspended = Some(Box::new(frame));
            }
        }
    }

    fn mark_generator_completed(&mut self, gen_value: &Value) {
        if let Value::Object(obj_ref) = gen_value {
            let mut gobj = obj_ref.borrow_mut();
            if let Some(gobj) = gobj.as_generator_mut()
            {
                gobj.state = crate::vm::object::GeneratorState::Completed;
                gobj.suspended = None;
            }
        }
    }

    /// The JS iterator behind a `MakeIterator` wrapper, when there is one.
    fn delegate_js_iterator(&self, iter: &Value) -> Option<Value> {
        let Value::Object(obj_ref) = iter else {
            return None;
        };
        let borrowed = obj_ref.borrow();
        let it = borrowed.as_native_iterator()?;
        match &*it.state().borrow() {
            crate::vm::iterator::NativeIteratorState::Js { iterator } => Some(iterator.clone()),
            _ => None,
        }
    }

    /// `IteratorClose` for every iterator a `yield*` left open, innermost first.
    ///
    /// `GetMethod(iterator, "return")` — absent means nothing to do — then the
    /// call, then the "result must be an object" check (ES 7.4.6).
    fn close_delegates(
        &mut self,
        delegates: &[Value],
        value: &Value,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        for iter in delegates.iter().rev() {
            // Unwrap the `MakeIterator` wrapper: its native `return` is
            // `IteratorClose`, which *swallows* whatever `return()` throws. A
            // `yield*` has to see it (`? Call(return, iterator, …)` in step
            // 5.c.iv — `star-rhs-iter-rtrn-rtrn-call-err.js`).
            let iter = self.delegate_js_iterator(iter).unwrap_or_else(|| iter.clone());
            let return_method = self.get_member(&iter, &PropertyKey::well_known("return").expect("well-known name"), module)?;
            if return_method.is_undefined() || return_method.is_null() {
                continue;
            }
            if !return_method.is_callable() {
                return Err(RuntimeError::TypeError(
                    "iterator.return is not a function".to_string(),
                ));
            }
            let result = self.invoke(&return_method, iter, &[value.clone()], module)?;
            if !result.is_object() {
                return Err(RuntimeError::TypeError(
                    "iterator.return() returned a non-object value".to_string(),
                ));
            }
        }
        Ok(())
    }

    /// Put a suspended generator frame back on the stacks.
    ///
    /// Everything except the program counter: `generator_next` continues after
    /// the `Yield`, an abrupt completion re-enters at the function's `Ret` (see
    /// `CodeBlock::exit_pc`).
    fn restore_generator_frame(
        &mut self,
        frame: &crate::vm::object::SuspendedFrame,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        let base = self.state.data_stack.len();
        self.delegate_stack.extend(frame.delegates.iter().cloned());
        self.state.data_stack.extend(frame.data.iter().cloned());
        let callee_func = frame.function_val.clone();
        self.state.enter_frame()?;
        // Same boundary rule as `open_frame`: the restored maps belong to this
        // frame, so its environment starts *before* them.
        let closure_depth = self.state.closure_var_stack.len();
        for map in &frame.closure_maps {
            self.state.closure_var_stack.push(map.clone());
        }
        // The body's live exception handlers come back with the frame; a
        // `finally` that had not run yet must still run.
        // 帧的 `seh_depth` 记的是**这些记录之前**的水位 —— 与 `open_frame` 的约定
        // 一致（帧出生时、自己的任何记录入栈之前）。记在 extend 之后会让这些记录
        // 落在帧界之外：`Ret` 尾声按帧界扫描时找不到它们（`gen.return()` 的
        // finally 不跑），退帧时也漏弹它们。
        let seh_depth = self.state.seh_stack.len();
        self.state.seh_stack.extend(frame.seh.iter().cloned());
                        let func_id = match &callee_func {
            Value::Object(obj) => obj.borrow().as_function().map(|f| f.func_id),
            _ => None,
        };
        let sentinel_pc = func_id
            .and_then(|id| module.functions.get(id as usize))
            .map_or(0, |f| f.instructions.len());
        self.state.note_frame(FrameBirth {
            completion: frame.completion.clone(),
            geometry: Some((base + frame.argc, base + frame.argc + frame.bp_offset)),
            pc: sentinel_pc,
            func_id: func_id.unwrap_or(0),
            func: callee_func,
            this: frame.this.clone(),
            this_state: THIS_NONE,
            argc: frame.argc,
            construct: false,
            new_target: Value::Undefined,
            closure_depth,
            seh_depth,
        });
        // 恢复生成器快照里的寄存器窗口到刚建好的帧（P3 §3.4）。
        if let Some(active) = self.state.frames.last_mut() {
            active.registers = frame.registers.clone();
            active.dstr_iterators = frame.dstr_iterators.clone();
        }
        Ok(())
    }

    /// One past the last instruction: `Ret` (and `Yield`) land here, which is
    /// what terminates the nested `step` loop.
    fn resume_sentinel(&self, module: &Module) -> usize {
        module
            .functions
            .get(self.current_func_id() as usize)
            .map_or(0, |f| f.instructions.len())
    }

    /// `{ value, done }` — the shape every iterator result has.
    fn iterator_result(heap: &mut Heap, value: Value, done: bool) -> Value {
        let mut result = crate::vm::object::OrdinaryObject::new();
        if let Some(proto) = heap.realm().prototype("Object") {
            result.set_prototype(Some(proto));
        }
        // `result` 是 OrdinaryObject：走它的 inherent `property_set`（不带堆）。
        let _ = result.property_set(
            heap,
            PropertyKey::well_known("value").expect("well-known name"),
            value,
        );
        let _ = result.property_set(
            heap,
            PropertyKey::well_known("done").expect("well-known name"),
            Value::Bool(done),
        );
        Value::Object(heap.alloc(Object::Ordinary(result)))
    }

    /// Snapshot of everything a nested call must restore afterwards — the same
    /// inventory `invoke_with_new_target` saves.
    fn save_execution_state(&self) -> SavedExecutionState {
        // 常驻的**不变量监视器**（不是一次性探针）：`rbp` 必须恒等于当前帧的基址。
        // 违反它意味着又有地方把 `rbp` 当成了"调用准备 / 原生实参参照系"用 ——
        // 那正是 §25/§42 那两轮连续回退的根源，所以监视器留在源码里而不是测完就撤。
        //
        // 取样点选在保存现场：这是**唯一**会把这整套状态交给"嵌套执行"的地方
        // （生成器体 / 原生回调进来的解释器循环），也就是最容易丢掉"当前帧是谁"的地方。
        vm_trace(|w| {
            let base = self.state.frames.last().map(|frame| frame.base);
            if base != Some(self.state.rbp) {
                let _ = std::io::Write::write_fmt(
                    w,
                    format_args!(
                        "M2 探针(save): rbp={} 所在帧 base={:?} frames={} rsp={}\n",
                        self.state.rbp,
                        base,
                        self.state.frames.len(),
                        self.state.rsp,
                    ),
                );
            }
        });
        SavedExecutionState {
            rsp: self.state.rsp,
            // **不能**省：生成器体的帧在挂起前记下这里，恢复时几何已经挪了
            // （`restore_generator_frame` 按新的栈底重建），实测 5 处不匹配，
            // 全部在 `language/expressions/yield/*` 与 class 计算属性名那几条（§44.2）。
            rbp: self.state.rbp,
            closure: self.state.closure_var_stack.len(),
            seh: self.state.seh_stack.len(),
            frame_depth: self.state.frames.len(),
            delegate: self.delegate_stack.len(),
            registers: self
                .state
                .frames
                .last()
                .map(|f| f.registers.clone())
                .unwrap_or_else(|| std::array::from_fn(|_| Value::Undefined)),
        }
    }

    fn restore_execution_state(&mut self, saved: &SavedExecutionState) {
        self.unwind_frames_to(saved.frame_depth, saved.closure, saved.seh);
        // 快照**压过** `unwind_frames_to` 刚定好的派生值 —— 与 `save_execution_state`
        // 里那条注释成对：这两份都属于挂起前的几何（§44.2 实测 5 处不等）。
        self.state.rbp = saved.rbp;
        self.state.rsp = saved.rsp;
        self.delegate_stack.truncate(saved.delegate);
        // 寄存器已随帧走，恢复当前帧的窗口（P3 §3.4）。
        if let Some(frame) = self.state.frames.last_mut() {
            frame.registers = saved.registers.clone();
        }
    }

    /// The prototype a `[[Construct]]` should give the new instance.
    fn prototype_from_constructor(
        &self,
        constructor_val: &Value,
        new_target: Option<&Value>,
    ) -> Option<Value> {
        if let Some(Value::Object(nt)) = new_target {
            if let Some(desc) = nt.borrow().property_get(&PropertyKey::well_known("prototype").expect("well-known name")) {
                if desc.value.is_object() {
                    return Some(desc.value);
                }
            }
        }
        match constructor_val {
            Value::Object(obj_ref) => obj_ref
                .borrow()
                .property_get(&PropertyKey::well_known("prototype").expect("well-known name"))
                .map(|d| d.value),
            _ => None,
        }
    }

    /// `GetPrototypeFromConstructor`（ES 10.1.14）：`[[Get]]` newTarget 的
    /// `"prototype"`，**不是**读自有属性描述符 —— accessor 必须被执行
    /// （`custom-proto-access-detaches-buffer` 的 getter 会 detach buffer）。
    fn prototype_from_constructor_get(
        &mut self,
        constructor_val: &Value,
        new_target: Option<&Value>,
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        let prototype_key = PropertyKey::well_known("prototype").expect("well-known name");
        if let Some(nt) = new_target {
            let value = self.get_member(nt, &prototype_key, module)?;
            if value.is_object() {
                return Ok(Some(value));
            }
        }
        let value = self.get_member(constructor_val, &prototype_key, module)?;
        Ok(if value.is_object() { Some(value) } else { None })
    }

    /// `new TA(arrayLike)` 的 array-like 路径（ES 23.2.5.1 步骤 5–10）。
    ///
    /// `Get(arrayLike, "length")` → `ToLength` → 逐个 `Get(arrayLike, k)` +
    /// `ToNumber`。两处转换都可观察（accessor 会执行、`valueOf` 会跑用户
    /// 代码），所以只能在这里做 —— 内建层没有 module，只能做近似转换。
    fn typedarray_array_like_numbers(
        &mut self,
        source: &Value,
        module: &Module,
    ) -> Result<Vec<f64>, RuntimeError> {
        let length_key = PropertyKey::well_known("length").expect("well-known name");
        let length_value = self.get_member(source, &length_key, module)?;
        let length = match length_value {
            Value::Number(n) => {
                if n.is_nan() {
                    0.0
                } else {
                    n.trunc().max(0.0)
                }
            }
            other => {
                let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
                let n = ops.to_number(&other)?;
                if n.is_nan() { 0.0 } else { n.trunc().max(0.0) }
            }
        };
        // ES 23.2.5.1 步骤 7：尺寸上限在分配之前拦（`new Uint8Array({length:
        // 2 ** 31})` 以前会真的去要 2GiB，把整个分片干掉）。
        let count = crate::vm::exotic::typedarray::checked_byte_length(length, 1)? as usize;
        let mut out = Vec::with_capacity(count.min(1 << 20));
        for index in 0..count {
            let key = PropertyKey::element(&mut self.heap, index as u64);
            let element = self.get_member(source, &key, module)?;
            let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
            out.push(ops.to_number(&element)?);
        }
        Ok(out)
    }

    /// Lift the frame currently on top of the value stack out of it, so the
    /// stack can be rewound to the resumer's position.
    fn extract_generator_frame(
        &mut self,
        closure_depth: usize,
        delegate_depth: usize,
        seh_depth: usize,
    ) -> crate::vm::object::SuspendedFrame {
        let argc = self.current_argc();
        let start = self.state.rbp.saturating_sub(argc);
        let end = self.state.rsp.min(self.state.data_stack.len());
        let data = if end > start {
            self.state.data_stack[start..end].to_vec()
        } else {
            Vec::new()
        };
        crate::vm::object::SuspendedFrame {
            data,
            argc,
            bp_offset: self.state.rsp.saturating_sub(self.state.rbp),
            pc: self.generator_yield_pc,
            this: self.current_this(),
            function_val: self.current_func(),
            closure_maps: self
                .state
                .closure_var_stack
                .get(closure_depth..)
                .unwrap_or_default()
                .to_vec(),
            registers: self
                .state
                .frames
                .last()
                .map(|f| f.registers.clone())
                .unwrap_or_else(|| std::array::from_fn(|_| Value::Undefined)),
            completion: self
                .state
                .frames
                .last()
                .and_then(|frame| frame.completion.clone()),
            delegates: self
                .delegate_stack
                .get(delegate_depth..)
                .unwrap_or_default()
                .to_vec(),
            dstr_iterators: self
                .state
                .frames
                .last()
                .map(|frame| frame.dstr_iterators.clone())
                .unwrap_or_default(),
            seh: self
                .state
                .seh_stack
                .get(seh_depth..)
                .unwrap_or_default()
                .to_vec(),
        }
    }

    /// `GetIterator` (ES6 §7.4.1): produce the internal iterator for `src`.
    ///
    /// Fast path for arrays/strings/`arguments`; otherwise call
    /// `src[Symbol.iterator]()`.
    /// `%TypedArray%.prototype` 的 `keys()` / `values()` / `entries()`。
    ///
    /// 三者都返回**迭代器**，只有 VM 能构造。做法是复用 `Array` 那条快照迭代器
    /// （`NativeIteratorState::Array`），只是预先把 items 算成各自该有的形态：
    ///   `values`  → 元素值
    ///   `keys`    → 下标（数字）
    ///   `entries` → `[下标, 值]` 的二元数组
    fn make_typed_array_iterator(
        &mut self,
        receiver: &Value,
        method: &str,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::iterator::{ArrayIterKind, NativeIteratorState};
        let kind = match method {
            "keys" => ArrayIterKind::Keys,
            "entries" => ArrayIterKind::Entries,
            _ => ArrayIterKind::Values,
        };
        let Value::Object(o) = receiver else {
            return Err(RuntimeError::TypeError(
                "TypedArray iterator called on a non-object".to_string(),
            ));
        };
        if o.borrow().as_typed_array().is_none() {
            return Err(RuntimeError::TypeError(
                "TypedArray iterator called on a non-TypedArray".to_string(),
            ));
        }
        // TypedArray iterators are Array Iterators over the live view: each
        // step rereads `length` and the indexed element.
        Ok(self.new_native_iterator(NativeIteratorState::ArrayLike {
            source: receiver.clone(),
            idx: 0,
            kind,
        }))
    }

    /// `Array.prototype.{keys,values,entries}`（ES 23.1.3.28-30）：惰性迭代器。
    fn make_array_iterator(
        &mut self,
        target: &Value,
        method: &str,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::iterator::{ArrayIterKind, NativeIteratorState};
        let kind = match method {
            "keys" => ArrayIterKind::Keys,
            "entries" => ArrayIterKind::Entries,
            _ => ArrayIterKind::Values,
        };
        Ok(self.new_native_iterator(NativeIteratorState::ArrayLike {
                source: target.clone(),
                idx: 0,
                kind,
            }))
    }

    fn make_iterator(&mut self, src: Value, module: &Module) -> Result<Value, RuntimeError> {
        if std::env::var("BIUJS_TRACE_ITER").is_ok() {
            eprintln!("[make_iter] src_type={}", src.type_of());
        }

        // A native iterator is its own iterator, so `for (x of arr.keys())`
        // must not try to call `[Symbol.iterator]` on it (which would recurse).
        if let Value::Object(obj_ref) = &src {
            if obj_ref.borrow().as_native_iterator().is_some() {
                return Ok(self.new_native_iterator(
                    crate::vm::iterator::NativeIteratorState::Js {
                        iterator: src.clone(),
                    },
                ));
            }
        }

        // ES 7.4.2 `GetIterator` starts with `GetMethod(obj, @@iterator)`, and
        // that step is *observable for every source*: a getter can throw, the
        // method can be replaced, and `delete Array.prototype[Symbol.iterator]`
        // has to turn `var [x] = [1]` into a TypeError.
        //
        // Skipping the lookup for real arrays and strings made all three cases
        // invisible. The fast path is still taken when the method resolves to
        // the built-in factory, so an ordinary `for (x of arr)` is unchanged.
        let factory = self.get_member(&src, &iterator_symbol_key(), module)?;
        self.make_iterator_with(src, factory, module)
    }

    /// 从**已经取出的** `@@iterator` 方法建迭代器。
    ///
    /// `Array.from` 已经做过一次 `GetMethod(items, @@iterator)`（规范里只查一次，
    /// 再查一次会让 getter 跑两遍），所以把 `make_iterator` 的前缀和其余部分拆开。
    fn make_iterator_with(
        &mut self,
        src: Value,
        factory: Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::iterator::NativeIteratorState;
        if !factory.is_callable() {
            return Err(RuntimeError::TypeError(format!(
                "{} is not iterable",
                src.type_of()
            )));
        }
        // `Array.prototype[Symbol.iterator]` *is* `Array.prototype.values`
        // (ES 23.1.3.30)。这里按**函数对象身份**与注册期钉住的 SpecialOp 判断，
        // 不能比名字：String 迭代器与 TypedArray 迭代器曾是同一个名字/工厂，
        // 会把 `String.prototype[@@iterator].call(obj)` 误判成 array-like。
        let array_values_fn = self
            .builtin_proto("Array")
            .borrow()
            .property_get(&PropertyKey::well_known("values").expect("well-known name"))
            .map(|d| d.value);
        let is_array_factory = array_values_fn
            .as_ref()
            .is_some_and(|v| v.strict_eq(&factory))
            || Self::native_special_op(&factory)
                == Some(crate::vm::native::SpecialOp::ArrayIteratorFactory);

        // The built-in array factory is *generic*: it iterates any receiver
        // through `ToObject` + `LengthOfArrayLike` + indexed `[[Get]]`.
        // `array_like_entries` does that (including boxing primitive receivers —
        // a string receiver iterates its code units as indices; code points are
        // what the **string** iterator factory does).
        let state = if is_array_factory {
            Some(NativeIteratorState::ArrayLike {
                kind: crate::vm::iterator::ArrayIterKind::Values,
                source: src.clone(),
                idx: 0,
            })
        } else {
            None
        };

        let state = match state {
            Some(state) => state,
            None => {
                // `src[Symbol.iterator]()` — custom iterators and the string
                // iterator factory go through the normal call path. The
                // string iterator itself does the ToString(receiver) coercion.
                let iterator = self.invoke(&factory, src.clone(), &[], module)?;
                crate::vm::iterator::NativeIteratorState::Js { iterator }
            }
        };

        Ok(self.new_native_iterator(state))
    }

    /// The `SpecialOp` behind a native function value, when it is a VmSpecial.
    fn native_special_op(value: &Value) -> Option<crate::vm::native::SpecialOp> {
        let Value::Object(obj_ref) = value else {
            return None;
        };
        let borrowed = obj_ref.borrow();
        let nf = borrowed.as_native_function()?;
        match nf.spec().call {
            crate::vm::native::NativeEntry::VmSpecial(op) => Some(op),
            _ => None,
        }
    }

    /// Allocate a native iterator instance with the intrinsic prototype that
    /// matches its internal slot kind (`%ArrayIteratorPrototype%` etc).
    fn new_native_iterator(
        &mut self,
        state: crate::vm::iterator::NativeIteratorState,
    ) -> Value {
        use crate::vm::iterator::NativeIteratorState;
        let proto_name = match &state {
            NativeIteratorState::Array { .. } | NativeIteratorState::ArrayLike { .. } => {
                "ArrayIteratorPrototype"
            }
            NativeIteratorState::String { .. } => "StringIteratorPrototype",
            NativeIteratorState::Map { .. } => "MapIteratorPrototype",
            NativeIteratorState::Set { .. } => "SetIteratorPrototype",
            NativeIteratorState::Js { .. } => "IteratorPrototype",
        };
        let proto = self.heap.realm().prototype(proto_name);
        let iter_obj = crate::vm::iterator::NativeIteratorObject::new(state, proto);
        Value::Object(self.heap.alloc(Object::NativeIterator(iter_obj)))
    }

    /// Create a String iterator (ES 21.1.5) over an already-coerced string.
    ///
    /// Splits the string into code points: a surrogate pair is one element,
    /// lone surrogates stay as single-code-unit elements (WTF-8).
    pub(crate) fn create_string_iterator(
        &mut self,
        text: &crate::vm::wtf8::Wtf8Buf,
    ) -> Value {
        use crate::vm::iterator::NativeIteratorState;
        let units: Vec<u16> = text.units().collect();
        let mut chars = Vec::new();
        let mut i = 0;
        while i < units.len() {
            if (0xD800..=0xDBFF).contains(&units[i])
                && i + 1 < units.len()
                && (0xDC00..=0xDFFF).contains(&units[i + 1])
            {
                chars.push(Value::string_from_units(&[units[i], units[i + 1]]));
                i += 2;
            } else {
                chars.push(Value::string_from_units(&[units[i]]));
                i += 1;
            }
        }
        self.new_native_iterator(NativeIteratorState::String { chars, idx: 0 })
    }

    /// One step of `IterateNext`: returns `(value, done)`.
    fn iterator_next(
        &mut self,
        iter_val: Value,
        send: Option<Value>,
        module: &Module,
    ) -> Result<(Value, bool), RuntimeError> {
        use crate::vm::iterator::{native_next, NativeIteratorState};

        let iter_obj = match &iter_val {
            Value::Object(obj_ref) => *obj_ref,
            _ => {
                return Err(RuntimeError::TypeError(
                    "IteratorNext on non-iterator".to_string(),
                ));
            }
        };

        // 惰性数组迭代器：每一步都重读 `length` 与 `A[k]`（ES 23.1.5.2.1）。
        // 边迭代边 `splice` / `push` 的用例靠这里才正确；`native_next` 只有
        // `heap`，跑不了 `[[Get]]`（访问器 / Proxy 都需要 VM）。
        let array_like = {
            let borrowed = iter_obj.borrow();
            let Some(it) = borrowed.as_native_iterator() else {
                return Err(RuntimeError::TypeError(
                    "IteratorNext on non-iterator".to_string(),
                ));
            };
            match &*it.state().borrow() {
                NativeIteratorState::ArrayLike { source, idx, kind } => {
                    Some((source.clone(), *idx, *kind))
                }
                _ => None,
            }
        };
        if let Some((source, idx, kind)) = array_like {
            use crate::vm::iterator::ArrayIterKind;
            // ES 23.1.5.2.1 step 12: once exhausted, [[IteratedObject]] is
            // cleared, so later pushes never make the iterator live again.
            if source.is_undefined() {
                return Ok((Value::Undefined, true));
            }
            if let Value::Object(obj_ref) = &source {
                let borrowed = obj_ref.borrow();
                if borrowed
                    .as_typed_array()
                    .is_some_and(|typed_array| typed_array.is_detached())
                {
                    return Err(RuntimeError::TypeError(
                        "Array iterator over a detached TypedArray".to_string(),
                    ));
                }
            }
            // 快路径：真正的数组，`length` 是**不可重定义**的数据属性（数组的
            // `length` 不能换成访问器），直接读密集存储即可 —— 省掉每步一次
            // 原型链查找，`for (x of arr)` 是热路径。
            let dense = match &source {
                Value::Object(obj_ref) => obj_ref.borrow().as_array().map(|arr| {
                    (
                        arr.len(),
                        arr.get(idx).cloned(),
                    )
                }),
                _ => None,
            };
            let (len, dense_element) = match dense {
                Some((len, element)) => (len, element),
                None => (self.array_like_length(&source, module)?, None),
            };
            if idx >= len {
                {
                    let borrowed = iter_obj.borrow();
                    let it = borrowed
                        .as_native_iterator()
                        .expect("checked as a native iterator above");
                    if let NativeIteratorState::ArrayLike { source, .. } =
                        &mut *it.state().borrow_mut()
                    {
                        *source = Value::Undefined;
                    }
                }
                return Ok((Value::Undefined, true));
            }
            let key = PropertyKey::element(&mut self.heap, idx as u64);
            // 空位（或非数组接收者）仍要走 `[[Get]]`：原型链上的值也算数。
            let read = |vm: &mut Self| -> Result<Value, RuntimeError> {
                match dense_element.clone() {
                    Some(value) => Ok(value),
                    None => vm.get_member(&source, &key, module),
                }
            };
            let value = match kind {
                ArrayIterKind::Keys => Value::Number(idx as f64),
                ArrayIterKind::Values => read(self)?,
                ArrayIterKind::Entries => {
                    let element = read(self)?;
                    Value::Object(self.heap.alloc(crate::vm::gc::Object::Array(
                        crate::vm::object::ArrayObject::from_vec(vec![
                            Value::Number(idx as f64),
                            element,
                        ]),
                    )))
                }
            };
            {
                let borrowed = iter_obj.borrow();
                let it = borrowed
                    .as_native_iterator()
                    .expect("checked as a native iterator above");
                if let NativeIteratorState::ArrayLike { idx: cursor, .. } =
                    &mut *it.state().borrow_mut()
                {
                    *cursor += 1;
                }
            }
            return Ok((value, false));
        }

        let is_js_iterator = {
            let borrowed = iter_obj.borrow();
            let Some(it) = borrowed.as_native_iterator() else {
                return Err(RuntimeError::TypeError(
                    "IteratorNext on non-iterator".to_string(),
                ));
            };
            matches!(&*it.state().borrow(), NativeIteratorState::Js { .. })
        };

        if is_js_iterator {
            // Slow path: `it.next()`, then read { value, done }. Mark the
            // caller frame: an abrupt IteratorStep does not run IteratorClose.
            let iterator = {
                let borrowed = iter_obj.borrow();
                let it = borrowed.as_native_iterator()
                    .unwrap();
                match &*it.state().borrow() {
                    NativeIteratorState::Js { iterator } => iterator.clone(),
                    _ => unreachable!(),
                }
            };
            // 暂时摘下当前解构迭代器：IteratorStep 自身抛错不进入
            // IteratorClose，只有成功返回才恢复登记，供后续骤然完成关闭。
            let pending = self
                .state
                .frames
                .last_mut()
                .and_then(|frame| frame.dstr_iterators.pop());
            let outcome = self.iterator_next_js(iterator, send, module);
            if outcome.is_ok() {
                if let Some(iter) = pending {
                    if let Some(frame) = self.state.frames.last_mut() {
                        frame.dstr_iterators.push(iter);
                    }
                }
            }
            outcome
        } else {
            let mut borrowed = iter_obj.borrow_mut();
            let it = borrowed.as_native_iterator_mut()
                .unwrap();
            match native_next(&mut self.heap, &mut *it.state().borrow_mut()) {
                Some(item) => Ok((item, false)),
                None => Ok((Value::Undefined, true)),
            }
        }
    }

    /// JS iterator slow path, factored out so `iterator_next` can mark the
    /// caller frame for the duration of `next()` and always clear the mark.
    fn iterator_next_js(
        &mut self,
        iterator: Value,
        send: Option<Value>,
        module: &Module,
    ) -> Result<(Value, bool), RuntimeError> {
        let next = self.get_member(
            &iterator,
            &PropertyKey::well_known("next").expect("well-known name"),
            module,
        )?;
        let args = match &send {
            Some(v) => vec![v.clone()],
            None => Vec::new(),
        };
        let result = self.invoke(&next, iterator, &args, module)?;
        let done = match self.get_member(
            &result,
            &PropertyKey::well_known("done").expect("well-known name"),
            module,
        )? {
            Value::Undefined => false,
            v => v.to_boolean(),
        };
        // The completion value is part of the result even when `done` is true:
        // `yield*` returns it and `IteratorResult` exposes it.
        let item = self.get_member(
            &result,
            &PropertyKey::well_known("value").expect("well-known name"),
            module,
        )?;
        Ok((item, done))
    }

    /// `IteratorNext` for `yield*` (ES 14.4.14): keep the raw result object.
    ///
    /// `iterator_next` normalizes a JS iterator's result into `(value, done)`;
    /// that is right for `for-of` but wrong here — `yield*` must report the
    /// object itself and must not read `value` until the `done` branch.
    fn delegate_next(
        &mut self,
        iter_val: Value,
        sent: Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::iterator::NativeIteratorState;
        let Value::Object(iter_obj) = iter_val else {
            return Err(RuntimeError::TypeError(
                "IteratorNext on non-iterator".to_string(),
            ));
        };
        let is_js_iterator = {
            let borrowed = iter_obj.borrow();
            let Some(it) = borrowed.as_native_iterator() else {
                return Err(RuntimeError::TypeError(
                    "IteratorNext on non-iterator".to_string(),
                ));
            };
            matches!(&*it.state().borrow(), NativeIteratorState::Js { .. })
        };

        if is_js_iterator {
            let iterator = {
                let borrowed = iter_obj.borrow();
                let it = borrowed.as_native_iterator().unwrap();
                match &*it.state().borrow() {
                    NativeIteratorState::Js { iterator } => iterator.clone(),
                    _ => unreachable!(),
                }
            };
            let next = self.get_member(
                &iterator,
                &PropertyKey::well_known("next").expect("well-known name"),
                module,
            )?;
            if !next.is_callable() {
                return Err(RuntimeError::TypeError(
                    "iterator.next is not callable".to_string(),
                ));
            }
            let result = self.invoke(&next, iterator, &[sent], module)?;
            if !result.is_object() {
                return Err(RuntimeError::TypeError(
                    "iterator.next() returned a non-object value".to_string(),
                ));
            }
            Ok(result)
        } else {
            let (value, done) = self.iterator_next(iter_val, Some(sent), module)?;
            Ok(Self::iterator_result(&mut self.heap, value, done))
        }
    }

    /// Pass a `return` completion through every delegate opened by `yield*`
    /// (ES 14.4.14 step 5.c), innermost first.
    fn return_through_delegates(
        &mut self,
        delegates: &[Value],
        mut value: Value,
        module: &Module,
    ) -> Result<DelegateReturnOutcome, RuntimeError> {
        for wrapped in delegates.iter().rev() {
            let iter = self.delegate_js_iterator(wrapped).unwrap_or_else(|| wrapped.clone());
            let return_method = self.get_member(
                &iter,
                &PropertyKey::well_known("return").expect("well-known name"),
                module,
            )?;
            if return_method.is_undefined() || return_method.is_null() {
                continue;
            }
            if !return_method.is_callable() {
                return Err(RuntimeError::TypeError(
                    "iterator.return is not a function".to_string(),
                ));
            }
            let result = self.invoke(&return_method, iter, &[value], module)?;
            if !result.is_object() {
                return Err(RuntimeError::TypeError(
                    "iterator.return() returned a non-object value".to_string(),
                ));
            }
            let done = self
                .get_member(
                    &result,
                    &PropertyKey::well_known("done").expect("well-known name"),
                    module,
                )?
                .to_boolean();
            if !done {
                // step 5.c.viii: `GeneratorYield(innerReturnResult)` — no
                // `value` read while the delegation is still ongoing.
                return Ok(DelegateReturnOutcome::Park(result));
            }
            value = self.get_member(
                &result,
                &PropertyKey::well_known("value").expect("well-known name"),
                module,
            )?;
        }
        Ok(DelegateReturnOutcome::Complete(value))
    }

    /// `IteratorClose` (ES6 §7.4.6): give the iterator a chance to clean up.
    ///
    /// Only meaningful on the slow path (calls `iterator.return()`); native
    /// iterators are stateless no-ops. Errors from `return()` are swallowed,
    /// as the spec requires for abrupt completions that already have a reason.
    /// `value` is the completion value `yield*` forwards to the iterator's
    /// `return` method (ES 14.4.14 step 5.c.iv); a plain `IteratorClose` passes
    /// none (ES 7.4.6).
    fn iterator_close(
        &mut self,
        iter_val: Value,
        value: Option<&Value>,
        over_abrupt: bool,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        use crate::vm::iterator::NativeIteratorState;

        let Value::Object(iter_obj) = &iter_val else {
            return Ok(());
        };
        let iterator = {
            let borrowed = iter_obj.borrow();
            let Some(it) = borrowed.as_native_iterator() else {
                return Ok(());
            };
            match &*it.state().borrow() {
                NativeIteratorState::Js { iterator } => Some(iterator.clone()),
                _ => None,
            }
        };
        let Some(iterator) = iterator else {
            return Ok(());
        };
        // B2: GetMethod(iterator, "return") — getter 抛错必须传播，不能再
        // `unwrap_or(Undefined)` 静默吞掉（审查 §3.2）。over_abrupt 表示外层
        // 完成值已经是 Throw，此时任何新异常都不能替换原错误。
        let return_fn = match self.get_member(
            &iterator,
            &PropertyKey::well_known("return").expect("well-known name"),
            module,
        ) {
            Ok(value) => value,
            Err(err) if over_abrupt => return Ok(()),
            Err(err) => return Err(err),
        };
        // ES 7.4.6 step 4.a: `undefined` 和 `null` 都表示没有 return 方法。
        if !return_fn.is_undefined() && !return_fn.is_null() {
            // ES 7.4.6 step 4.b: a `return` that is neither `undefined`/`null`
            // nor callable is a TypeError.
            if !return_fn.is_callable() {
                // 外层完成值已是 Throw 时，GetMethod 自身的 TypeError 也不能
                // 替换原错误（ES 7.4.6 step 5.c）—— 与下面 `return()` 抛错的
                // 处理保持一致。
                if over_abrupt {
                    return Ok(());
                }
                return Err(RuntimeError::TypeError(
                    "iterator.return is not a function".to_string(),
                ));
            }
            let args = match value {
                Some(v) => vec![v.clone()],
                None => Vec::new(),
            };
            // ES 7.4.6 step 7: when the completion being closed over is a
            // *throw*, that completion wins — whatever `return()` raises or
            // returns (a number, `null`, …) is not observable. Checking the
            // result first turned a genuine `Test262Error` into a TypeError.
            if over_abrupt {
                let _ = self.invoke(&return_fn, iterator, &args, module);
                return Ok(());
            }
            // ES 7.4.6: only a *throw* completion swallows what `return()`
            // does (step 7, the `over_abrupt` branch above). For a normal
            // completion an exception out of `return()` **propagates** (step 8),
            // so it must not be discarded here.
            let result = self.invoke(&return_fn, iterator, &args, module)?;
            // Step 9: and a normal result that is not an object is a TypeError
            // of its own. Without this an iterator whose `return` answers `null`
            // closed silently (`*-close-null` families).
            if !result.is_object() {
                return Err(RuntimeError::TypeError(
                    "iterator.return() returned a non-object value".to_string(),
                ));
            }
        }
        Ok(())
    }

    /// 数组解构打开一个迭代器；正常路径由 `dstr_iter_close` 撤销，骤然完成
    /// 时由下面两个 helper 以 over_abrupt 关闭。
    fn dstr_iter_open(&mut self, iter: Value) -> Result<(), RuntimeError> {
        let Some(frame) = self.state.frames.last_mut() else {
            return Err(RuntimeError::InternalError(
                "array destructuring iterator opened without a frame".to_string(),
            ));
        };
        frame.dstr_iterators.push(iter);
        Ok(())
    }

    fn dstr_iter_close(&mut self) -> Result<(), RuntimeError> {
        let Some(frame) = self.state.frames.last_mut() else {
            return Ok(());
        };
        frame.dstr_iterators.pop();
        Ok(())
    }

    fn close_dstr_iterators_in(
        &mut self,
        iterators: &mut Vec<Value>,
        over_abrupt: bool,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        let pending = std::mem::take(iterators);
        for iter in pending.into_iter().rev() {
            self.iterator_close(iter, None, over_abrupt, module)?;
        }
        Ok(())
    }

    fn close_current_dstr_iterators(
        &mut self,
        over_abrupt: bool,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        let mut pending = match self.state.frames.last_mut() {
            Some(frame) => std::mem::take(&mut frame.dstr_iterators),
            None => return Ok(()),
        };
        self.close_dstr_iterators_in(&mut pending, over_abrupt, module)
    }

    /// `[[Construct]]` variant of `invoke`: same frame mechanics, but the
    /// `this` binding is the freshly created object and the frame is flagged
    /// so `Ret` applies the construct return semantics.
    fn invoke_construct(
        &mut self,
        callee: &Value,
        new_obj: Value,
        args: &[Value],
        new_target_override: Option<&Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // 与 `invoke_with_new_target` 对称：构造实参（如 Promise capability 的
        // executor）跨本函数内部的字节码安全点，必须作为宿主侧根存活（§3.6）。
        let mut roots = self.roots();
        roots.push(callee);
        roots.push(&new_obj);
        for arg in args {
            roots.push(arg);
        }
        if let Some(nt) = new_target_override {
            roots.push(nt);
        }
        if crate::vm::convert::is_native_function(callee) {
            return self.native_construct_from_value(callee, args, new_target_override, module);
        }

        let (func_id, captured_vars) = match callee {
            Value::Object(obj_ref) => {
                let borrowed = obj_ref.borrow();
                match borrowed.as_function()
                {
                    Some(func_obj) => (func_obj.func_id, func_obj.captured_vars.clone()),
                    None => {
                        return Err(RuntimeError::TypeError("not a constructor".to_string()));
                    }
                }
            }
            _ => return Err(RuntimeError::TypeError("not a constructor".to_string())),
        };

        // `new.target` of a `[[Construct]]` frame is the constructor itself —
        // unless `Reflect.construct(F, args, newTarget)` said otherwise.
        let new_target_value = match new_target_override {
            Some(overridden) => overridden.clone(),
            None => match callee {
                    other => other.clone(),
            },
        };
        // 帧驱动只有一份实现（P1）：这里只负责算出"这是个构造帧"。
        self.drive_bytecode_frame(
            func_id,
            callee,
            args,
            &captured_vars,
            FrameMode::Construct {
                new_obj,
                new_target: new_target_value,
            },
            module,
        )
    }

    /// ES 7.3.20 `IsConstructor`: whether `value` can be used with `new` — and,
    /// which is the same question, whether it is a legal `new.target`
    /// (`Reflect.construct(function(){}, [], f)` is how the harness asks it).
    fn is_constructor(&self, value: &Value, module: &Module) -> bool {
        match value {
            Value::Object(obj_ref) => {
                let kind = obj_ref.borrow().kind();
                match kind {
                    ObjectKind::Proxy => {
                        // A proxy is a constructor exactly when its target is.
                        let target = self
                            .proxy_parts(value, "construct")
                            .map(|(target, _)| target)
                            .ok();
                        matches!(target, Some(target) if self.is_constructor(&target, module))
                    }
                    // 内建函数只有构造器有 `[[Construct]]`（`NativeFunctionObject`
                    // 的 `constructible` 标志，由构造器注册点设置）。以前靠名字
                    // 猜（"含 `.` 的是方法"），`Function.prototype.apply` 这种
                    // 不带点的内建方法因此被误判成构造器。
                    //
                    // bound function 例外：它的构造性跟 target 走
                    // （`Reflect.construct(f, [], f.bind(null))` 是合法的）。
                    ObjectKind::NativeFunction => {
                        let name = {
                            let borrowed = obj_ref.borrow();
                            match borrowed.as_native_function() {
                                Some(f) => f.name.clone(),
                                None => return false,
                            }
                        };
                        if let Some(id) = name
                            .strip_prefix(BOUND_PREFIX)
                            .and_then(|rest| rest.parse::<u32>().ok())
                        {
                            return match self.bound_functions.get(&id) {
                                Some(bound) => {
                                    let target = bound.target.clone();
                                    self.is_constructor(&target, module)
                                }
                                None => false,
                            };
                        }
                        obj_ref
                            .borrow()
                            .as_native_function()
                            .is_some_and(|f| f.is_constructible())
                    }
                    // 箭头函数没有 `[[Construct]]`；普通函数有。
                    ObjectKind::Function => obj_ref
                        .borrow()
                        .as_function()
                        .is_some_and(|f| f.captured_this.is_none()),
                    _ => false,
                }
            }
            // Generators and `async` functions are callable but not new-able.
            _ => false,
        }
    }

    /// `[[Construct]]` (ES6 7.3.19): create the instance, run the constructor
    /// with `this` bound to it, and apply the construct return semantics.
    fn construct(
        &mut self,
        constructor_val: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        self.construct_with_new_target(constructor_val, args, None, module)
    }

    /// [`Self::construct`] with an explicit `new.target`
    /// (`Reflect.construct(F, args, newTarget)`, ES 28.1.2): the instance's
    /// prototype and the callee's `new.target` both come from `new_target`
    /// instead of from the constructor being run.
    fn construct_with_new_target(
        &mut self,
        constructor_val: &Value,
        args: &[Value],
        new_target: Option<&Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // A proxy's `construct` trap decides the whole construction; with no
        // trap the target is constructed (ES 10.5.13).
        if Self::is_proxy(constructor_val) {
            // `new P(...)` has the proxy itself as `new.target`.
            let nt = new_target.unwrap_or(constructor_val);
            return match self.proxy_construct_trap(constructor_val, args, nt, module)? {
                Some(result) => Ok(result),
                None => {
                    let (target, _handler) = self.proxy_parts(constructor_val, "construct")?;
                    self.construct_with_new_target(&target, args, new_target, module)
                }
            };
        }
        // Built-in constructors (Object, Array, Error, `f.bind(…)`, …) share
        // their `[[Construct]]` with the `New` opcode.
        if crate::vm::convert::is_native_function(constructor_val) {
            return self.native_construct_from_value(constructor_val, args, new_target, module);
        }

        // Bytecode constructor: resolve the prototype from the (boxed)
        // constructor's `prototype` property, create the instance, and run the
        // constructor body via the [[Construct]] frame flag.
        let boxed_ctor = match constructor_val {
            other => other.clone(),
        };
        if let Value::Object(obj_ref) = &boxed_ctor {
            let is_method = obj_ref
                .borrow()
                .as_function()
                .and_then(|func| self.code(func.func_id))
                .is_some_and(|block| block.flags.method);
            if is_method {
                return Err(RuntimeError::TypeError(
                    "Method cannot be invoked as a constructor".to_string(),
                ));
            }
            let is_generator = obj_ref
                .borrow()
                .as_function()
                .and_then(|func| self.code(func.func_id))
                .is_some_and(|block| block.flags.generator);
            if is_generator {
                return Err(RuntimeError::TypeError(
                    "Generator function is not a constructor".to_string(),
                ));
            }
        }
        // ES 9.1.14 `GetPrototypeFromConstructor`: with a `new.target`, its
        // `prototype` is what the instance inherits from.
        let from = new_target.unwrap_or(&boxed_ctor);
        let prototype = match from {
            Value::Object(obj_ref) => obj_ref
                .borrow()
                .property_get(&PropertyKey::well_known("prototype").expect("well-known name"))
                .map(|d| d.value),
            _ => {
                return Err(RuntimeError::TypeError("not a constructor".to_string()));
            }
        };

        let mut new_obj = crate::vm::object::OrdinaryObject::new();
        if let Some(Value::Object(proto_obj)) = &prototype {
            new_obj.set_prototype(Some(*proto_obj));
        } else {
            new_obj.set_prototype(Some(self.builtin_proto("Object")));
        }
        let new_obj_val = Value::Object(self.heap.alloc(Object::Ordinary(new_obj)));
        // 宿主侧入根：`new_obj_val` 跨下面 `invoke_construct` 跑构造函数体（JS）
        // 存活，而构造函数体（尤其用户定义的 @@species 构造器）会到达 GC 安全点。
        // 收集器看不见机器栈，不登记 ⇒ 新实例被回收再分配 ⇒ 返回的是一个占位对象
        // （实测：`array_species::species_target_receives_the_elements` 在 GC stress
        // 下 map/filter 结果变成空对象）。
        let _root_new = self.root(&new_obj_val);

        self.invoke_construct(&boxed_ctor, new_obj_val, args, new_target, module)
    }

    /// `[[Construct]]` for a built-in constructor (`new Array(…)`,
    /// `new Error(…)`, `new (f.bind(…))(…)`, …).
    ///
    /// Creates the `this` object from `C.prototype`, calls the native
    /// implementation, and maps the result through
    /// [`Self::finish_native_construct`].
    /// 从函数对象自带的 spec 取构造身份；名字不再参与选择。
    fn native_construct_from_value(
        &mut self,
        constructor_val: &Value,
        args: &[Value],
        new_target: Option<&Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::native::NativeConstruct;
        let construct = match constructor_val {
            Value::Object(obj_ref) => obj_ref
                .borrow()
                .as_native_function()
                .map(|nf| nf.spec().construct),
            _ => None,
        };
        match construct {
            Some(construct) if !matches!(construct, NativeConstruct::None) => {
                self.native_construct(construct, constructor_val, args, new_target, module)
            }
            _ => Err(RuntimeError::TypeError("not a constructor".to_string())),
        }
    }

    fn native_construct(
        &mut self,
        construct: crate::vm::native::NativeConstruct,
        constructor_val: &Value,
        args: &[Value],
        new_target: Option<&Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        use crate::vm::native::NativeConstruct;
        // A bound function constructs its target with the bound arguments
        // prepended (ES 9.4.1.2).
        if let NativeConstruct::Bound(id) = construct {
            let Some((target, _this_arg, mut all)) = self
                .bound_functions
                .get(&id)
                .map(|b| (b.target.clone(), b.this_arg.clone(), b.bound_args.clone()))
            else {
                return Err(RuntimeError::InternalError(
                    "bound function is no longer available".to_string(),
                ));
            };
            all.extend(args.iter().cloned());
            return self.construct(&target, &all, module);
        }
        // ES 9.1.13：内建函数只有构造器才有 `[[Construct]]`。
        // `new Math.max()` / `new (function(){}).call()` 都是 TypeError ——
        // 以前这里对所有 native 一视同仁地放行，于是每个内建目录里的
        // `not-a-constructor.js` 全失败。Symbol 有 [[Construct]]，由下面的
        // `NativeConstruct::Symbol` 分支直接抛错。bound function 走上面的分支，
        // 它的可构造性由 target 决定。
        if let Value::Object(obj_ref) = constructor_val {
            if let Object::NativeFunction(nf) = &*obj_ref.borrow() {
                if !nf.is_constructible() {
                    return Err(RuntimeError::TypeError(format!(
                        "{construct:?} is not a constructor"
                    )));
                }
            }
        }
        // ES 19.4.1.1：Symbol 的 [[Construct]] 不做任何分配，直接 throw。
        // 保留独立的 construct 身份而不是 `None`，是为了让 IsConstructor(Symbol)
        // 为真（同时 `new Symbol()` 仍抛 TypeError）。
        if matches!(construct, NativeConstruct::Symbol) {
            return Err(RuntimeError::TypeError(
                "Symbol is not a constructor".to_string(),
            ));
        }
        // `new Map(iterable)` / `new Set(iterable)`: the argument is consumed
        // through the iteration protocol, which only the VM can drive.
        if matches!(construct, NativeConstruct::Map) {
            return self.map_construct(constructor_val, args, new_target, module);
        }
        if matches!(construct, NativeConstruct::Set) {
            return self.set_construct(constructor_val, args, new_target, module);
        }
        if matches!(construct, NativeConstruct::WeakMap) {
            return self.weakmap_construct(constructor_val, args, new_target, module);
        }
        if matches!(construct, NativeConstruct::WeakSet) {
            return self.weakset_construct(constructor_val, args, new_target, module);
        }
        // `ArrayBuffer` and the TypedArray views: `new Uint8Array(buf)` is a
        // *view* over an existing buffer and `new Uint8Array(4)` one over a fresh
        // one, and the prototype comes from `newTarget` — so both need the VM.
        if matches!(construct, NativeConstruct::ArrayBuffer) {
            let proto = self.prototype_from_constructor(constructor_val, new_target);
            return crate::vm::exotic::typedarray::arraybuffer_construct(&mut self.heap, args, proto);
        }
        if matches!(construct, NativeConstruct::DataView) {
            // ES 24.2.2.1 的顺序全部可观察：brand → ToNumber(byteOffset)
            // （用户代码，detached 也先跑）→ ToIndex → detached → TypeError →
            // byteLength 的 ToNumber/ToIndex → 取 newTarget.prototype（用户
            // 代码，可能 detach）→ 再查 detached → 越界 → RangeError。
            let first = args.first().cloned().unwrap_or(Value::Undefined);
            if !crate::vm::exotic::typedarray::is_arraybuffer_receiver(&first) {
                return Err(RuntimeError::TypeError(
                    "DataView requires an ArrayBuffer argument".to_string(),
                ));
            }
            let Value::Object(buffer_obj) = &first else {
                unreachable!("is_arraybuffer_receiver implies Object");
            };
            let offset = self.to_index_vm(args.get(1), module)?;
            let (buffer_len, detached) = {
                let borrowed = buffer_obj.borrow();
                let buffer = borrowed
                    .as_array_buffer()
                    .expect("is_arraybuffer_receiver implies ArrayBuffer");
                (buffer.byte_length(), buffer.is_detached())
            };
            if detached {
                return Err(RuntimeError::TypeError(
                    "DataView cannot view a detached ArrayBuffer".to_string(),
                ));
            }
            let byte_length = match args.get(2) {
                None | Some(Value::Undefined) => None,
                Some(v) => Some(self.to_index_vm(Some(v), module)?),
            };
            // ES 24.2.2.1 步骤 6：offset 越界 → RangeError，**在**取原型之前
            // （`byteOffset-validated-against-initial-buffer-length` 断言
            // 此时 `GetPrototypeFromConstructor` 还没执行）。
            if offset > buffer_len {
                return Err(RuntimeError::RangeError(
                    "DataView byteOffset is outside the bounds of the buffer".to_string(),
                ));
            }
            // 取原型会跑用户代码（`OrdinaryCreateFromConstructor`）：必须走
            // `[[Get]]`（`get_member`），不能用 `property_get` —— 后者只读
            // 自有属性描述符，**不执行 accessor**，
            // `custom-proto-access-detaches-buffer` 的 getter 就这样被跳过了。
            let proto = self.prototype_from_constructor_get(constructor_val, new_target, module)?;
            // ES 24.2.2.1 步骤 8：取 newTarget.prototype 会跑用户代码
            // （`OrdinaryCreateFromConstructor`），它可以把 buffer detach 掉 ——
            // 所以建实例**之前**必须再查一次 detached。
            if buffer_obj
                .borrow()
                .as_array_buffer()
                .is_some_and(|ab| ab.is_detached())
            {
                return Err(RuntimeError::TypeError(
                    "DataView cannot view a detached ArrayBuffer".to_string(),
                ));
            }
            return crate::vm::exotic::typedarray::dataview_build(
                &mut self.heap,
                *buffer_obj,
                buffer_len,
                offset,
                byte_length,
                proto,
            );
        }
        if let NativeConstruct::TypedArray(kind) = construct {
            // ES 23.2.5.1 的步骤序全部可观察，先把"纯分配"之外的部分做完：
            // brand → ToIndex(byteOffset) → buffer detached → ToIndex(length)
            // → 取原型（`[[Get]]`，accessor 会执行）→ 再查 detached → 分配。
            let first = args.first().cloned().unwrap_or(Value::Undefined);
            if crate::vm::exotic::typedarray::is_arraybuffer_receiver(&first) {
                let Value::Object(buffer_obj) = &first else {
                    unreachable!("is_arraybuffer_receiver implies Object");
                };
                // 步骤 10：byteOffset = ToIndex(byteOffset)。
                let byte_offset = self.to_index_vm(args.get(1), module)?;
                // 步骤 11：buffer detached → TypeError。
                let (buffer_len, detached) = {
                    let borrowed = buffer_obj.borrow();
                    let buffer = borrowed
                        .as_array_buffer()
                        .expect("is_arraybuffer_receiver implies ArrayBuffer");
                    (buffer.byte_length(), buffer.is_detached())
                };
                if detached {
                    return Err(RuntimeError::TypeError(
                        "TypedArray cannot view a detached ArrayBuffer".to_string(),
                    ));
                }
                // 步骤 14：length = ToIndex(length)（undefined → 剩余元素数）。
                let length = match args.get(2) {
                    None | Some(Value::Undefined) => None,
                    Some(v) => Some(self.to_index_vm(Some(v), module)?),
                };
                // 步骤 9：取原型会跑用户代码（可能 detach buffer）。
                let proto =
                    self.prototype_from_constructor_get(constructor_val, new_target, module)?;
                if buffer_obj
                    .borrow()
                    .as_array_buffer()
                    .is_some_and(|ab| ab.is_detached())
                {
                    return Err(RuntimeError::TypeError(
                        "TypedArray cannot view a detached ArrayBuffer".to_string(),
                    ));
                }
                return crate::vm::exotic::typedarray::typedarray_view(
                    &mut self.heap,
                    kind,
                    *buffer_obj,
                    buffer_len,
                    byte_offset,
                    length,
                    proto,
                );
            }
            let proto = self.prototype_from_constructor_get(constructor_val, new_target, module)?;
            let size = kind.bytes_per_element();
            // `new TA(length)`：length 是 ToIndex（可重入的 ToNumber），而且
            // 尺寸上限必须在这里拦（`new Uint8Array(2 ** 32)` 会真的去要 4GB）。
            // `new TA()`（无参）→ 长度 0；`new TA(length)` → 长度由 ToIndex 决定。
            if !args.first().is_some_and(|first| matches!(first, Value::Object(_))) {
                let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
                let requested = match args.first() {
                    Some(first) => ops.to_number(first)?,
                    None => 0.0,
                };
                let length = if requested.is_nan() {
                    0
                } else if requested < 0.0 || requested.fract() != 0.0 {
                    return Err(RuntimeError::RangeError(
                        "Invalid typed array length".to_string(),
                    ));
                } else {
                    requested as usize
                };
                // `checked_byte_length` 负责 ToIndex 的上界与"分配不出来"。
                let length =
                    crate::vm::exotic::typedarray::checked_byte_length(requested, size)? / size;
                let _ = length;
                return Ok(crate::vm::exotic::typedarray::typedarray_from_numbers(
                    &mut self.heap,
                    kind,
                    &vec![0.0; length],
                    proto,
                ));
            }
            // `new TA(otherTypedArray)`：逐元素复制（源的元素恒为数字，
            // 没有用户代码可跑，所以内建层的纯读取就够）。
            if let Some(Value::Object(src)) = args.first()
                && src.borrow().is_typed_array()
            {
                let numbers = crate::vm::exotic::typedarray::typedarray_source_elements(src);
                return Ok(crate::vm::exotic::typedarray::typedarray_from_numbers(
                    &mut self.heap,
                    kind,
                    &numbers,
                    proto,
                ));
            }
            // `new TA(items)`（ES 23.2.5.1）：`items` 是**可迭代**对象时走
            // `GetIterator` + 逐次 `next()`，不是只读 `length`/下标 —— 内建层
            // 的 `source_numbers` 只认后者，于是 `new Uint8Array(new Set([…]))`
            // 与 `new Uint8Array(generator)` 一律得到长度 0（一整族 TypedArray
            // 回调用例因此根本没跑回调）。
            //
            // 先把可迭代对象展开成一份临时的密集数组，再交给内建层统一做
            // `ToNumber` + 分配缓冲区（数值转换与类型化写入已经有实现）。
            // 元素已经是转好的数字，直接交给纯构建函数 —— 不再绕回内建层
            // 重读一遍（那条路是给"未经转换的源"准备的，而这里已经是 `f64`）。
            if let Some(items) = args.first() {
                let is_view_or_buffer = match items {
                    Value::Object(obj_ref) => matches!(
                        obj_ref.borrow().kind(),
                        ObjectKind::TypedArray | ObjectKind::ArrayBuffer
                    ),
                    _ => false,
                };
                if !is_view_or_buffer && matches!(items, Value::Object(_)) {
                    let factory = self.get_member(items, &iterator_symbol_key(), module)?;
                    if factory.is_undefined() || factory.is_null() {
                        // ES 23.2.5.1 步骤 5：源对象**没有** @@iterator 时走
                        // array-like 路径（`Get(length)` + 逐元素 Get/ToNumber）。
                        // `null` 也算"没有"（`GetMethod` 的规则：null → undefined）。
                        let numbers =
                            self.typedarray_array_like_numbers(items, module)?;
                        return Ok(crate::vm::exotic::typedarray::typedarray_from_numbers(
                            &mut self.heap,
                            kind,
                            &numbers,
                            proto,
                        ));
                    }
                    if !factory.is_callable() {
                        // ES 23.2.5.1 步骤 6：@@iterator 存在但不可调用 → TypeError。
                        return Err(RuntimeError::TypeError(
                            "TypedArray source @@iterator is not callable".to_string(),
                        ));
                    }
                    {
                        // 普通数组 + 默认 @@iterator：内建层的 array-like 分支
                        // 语义等价（空位 → NaN），省掉一份 10000 元素的临时
                        // Value 清单 —— `copyWithin/coerced-values-*-detached`
                        // 在 8 个构造器上各做一次后会顶到内存护栏。
                        let plain_array = match items {
                            Value::Object(obj_ref) => {
                                let borrowed = obj_ref.borrow();
                                borrowed.kind() == ObjectKind::Array && !borrowed.is_proxy()
                            }
                            _ => false,
                        };
                        let default_factory = self.get_member(
                            &Value::Object(self.builtin_proto("Array")),
                            &iterator_symbol_key(),
                            module,
                        )?;
                        if plain_array && factory.strict_eq(&default_factory) {
                            // 仍是 array-like 路径（规范不要求迭代器协议）：
                            // `Get(length)` → ToLength → 逐元素 `Get` + ToNumber。
                            let numbers = self.typedarray_array_like_numbers(items, module)?;
                            return Ok(crate::vm::exotic::typedarray::typedarray_from_numbers(
                                &mut self.heap,
                                kind,
                                &numbers,
                                proto,
                            ));
                        }
                        let iterator = self.make_iterator_with(items.clone(), factory, module)?;
                        let _root_iterator = self.root(&iterator);
                        // 元素直接以 `f64` 收集：`ToNumber` 在循环里做（可观察），
                        // 结果不再经过 `Value` 中转。
                        let mut numbers: Vec<f64> = Vec::new();
                        // 迭代步会调用用户 `next()`（可能分配 / GC），已收集的值
                        // 必须全程是根。
                        let mut keep = self.roots();
                        loop {
                            let step = match self.iterator_next(iterator.clone(), None, module) {
                                Ok(step) => step,
                                Err(err) => {
                                    let _ = self.iterator_close(
                                        iterator.clone(), None, true, module,
                                    );
                                    return Err(err);
                                }
                            };
                            if step.1 {
                                break;
                            }
                            keep.push(&step.0);
                            // ES 23.2.5.1 步骤 10：每个元素 `ToNumber`（可观察 ——
                            // 元素的 valueOf 会跑用户代码，`throws-setting-obj-*`
                            // 一族钉的就是它）。转换结果直接以 `f64` 存，
                            // 后面不再转回去。
                            let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
                            let number = ops.to_number(&step.0)?;
                            numbers.push(number);
                            if numbers.len() >= (1 << 24) {
                                self.iterator_close(iterator.clone(), None, false, module)?;
                                break;
                            }
                        }
                        return Ok(crate::vm::exotic::typedarray::typedarray_from_numbers(
                            &mut self.heap, kind, &numbers, proto,
                        ));
                    }
                }
            }
            // 到这里只剩"源是对象但既不是 TypedArray / ArrayBuffer，也没有
            // @@iterator" —— 那条路已经在上面的 array-like 分支返回了。
            return Err(RuntimeError::TypeError(
                "TypedArray constructor received an unsupported source".to_string(),
            ));
        }
        // `new Date(...)` builds the object itself: `Date()` without `new`
        // answers a *string*, so `call_native` cannot serve both
        // (ES 21.4.2.1 vs 21.4.3.1).
        if matches!(construct, NativeConstruct::Date) {
            let proto = self.prototype_from_constructor(constructor_val, new_target);
            // ES 21.4.2.1：单个参数先 ToPrimitive(default)（可重入），但单个
            // Date 对象例外——直接复制其 [[DateValue]]，不能退化成日期字符串。
            let converted_args;
            // 两个以上参数时，每个分量都要 `ToNumber`，而它有可观察的副作用
            // （`coercion-order` / `coercion-errors` 两族用例数的就是调用次数
            // 与顺序）—— 转换只能在这里做一次，内建层只看见原语。
            let component_args;
            let args = if args.len() == 1
                && !matches!(&args[0], Value::Object(obj) if obj.borrow().kind() == ObjectKind::Date)
            {
                let primitive = match &args[0] {
                    Value::Object(_) => self.to_primitive(&args[0], "default", module)?,
                    other => other.clone(),
                };
                converted_args = vec![primitive];
                &converted_args[..]
            } else {
                args
            };
            let args = if args.len() >= 2 {
                let mut converted = Vec::with_capacity(args.len());
                for value in args.iter() {
                    let mut ops = crate::vm::runtime_ops::RuntimeOps::new(self, module);
                    converted.push(Value::Number(ops.to_number(value)?));
                }
                component_args = converted;
                &component_args[..]
            } else {
                args
            };
            return crate::vm::exotic::date::date_construct_value(&mut self.heap, args, proto);
        }
        // `new Promise(executor)`: the executor has to be *called* with the two
        // settling functions, which only the VM can do.
        if matches!(construct, NativeConstruct::Promise) {
            let executor = args.first().cloned().unwrap_or(Value::Undefined);
            if !executor.is_callable() {
                return Err(RuntimeError::TypeError(
                    "Promise resolver undefined is not a function".to_string(),
                ));
            }
            // Spec 9.1.14 reads `newTarget.prototype` through [[Get]], so a
            // throwing getter must abort construction.
            let proto = match new_target {
                Some(target) => Some(self.get_member(
                    target,
                    &PropertyKey::well_known("prototype").expect("well-known name"),
                    module,
                )?),
                None => self.prototype_from_constructor(constructor_val, None),
            };
            return self.promise_construct(&executor, proto, module);
        }
        // `new Proxy(target, handler)`: the object is exotic (its operations are
        // the handler's traps), so it is built here rather than by the builtin
        // layer. There is no `prototype` to resolve: a proxy inherits from its
        // target (ES 28.2.2).
        if matches!(construct, NativeConstruct::Proxy) {
            // 函数对象也是对象：
            // object — but `is_object` cannot see that, so it is boxed first.
            let target = args.first().cloned().unwrap_or(Value::Undefined);
            let handler = args.get(1).cloned().unwrap_or(Value::Undefined);
            return Self::proxy_construct(&mut self.heap, target, handler);
        }

        // RegExp construction has observable pattern/flag conversions and a
        // user-observable `newTarget.prototype` lookup.  Keep the whole
        // algorithm in the RegExp protocol instead of borrowing the generic
        // ordinary-constructor path.
        if matches!(construct, NativeConstruct::RegExp) {
            return self.regexp_construct(args, new_target, module);
        }

        // ES 9.1.14 `GetPrototypeFromConstructor`: `newTarget.prototype` when
        // it is an object, otherwise the constructor's own `prototype` — which
        // for a plain `new Error(...)` is the same object anyway.
        let proto = self.prototype_from_constructor(constructor_val, new_target);
        // True when the prototype came from a *different* function than the
        // constructor being run: the instance the built-in just made carries
        // the intrinsic prototype and has to be re-parented.
        let reparent = new_target.is_some_and(|nt| !nt.strict_eq_obj(constructor_val));
        let mut this_obj = crate::vm::object::OrdinaryObject::new();
        match &proto {
            // 刚建的对象，可扩展 ⇒ 设置一定成立；这里只需要副作用。
            Some(Value::Object(p)) => {
                let _ = this_obj.set_prototype(Some(*p));
            }
            _ => {
                let _ = this_obj.set_prototype(Some(self.builtin_proto("Object")));
            }
        }
        let this_val = Value::Object(self.heap.alloc(Object::Ordinary(this_obj)));

        // `new String(x)` / `new Number(x)`：`[[StringData]]` / `[[NumberData]]` 是
        // `ToString(x)` / `ToNumber(x)` 的结果，而对象要走用户的 `valueOf` /
        // `toString` —— 内建层没有 `module`，所以在这里先转。
        // `new String({valueOf(){}, toString: undefined})` 的数据必须是
        // `"undefined"`（`separator-override-valueof` 那条用例就靠它）。
        let converted_args;
        let args: &[Value] = if matches!(construct, NativeConstruct::String | NativeConstruct::Number) && !args.is_empty() {
            let primitive = match &args[0] {
                Value::Object(_) => {
                    let hint = if matches!(construct, NativeConstruct::String) { "string" } else { "number" };
                    self.to_primitive(&args[0], hint, module)?
                }
                other => other.clone(),
            };
            converted_args = vec![primitive];
            &converted_args
        } else {
            args
        };
        let result = match construct {
            NativeConstruct::Object => crate::vm::convert::object_constructor(&mut self.heap, args),
            NativeConstruct::Array => crate::vm::convert::array_constructor(&mut self.heap, args),
            NativeConstruct::Boolean => crate::vm::convert::boolean_constructor(args),
            NativeConstruct::Number => crate::vm::convert::number_constructor(args),
            NativeConstruct::String => crate::vm::convert::string_constructor(args),
            NativeConstruct::Function => crate::vm::convert::function_constructor(&mut self.heap, args),
            NativeConstruct::Error(kind) => {
                crate::vm::convert::error_constructor(&mut self.heap, kind, args)
            }
            _ => Err(RuntimeError::TypeError("not a constructor".to_string())),
        }?;
        let result = self.finish_native_construct(result, &proto, this_val);
        if reparent {
            if let (Value::Object(obj_ref), Some(Value::Object(p))) = (&result, &proto) {
                obj_ref.borrow_mut().set_prototype(Some(*p));
            }
        }
        Ok(result)
    }

    /// Result value of `new C(…)` for a built-in constructor `C`.
    ///
    /// Built-ins either return a fully formed object (Array, Object, Error, …),
    /// a primitive (String/Number/Boolean, which the constructor wraps in an
    /// object), or nothing at all — in which case the `this` object created for
    /// the call is the result.
    fn finish_native_construct(
        &mut self,
        result: Value,
        proto: &Option<Value>,
        this_obj: Value,
    ) -> Value {
        let proto_ref = match proto {
            Some(Value::Object(p)) => Some(*p),
            _ => None,
        };
        match &result {
            Value::Object(obj_ref) => {
                // A result that already has a `[[Prototype]]` was built by the
                // constructor itself (`Error(...)`, `Object(x)` returning `x`);
                // do not rewire it.
                if obj_ref.borrow().get_prototype().is_none() {
                    if let Some(proto) = proto_ref {
                        obj_ref.borrow_mut().set_prototype(Some(proto));
                    }
                }
                result
            }
            // `new String("x")` / `new Number(1)` / `new Boolean(true)`.
            Value::String(_) | Value::Number(_) | Value::Bool(_) => {
                Value::Object(self.heap.alloc(Object::PrimitiveWrapper(
                    crate::vm::object::PrimitiveWrapperObject::new(result, proto_ref),
                )))
            }
            _ => this_obj,
        }
    }

}

/// `finalize` for the JSON serializer (ES 25.5.2.4 step 9 / 25.5.2.5 step 10).
///
/// `inner` is the indent of the members, `stepback` the indent of the opening
/// line — with a gap the closing bracket lines up with the opening one.
fn finalize_json(
    partial: Vec<String>,
    gap: &str,
    inner: &str,
    stepback: &str,
    open: char,
    close: char,
) -> String {
    if partial.is_empty() {
        return format!("{open}{close}");
    }
    if gap.is_empty() {
        return format!("{open}{}{close}", partial.join(","));
    }
    format!(
        "{open}\n{inner}{}\n{stepback}{close}",
        partial.join(&format!(",\n{inner}"))
    )
}

impl Default for VM {
    fn default() -> Self {
        Self::new()
    }
}

/// 一个**新帧的出生值**：全部由开帧点显式给出。
///
/// 为什么是具名字段而不是九个位置参数：镜面互校（`assert_frame_mirror`）在切片 1e
/// 就要退役了 —— 它以前正是靠"帧 vs 平行栈"的交叉校验兜住"搬错行"这类错误。
/// 守卫退场的同时把参数改成**具名**的，是为了让这类错误在代码上就直接看得出来。
///
/// 字段与 `Frame` 一一对应（少 `closure_depth` / `seh_depth` 之外的东西？不 —— 就是
/// `Frame` 的全部字段），`note_frame` 把它整体搬进 `Frame`。
struct FrameBirth {
    /// 帧自己的栈几何；普通开帧取当前 `rbp/rsp`，生成器恢复取快照里的几何。
    geometry: Option<(usize, usize)>,
    /// 跨 finally 传播的完成值（生成器恢复时沿用快照）。
    completion: Option<crate::vm::object::FrameCompletion>,
    pc: usize,
    /// 正在执行的函数 id —— 局部 pc 的坐标，独立于 `func`（后者在 construct
    /// 路径上可能是 new.target，P3 §3.1）。
    func_id: u32,
    func: Value,
    this: Value,
    this_state: u8,
    argc: usize,
    construct: bool,
    new_target: Value,
    closure_depth: usize,
    seh_depth: usize,
}

/// 一个活跃的调用帧。
///
/// **迁移进度**（`deep-arch-log.md` §7.7 / §13 / §14）：`pc` 与
/// `closure_depth` / `seh_depth` 已经是**权威记录**（不再是别处的镜像）；
/// 切片 1e 之后 `argc` / `construct` / `new_target` 也进了帧 ——
/// 那三条平行栈与 `assert_frame_mirror` 随之整套退役。
///
/// **为什么有些字段不能先进镜面**：镜面阶段要求"开帧时写一次、之后只读"，
/// 而这个前提是**实测**出来的，不是设计时假设的：
/// - `this` 被 `super()` 中帧绑定（ES `BindThisValue`，`CallSuperSpread` 里那处写）；
/// - `func` 被 `SavedExecutionState` 独立恢复（§9.3 的潜伏分叉）；
/// - `pc` 每条指令都改，`this_state` 被 `CallSuperSpread` 按帧回填。
/// 最初把 `this` / `func` 放进镜面时，互校在 `class C extends Error` 与
/// `proxy::apply_and_construct_traps` 上立刻报"非帧边界的写入"。
///
/// 所以这些字段走的是**直接搬**（以字节码逐字节不变为证），而不是靠镜面证明等价。
#[derive(Debug, Clone, PartialEq)]
struct Frame {
    /// 指令指针。**`pc` 住在帧里**（不再是 `State` 的字段）。
    ///
    /// **初始值由开帧点显式传入**，只有两种合法来源（见 `note_frame`）：
    /// 被调函数的**入口 pc**，或**哨兵**（"等调用方 `jump` 到真正的重入点"）。
    /// 绝不允许"顺着上一条指令落下来"—— 那样会在新帧里执行调用方的指令
    /// （实测踩过：`deep-arch-log.md` §12）。
    pc: usize,
    /// 正在执行的函数 id（局部 pc 的坐标）。
    func_id: u32,
    /// 本帧的**窗口基址**，也就是本帧出生那一刻的 `rbp`。
    ///
    /// 为什么它是**出生参数**而不是派生值：`rbp` 现在只有一个写入时机（开帧），
    /// 所以帧一压上来它就定了（§43.2 实测 63629 步里"当前 `rbp` == 所在帧基址"
    /// 零例外）。于是"`rbp` 是多少"这件事可以**由帧回答**，不必再靠快照往回搬
    /// —— `drive_bytecode_frame` 那处就是这么省掉的。
    ///
    /// **生成器例外**：帧被挂起再恢复时（`restore_generator_frame`）几何会挪到
    /// 新的栈底，所以**跨挂起边界的快照不能换成派生值**（实测 13 条用例，见 §44.2）。
    base: usize,
    /// 本帧**收帧时要回退到的 `rsp`** —— 也就是本帧出生那一刻的 `rsp`（调用方
    /// 压完实参之后的值）。
    ///
    /// 与 `base` 同理，是**出生参数**：`rsp` 在帧内会随压栈/出栈一路走，所以
    /// "该退回到多少"只有开帧这一刻知道。现在它由帧回答，不必再靠 `PushC`/`PopC`
    ///
    /// **注意与 `base` 的一处不同**：`base` 是"本帧自己的窗口基址"，所以退栈后取
    /// **留下来的那一帧**的 `base`；而这里是"退回到多少"，要取**被弹出的那一帧**
    /// 的 `rsp`（见 `unwind_frames_to`）。
    rsp: usize,
    /// 本帧的 `this` 绑定。
    ///
    /// **会在中帧被写**：`CallSuperSpread` 按 ES 12.3.5.1 `BindThisValue` 把派生构造器的
    /// `this` 换成父构造器产出的对象（实测就是它让 `this` 进不了镜面）。
    this: Value,
    /// 本帧的构造器状态（`THIS_NONE` / `THIS_DERIVED_UNBOUND` / `THIS_DERIVED_BOUND`）。
    ///
    /// 与"这一帧的 `this` 绑定了没有"是同一件事，所以它跟 `this` 一起住在帧里 ——
    /// 以前它与 `this_stack` 平行、还要 `mark_this_uninitialized` 去补齐，谁短谁长要人盯；
    /// 现在它是帧的**出生参数**（`THIS_DERIVED_UNBOUND` 直接给派生构造器）。
    this_state: u8,
    /// 本帧的函数对象。
    ///
    /// **取代了 `State::function_val` + 平行的 `function_stack`**：那两套记账
    /// 与帧身份是分离的，嵌套运行之后可以对不上（§9.3 实测）。现在由帧回答。
    func: Value,
    /// 实参个数（`Opcode::Arguments` / `MakeRest` 与"没传的形参读 undefined"靠它）。
    argc: usize,
    /// 是否 `[[Construct]]` 帧：`Ret` 用它决定"返回值不是对象时改用 `this`"。
    construct: bool,
    /// `new.target`：构造帧是构造器，否则 `undefined`
    /// （箭头帧带着创建时快照下来的那个值）。
    new_target: Value,
    /// 收帧时要回退到的水位（**绝对值**）—— 与 `state.closure_var_stack` /
    /// `state.seh_stack` 的长度对应。切片 1b 之后它们是这两个水位的**唯一**记录
    /// （以前还要在控制栈上再存一份三连）。
    closure_depth: usize,
    seh_depth: usize,
    /// 本帧的寄存器窗口（P3 §3.4）。调用/退帧不再复制或临时保存整组寄存器：
    /// 它们跟着帧走，生成器快照因此天然持有自己的窗口。
    registers: [Value; 19],
    /// 跨 finally 传播的完成值；由帧而非 SEH 记录持有。
    completion: Option<crate::vm::object::FrameCompletion>,
    /// 数组解构已打开、尚未正常关闭的迭代器。骤然完成（return / throw /
    /// getter 抛错）时由 VM 从内到外关闭；正常路径由 `DstrIterClose` 撤销。
    dstr_iterators: Vec<Value>,
}

/// VM execution state
struct State {
    data_stack: Vec<Value>,
    seh_stack: Vec<SehRecord>,
    /// The script's globals — shared with the `globalThis` object (see
    /// `vm::object::GlobalObject`), so both views stay in step.
    globals: Rc<RefCell<HashMap<PropertyKey, PropertyDescriptor>>>,
    /// The `globalThis` object itself, kept here so it survives re-registration
    /// and can be published as a global of the same name.
    global_object: Value,
    /// The script's **declarative record**: `let` / `const` / `class` declared at
    /// script scope. Distinct from `globals` (the global *object*) because those
    /// bindings are not properties: `globalThis.x` stays `undefined` for
    /// `let x`, while a nested function still resolves the name. `None` is an
    /// uninitialized binding — the temporal dead zone.
    ///
    /// Fresh per `run` (`run` replaces the whole `State`), so one test's
    /// declarations cannot leak into the next.
    /// Keyed by the compile-time `BindingId`, never by name (P2 §2.4).
    script_env: HashMap<u32, Option<Value>>,
    /// The microtask queue. The engine has no event loop, so this is drained at
    /// the end of the top-level `run` and inside `await`.
    promise_jobs: std::collections::VecDeque<PromiseJob>,
    /// Promises reachable from the native `resolve` / `reject` functions, keyed
    /// by the id embedded in their names — the engine dispatches natives by
    /// name, so that is how those two closures carry their target.
    promises: HashMap<u64, Gc<Object>>,
    next_promise_id: u64,
    /// In-flight `Promise.all` / `race` / `allSettled` / `any` aggregations,
    /// keyed by the id embedded in the per-element native handler names — the
    /// engine dispatches natives by name, so that is how those handlers carry
    /// their aggregation state.
    aggregations: HashMap<u64, PromiseAggregation>,
    next_aggregation_id: u64,
    /// `NewPromiseCapability` 的临时落点：`new C(executor)` 期间构造器把
    /// `resolve` / `reject` 交回来，这里按 executor 名字里的 id 暂存，构造返回
    /// 后立刻取走。和 `promises` / `aggregations` 同一套"名字携带 id"的做法。
    capabilities: HashMap<u64, PromiseCapability>,
    next_capability_id: u64,
    /// `AlreadyResolved` records for the resolving-function pairs created by
    /// `PromiseResolveThenableJob`; separate from a promise's original pair.
    promise_job_resolutions: HashSet<u64>,
    next_promise_job_resolution_id: u64,
    /// Pending `finally` callbacks, keyed by the id embedded in the handler
    /// names minted by `VM::promise_proto_finally`.
    finally_handlers: HashMap<u64, Value>,
    next_finally_id: u64,
    /// Stack of captured-variable **cells** for active closure scopes.
    ///
    /// Every entry is a shared cell (`Rc<RefCell<..>>`): a closure captures the
    /// *cell*, never a copy of the value, so writes through either side are
    /// visible to the other. A frame's own captured locals get their cells from
    /// `MakeCell` (emitted in the function prologue); the cells it inherited from
    /// enclosing frames are pushed by `open_frame` when the frame opens.
    closure_var_stack: Vec<HashMap<u32, EnvCell>>,
    /// Cells pushed by `ClosureVar` for the `Make*FuncObj` that follows.
    ///
    /// A separate stack from `closure_var_stack` on purpose: capturing must not
    /// *consume* the frame's environment (the old single-stack protocol popped
    /// the frame's own maps when a closure was created, which is how a nested
    /// function declaration lost its enclosing scope).
    pending_captured: Vec<(u32, EnvCell)>,
    /// 每个活跃调用帧一条。切片 1e 之后它是**唯一的**按帧状态 ——
    /// 以前并存的那些平行栈（`ctrl_stack` / `function_stack` / `this_stack` /
    /// `this_state` / `frame_argc` / `construct_stack` / `new_target_stack`）全部退役。
    /// 它暂时只是平行栈的第二种存放；等读点翻完之后，平行栈会被删掉，
    /// 它就变成唯一来源。
    frames: Vec<Frame>,
    rsp: usize,
    rbp: usize,
}

impl State {
    fn new(heap: &mut Heap) -> Self {
        let globals = Rc::new(RefCell::new(HashMap::new()));
        let global_object = Value::Object(heap.alloc(Object::Global(
            crate::vm::object::GlobalObject::new(Rc::clone(&globals)),
        )));
        Self {
            data_stack: Vec::with_capacity(1024),
            seh_stack: Vec::new(),
            globals,
            global_object,
            script_env: HashMap::new(),
            promise_jobs: std::collections::VecDeque::new(),
            promises: HashMap::new(),
            next_promise_id: 0,
            aggregations: HashMap::new(),
            next_aggregation_id: 0,
            capabilities: HashMap::new(),
            next_capability_id: 0,
            promise_job_resolutions: HashSet::new(),
            next_promise_job_resolution_id: 0,
            finally_handlers: HashMap::new(),
            next_finally_id: 0,
            closure_var_stack: Vec::new(),
            pending_captured: Vec::new(),
            frames: Vec::new(),
            rsp: 0,
            rbp: 0,
        }
    }

    /// 压**顶层脚本帧**：与 5 个开帧点**完全同构**（`enter_frame` + 控制栈三项 +
    /// `note_frame`），`pc` 从 0 起。
    ///
    /// 单独抽一个方法而不是让 `run` 内联：单元测试也需要"一个已经有帧的 `State`"，
    /// 而它必须与运行期压的是**同一种**帧 —— 否则测试验的就是别的东西了。
    /// 少了控制栈那三项，`note_frame` 的 `ctrl_base` 会下溢（实测踩到过）；
    /// （切片 1b 之前这里还要在控制栈上凑齐"每帧三项"，那套簿记已退役。）
    /// 现在脚本帧就是普通的一员。
    fn open_script_frame(&mut self) -> Result<(), RuntimeError> {
        self.enter_frame()?;
        let closure_depth = self.closure_var_stack.len();
        let seh_depth = self.seh_stack.len();
        self.note_frame(FrameBirth {
            completion: None,
            geometry: None,
            pc: 0,
            func_id: 0,
            func: Value::Undefined,
            // ES: the top-level `this` of a script is the global object, in
            // strict mode included. It used to be `undefined`, which made
            // `this` at the top level unusable (and `Object.defineProperty(this, …)`
            // a TypeError).
            this: self.global_object.clone(),
            this_state: THIS_NONE,
            argc: 0,
            construct: false,
            new_target: Value::Undefined,
            closure_depth,
            seh_depth,
        });
        self.jump(0);
        Ok(())
    }

    /// 当前帧的指令指针。
    ///
    /// `pc` 住在 `Frame` 里。这条搬动必须与三件事**一起**做（实测过两次，
    /// 见 `deep-arch-log.md` §10 / §11 / §12）：
    /// 1. 嵌套循环改成**边界驱动**（`frames.len() > boundary`）；
    /// 2. 调用点在开帧前自己 `jump_offset(1)`（取代 `Ret` 的 `jump(return_pc)`）；
    /// 3. 新帧的初始 pc **显式传入**（入口 pc 或哨兵），不许默认。
    ///
    /// 没有帧时返回 0：`run` 在跑任何指令之前总会压一个顶层脚本帧，
    /// 所以运行期不该出现空 `frames`；返回 0 只是给"裸 `State`"的单元测试兜底。
    fn pc(&self) -> usize {
        self.frames.last().map_or(0, |frame| frame.pc)
    }

    /// 设置当前帧的 `pc`。没有帧时**只断言**（debug）、不静默丢弃 ——
    /// 静默丢弃会把"控制流走丢了"变成"什么都没发生"。
    fn set_pc(&mut self, value: usize) {
        match self.frames.last_mut() {
            Some(frame) => frame.pc = value,
            None => debug_assert!(false, "set_pc 时没有帧：pc 住在 Frame 里，先压帧"),
        }
    }

    fn jump(&mut self, target: usize) {
        self.set_pc(target);
    }

    fn jump_offset(&mut self, offset: isize) {
        self.set_pc((self.pc() as isize + offset) as usize);
    }

    fn get_register(&self, reg: Register) -> Result<Value, RuntimeError> {
        match reg {
            Register::Rsp | Register::Rbp => {
                // These are not accessible as value registers
                Err(RuntimeError::TypeError(format!(
                    "cannot read register {reg} as value"
                )))
            }
            // 寄存器属于当前帧；裸 `State` 单测（无帧）回到全 Undefined。
            _ => Ok(self
                .frames
                .last()
                .and_then(|f| f.registers.get(reg.as_usize()))
                .cloned()
                .unwrap_or(Value::Undefined)),
        }
    }

    fn set_register(&mut self, reg: Register, value: Value) -> Result<(), RuntimeError> {
        match reg {
            Register::Rsp | Register::Rbp => Err(RuntimeError::TypeError(format!(
                "cannot write register {reg} as value"
            ))),
            _ => {
                let Some(frame) = self.frames.last_mut() else {
                    return Ok(()); // 裸 State 单测：没有帧可写
                };
                frame.registers[reg.as_usize()] = value;
                Ok(())
            }
        }
    }

    fn push(&mut self, value: Value) -> Result<(), RuntimeError> {
        if self.rsp >= STACK_MAX {
            return Err(RuntimeError::RangeError("stack overflow".to_string()));
        }
        if self.rsp >= self.data_stack.len() {
            // Doubling alone is not enough when a frame's prologue (`AddC rsp,
            // stack_size`) jumps `rsp` past the current capacity in one step:
            // cover the requested index as well.
            let grow_to = (self.data_stack.len() * 2)
                .max(self.rsp + 1)
                .max(1024)
                .min(STACK_MAX);
            self.data_stack.resize(grow_to, Value::Undefined);
        }
        self.data_stack[self.rsp] = value;
        self.rsp += 1;
        Ok(())
    }

    fn pop(&mut self) -> Result<Value, RuntimeError> {
        if self.rsp == 0 {
            return Err(RuntimeError::RangeError("stack underflow".to_string()));
        }
        self.rsp -= 1;
        Ok(self.data_stack[self.rsp].clone())
    }

    /// Make sure slot `index` is addressable, growing the (lazy) value stack.
    fn ensure(&mut self, index: usize) -> Result<(), RuntimeError> {
        if index >= STACK_MAX {
            return Err(RuntimeError::RangeError(
                "stack access out of bounds".to_string(),
            ));
        }
        if index >= self.data_stack.len() {
            let grow_to = (self.data_stack.len() * 2).max(index + 1).min(STACK_MAX);
            self.data_stack.resize(grow_to, Value::Undefined);
        }
        Ok(())
    }

    fn get_value_from_stack(&self, offset: isize) -> Result<Value, RuntimeError> {
        let index = self.rbp as isize + offset;
        if index < 0 || index as usize >= STACK_MAX {
            return Err(RuntimeError::RangeError(
                "stack access out of bounds".to_string(),
            ));
        }
        // Negative offsets address the incoming arguments (`arg i` at
        // `[rbp - (i + 1)]`). Slots below that region belong to parameters that
        // were *not* passed; they must read as `undefined` instead of stale
        // values left over from an earlier frame.
        //
        // Only the callee reads those slots, so the current frame's `argc` is the
        // one to consult here. Call sites read their outgoing arguments through
        // `raw_stack_value`, which bypasses this check.
        if offset < 0 {
            let argc = self.frames.last().map(|f| f.argc).unwrap_or(0);
            if (-offset) as usize > argc {
                return Ok(Value::Undefined);
            }
        }
        Ok(self.raw_stack_value(index as usize))
    }

    /// Read a data-stack slot without the "missing argument" rule above.
    fn raw_stack_value(&self, index: usize) -> Value {
        self.data_stack
            .get(index)
            .cloned()
            .unwrap_or(Value::Undefined)
    }

    fn set_value_to_stack(&mut self, offset: isize, value: Value) -> Result<(), RuntimeError> {
        let index = self.rbp as isize + offset;
        if index < 0 || index as usize >= STACK_MAX {
            return Err(RuntimeError::RangeError(
                "stack access out of bounds".to_string(),
            ));
        }
        // Never write below the argument region: those slots belong to the
        // caller's frame and writing them would corrupt it.
        if offset < 0 {
            let argc = self.frames.last().map(|f| f.argc).unwrap_or(0);
            if (-offset) as usize > argc {
                return Ok(());
            }
        }
        self.ensure(index as usize)?;
        self.data_stack[index as usize] = value;
        Ok(())
    }

    /// 开始一帧：只做递归深度的护栏（`this` / `argc` / `new.target` 都是出生参数）。
    fn enter_frame(&mut self) -> Result<(), RuntimeError> {
        // 深度按**调用帧**数算：`frames[0]` 是顶层脚本帧，不算一次调用。
        // 以前读控制栈长度 / 3（每帧三项）—— 那还混着 `PushC`/`PopC` 的条目，
        // 只有"它们最多两项、整数除法恰好不出错"才成立，是个侥幸。
        if self.frames.len().saturating_sub(1) >= MAX_CALL_DEPTH {
            return Err(RuntimeError::RangeError(
                "Maximum call stack size exceeded".to_string(),
            ));
        }
        Ok(())
    }

    /// 把一个新帧记进 `frames`。**它的全部字段都由调用点作为"出生值"给出**
    /// （见 `FrameBirth`）—— 所以调用点不需要先摆好任何平行栈：
    /// 切片 1e 之后那些平行栈（`frame_argc` / `construct_stack` / `new_target_stack`）
    /// 已经不存在了，`frames` 是唯一的按帧状态。
    ///
    /// 唯一的例外是 `base`：它由 `note_frame` 自己从 `self.rbp` 取，而**不是**由
    /// 调用点作为 `FrameBirth` 的字段传进来 —— 因为"帧的窗口基址 = 开帧那一刻的
    /// `rbp`"这条等式正是要成立的东西，让调用点**另外**再写一遍就等于给它一个
    /// 可以互相矛盾的机会（§25 的教训：两份知识必然分叉）。开帧是 `rbp` 唯一的写入
    /// 时机，所以在这里读它就是权威来源。
    fn note_frame(&mut self, birth: FrameBirth) {
        let (base, rsp) = birth.geometry.unwrap_or((self.rbp, self.rsp));
        // 帧安装是 `rbp/rsp` 唯一的写入点：生成器恢复只需交出几何，不直接改写
        // VM 的当前窗口（`restore_generator_frame` 不再单独赋值）。
        self.rbp = base;
        self.rsp = rsp;
        self.frames.push(Frame {
            pc: birth.pc,
            func_id: birth.func_id,
            base,
            rsp,
            func: birth.func,
            this: birth.this,
            this_state: birth.this_state,
            argc: birth.argc,
            construct: birth.construct,
            new_target: birth.new_target,
            closure_depth: birth.closure_depth,
            seh_depth: birth.seh_depth,
            registers: std::array::from_fn(|_| Value::Undefined),
            completion: birth.completion,
            dstr_iterators: Vec::new(),
        });
    }

    /// 当前帧的窗口基址 —— `rbp` 的**派生值**。
    ///
    /// 没有帧时返回 0：与 `pc()` 同一个兜底口径（运行期总有脚本帧，只有裸 `State`
    /// 的单元测试才会撞上）。
    fn frame_base(&self) -> usize {
        self.frames.last().map_or(0, |frame| frame.base)
    }

    /// **M2-1 的互校**：镜面必须与各平行栈此刻的顶部一致。
    ///
    /// 只在 debug 下跑（`step` 每次调用）。它抓的是"开/收帧的两套记账分叉" ——
    /// 而那正是本阶段唯一新引入的风险。
    ///
    /// **一律用 `debug_assert!(a == b, "…")` 而不是 `debug_assert_eq!(a, b)`**：
    /// 后者在失败时会格式化两个 `Value`，而 `Value::Debug` 会递归进对象图
    /// （实测：在 `class C extends Error` 的用例上，真正失配的那次断言被
    /// **栈溢出**掩盖了 —— 失败信息本身把栈打爆，看不到原始原因）。


    /// Resolve `name` in the environment.
    ///
    /// Order: the **closure cells** of the active frames first (innermost
    /// wins — a function-local binding shadows a script-level one of the same
    /// name), then the script's declarative record (the truth for script-scope
    /// `let`/`const`/`class`, and the carrier of their temporal dead zone),
    /// then the global object. Splitting this out matters because `typeof` has
    /// to consult exactly the same chain — a `typeof` that skipped the record
    /// answered `"undefined"` for a name the ordinary read resolves to a
    /// function.
    fn resolve_env(&self, binding: u32, module: &crate::bytecode::Module) -> Result<Option<Value>, RuntimeError> {
        let name = module
            .bindings
            .get(binding as usize)
            .map(String::as_str)
            .unwrap_or("");
        // `globalThis` is answered from the realm's global object rather than
        // from the globals map: publishing it *in* the map would make
        // map → object → map, a cycle that (with no GC) pinned every run's
        // whole `State` — measured as a shard that outgrew its `ulimit`.
        if name == "globalThis" {
            return Ok(Some(self.global_object.clone()));
        }
        if let Some(cell) = self.env_cell(binding) {
            // A cell is only ever created for a *declared* binding, so it is
            // always initialised by the time anything can read it through the
            // environment. `None` would be the dead zone of a `let` that a
            // closure captured before its declaration ran.
            let value = cell.borrow().clone().ok_or_else(|| {
                RuntimeError::ReferenceError(format!(
                    "Cannot access '{name}' before initialization"
                ))
            })?;
            return Ok(Some(value));
        }
        match self.script_env.get(&binding) {
            Some(Some(value)) => return Ok(Some(value.clone())),
            Some(None) => {
                return Err(RuntimeError::ReferenceError(format!(
                    "Cannot access '{name}' before initialization"
                )))
            }
            None => {}
        }
        // 全局对象的回退**不在这里做**：`globals` 现在按 `Atom` 建键，而 `State`
        // 自己不持有堆、没法驻留。调用方（`VM`）有堆，由它来查。
        Ok(None)
    }

    /// The cell `name` resolves to in the **current frame's** environment: its
    /// own captured locals plus everything it captured from enclosing frames.
    ///
    /// The scan stops at the frame's base (`frames.last().closure_depth`): the
    /// entries below it belong to enclosing frames and are visible here only
    /// through the copies `open_frame` pushed into this frame's range.
    pub(crate) fn env_cell(&self, binding: u32) -> Option<EnvCell> {
        let base = self.frames.last().map_or(0, |f| f.closure_depth);
        self.closure_var_stack
            .get(base..)?
            .iter()
            .rev()
            .find_map(|map| map.get(&binding).cloned())
    }

    /// Bind `cell` under `binding` in the current frame's environment.
    pub(crate) fn push_env_cell(&mut self, binding: u32, cell: EnvCell) {
        let mut map = HashMap::new();
        map.insert(binding, cell);
        self.closure_var_stack.push(map);
    }

    /// Retire the innermost `binding` cell in the current frame when a block exits.
    ///
    /// The map itself stays on the stack (even empty): frame `closure_depth`
    /// values are indices into this stack, so removing an entry would shift
    /// every later frame's base.
    pub(crate) fn pop_env_cell(&mut self, binding: u32) {
        let base = self.frames.last().map_or(0, |f| f.closure_depth);
        if let Some(i) = (base..self.closure_var_stack.len())
            .rev()
            .find(|&i| self.closure_var_stack[i].contains_key(&binding))
        {
            self.closure_var_stack[i].remove(&binding);
        }
    }

    /// Attach the global object's `[[Prototype]]` (`Object.prototype`).
    ///
    /// `State` 先于 builtins 安装（全局对象只包住 globals map），所以原型要在
    /// 安装之后挂上；每次 `run` 还要重挂一次，因为 run 会换一份新的 `State`。
    /// 没有它
    /// `globalThis` has no `Object.prototype` methods at all: `hasOwnProperty`,
    /// `toString`, and `Object.getPrototypeOf(globalThis)` all failed.
    pub(crate) fn set_global_prototype(&mut self, proto: Gc<Object>) {
        if let Value::Object(object) = self.global_object {
            object.borrow_mut().set_prototype(Some(proto));
        }
    }
}

/// ES `ToInt32` (ECMAScript 7.1.6): truncate toward zero, then modulo 2**32.
pub fn to_int32(n: f64) -> i32 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    let truncated = n.trunc();
    let rem = truncated % 4_294_967_296.0; // 2**32
    let rem = if rem < 0.0 { rem + 4_294_967_296.0 } else { rem };
    if rem >= 2_147_483_648.0 {
        (rem - 4_294_967_296.0) as i32
    } else {
        rem as i32
    }
}

/// ES `ToUint32` (ECMAScript 7.1.7).
pub fn to_uint32(n: f64) -> u32 {
    to_int32(n) as u32
}

/// Read an operand that must be an immediate, without panicking on malformed
/// bytecode. The interpreter used to call `Operand::as_immd()`, which is a
/// process abort in release (`panic = "abort"`).
pub(crate) fn immd(operand: &Operand, what: &str) -> Result<isize, RuntimeError> {
    operand.try_immd().ok_or_else(|| {
        RuntimeError::InternalError(format!(
            "malformed bytecode: {what} must be an immediate, got {operand:?}"
        ))
    })
}

/// 跳转类操作数（`RelPc` / `AbsPc`）不是 `Operand`，所以先 `try_immd()` 取
/// `Option`，再在这里统一变成 `InternalError` —— 运行期一处都不许 panic。
pub(crate) fn pc_immd(value: Option<isize>, what: &str) -> Result<isize, RuntimeError> {
    value.ok_or_else(|| {
        RuntimeError::InternalError(format!(
            "malformed bytecode: {what} must be an immediate pc operand"
        ))
    })
}

/// Bounds-checked constant-pool access for the interpreter.
pub(crate) fn constant_at<'a>(
    module: &'a Module,
    index: isize,
    what: &str,
) -> Result<&'a Constant, RuntimeError> {
    let index = usize::try_from(index).map_err(|_| {
        RuntimeError::InternalError(format!(
            "malformed bytecode: {what} constant index {index} is negative"
        ))
    })?;
    module.constants.get(index).ok_or_else(|| {
        RuntimeError::InternalError(format!(
            "malformed bytecode: {what} constant index {index} out of range ({} constants)",
            module.constants.len()
        ))
    })
}

/// The shape `GetSetRecord` validates for the `set-methods` operators
/// (ES2024 24.2.3.1): a set-like argument is any object with a numeric `size`,
/// a callable `has` and a callable `keys`.
struct SetRecord {
    object: Value,
    size: usize,
    has: Value,
    keys: Value,
}

/// A fresh `Set` with the given prototype and no entries.
fn set_data_new(heap: &mut Heap, prototype: Option<Gc<Object>>) -> Value {
    let set_obj = crate::vm::object::SetObject::new(prototype);
    Value::Object(heap.alloc(Object::Set(set_obj)))
}

/// Run `f` with the `SetObject` behind `value` (no-op when it is not a Set).
fn with_set_data<R>(value: &Value, f: impl FnOnce(&mut crate::vm::object::SetObject) -> R) -> Option<R> {
    let Value::Object(obj_ref) = value else {
        return None;
    };
    let mut borrowed = obj_ref.borrow_mut();
    borrowed.as_set_mut()
        .map(f)
}

fn set_data_size(value: &Value) -> usize {
    with_set_data(value, |set| set.size()).unwrap_or(0)
}

fn set_data_has(value: &Value, needle: &Value) -> bool {
    with_set_data(value, |set| set.has(needle)).unwrap_or(false)
}

fn set_data_add(value: &Value, entry: Value) {
    with_set_data(value, |set| set.add(entry));
}

fn set_data_delete(value: &Value, needle: &Value) -> bool {
    with_set_data(value, |set| set.delete(needle)).unwrap_or(false)
}

/// Live entries in insertion order.
fn set_data_values(value: &Value) -> Vec<Value> {
    with_set_data(value, |set| {
        let mut out = Vec::new();
        let mut idx = 0;
        while let Some((next, entry)) = set.entry_from(idx) {
            idx = next + 1;
            out.push(entry);
        }
        out
    })
    .unwrap_or_default()
}

/// SEH (Structured Exception Handling) record for try/catch/finally
///
/// `Clone` because a generator's suspended frame carries the records that were
/// live at the `yield`: without them the body's `try`/`finally` would be
/// forgotten the moment it suspends.
#[derive(Clone, Debug)]
struct SehRecord {
    /// catch handler PC (0 if no catch)
    handler_pc: usize,
    /// finally handler PC (0 if no finally)
    finally_pc: usize,
    /// whether we're currently executing finally
    in_finally: bool,
    /// pending exception value when entering finally from throw
    /// whether the catch handler can no longer be dispatched to.
    ///
    /// 三种关闭方式，语义相同（"catch 的机会用掉了"）：`handle_throw` 分派进
    /// catch 之后；受保护体**正常结束**（`EndTry` 标记，含 try 体与 catch 体的
    /// 正常出口）；`return` / `break` / `continue` 延迟穿过本区域
    /// （`Ret` / `DelayedJump` 标记）。最后一种若不标记，finally 体里抛出的
    /// 异常会被错误地送进 catch —— 而那时 try 体早已正常完成。
    catch_closed: bool,
    /// delayed jump target (for break/continue inside try-finally)
    /// delayed return flag (for return inside try-finally)
    /// the return value being carried across a `finally` (for return inside
    /// try-finally).
    ///
    /// **为什么必须单独存**：返回值住在 `Rv` 寄存器里，而 finally 体里的任何
    /// 调用（`console.log`、方法调用……）都会覆写 `Rv`。旧实现假设" finally 跑完
    /// `Rv` 还是返回值"，实测 `try { return x } finally { f() }` 返回
    /// `undefined`。延迟期间把它寄存在记录里，`ResumeExc` 的延迟返回出口恢复。
    /// saved closure var stack depth when return was deferred by finally
    saved_closure_depth: usize,
    ///
    /// **为什么必须单独记**：以前帧的簿记与 `PushC`/`PopC` 的簿记挤在同一条
    /// `ctrl_stack` 上，所以 `unwind_frames_to` 里一次 `truncate(saved_ctrl_depth)`
    /// 顺手把**被回退帧遗留的 `PushC` 项**也清掉了。切片 1b 把两者分开之后，
    /// 这个清理动作就没有人做了 —— 实测后果：外层之后的 `PopC` 会弹到过期值，
    /// `rbp` 被破坏（`[a, f(), b]` 这种"数组字面量里夹一次会抛异常的调用"
    /// 直接报 `ArrayPush on non-object`）。
    ///
    /// ⇒ **一条记录要记两个水位，因为它们现在是两条独立的栈。**
    /// **帧深度**（`frames.len()`）在进入这条 `try` 时的值。
    ///
    /// 嵌套调用里抛出的异常必须先把那些帧收掉再跑处理器：否则处理器的帧身份
    /// 还是抛出者那一帧（`pc` 就在抛出点上），会接着跑错的地方。
    /// 切片 1b 之前这里记的是控制栈深度 —— 那是同一个事实的另一种编码。
    saved_frame_depth: usize,
    /// 区域身份 = 该 try 的 `Try` 指令自身的 pc（**全局坐标**，跨函数唯一）。
    ///
    /// `ResumeExc`（finally 末尾）与 `EndTry` 靠它在 `seh_stack` 上**按身份**
    /// 认领记录，而不是假设"栈顶就是我的"：递归调用下同一条 `try` 会同时存在
    /// 多条记录（每条属于一个栈帧），而正常完成路径上本 finally 的记录**一定**
    /// 还在栈上（`EndTry` 保留它）—— 两条事实合起来，身份才是唯一可靠的判据。
    region: usize,
}

/// Per-frame constructor states, stored in [`Frame::this_state`].
///
/// * `THIS_NONE` — an ordinary frame.
/// * `THIS_DERIVED_UNBOUND` — a derived constructor before `super()`.
/// * `THIS_DERIVED_BOUND` — a derived constructor after `super()`.
const THIS_NONE: u8 = 0;
const THIS_DERIVED_UNBOUND: u8 = 1;
const THIS_DERIVED_BOUND: u8 = 2;

/// Result of passing a `return` completion through the delegates of a
/// suspended `yield*` (ES 14.4.14 step 5.c).
enum DelegateReturnOutcome {
    /// A delegate result with `done:false`: re-yield the raw result object.
    Park(Value),
    /// All delegates finished; the generator body resumes with this value.
    Complete(Value),
}

/// What a run of a generator body ended with.
///
/// `frame` is `Some` when the body suspended again (at a `yield`, possibly one
/// inside a `finally` that a return completion is running).
struct GeneratorRunOutcome {
    yielded: Option<Value>,
    /// True when the yielded value is already a complete iterator result
    /// object (the `yield` inside `yield*`); `finish_generator` must not wrap it.
    yielded_raw: bool,
    frame: Option<crate::vm::object::SuspendedFrame>,
    rv: Value,
}

/// Per-frame execution context saved across a nested (`invoke`-style or
/// generator-resume) execution loop.
#[derive(Debug, Clone)]
struct SavedExecutionState {
    rsp: usize,
    rbp: usize,
    closure: usize,
    seh: usize,
    frame_depth: usize,
    delegate: usize,
    registers: [Value; 19],
}

/// One entry of the microtask queue: a reaction to run and the settlement that
/// triggered it.
#[derive(Debug, Clone)]
pub enum PromiseJob {
    Reaction {
        reaction: crate::vm::object::PromiseReaction,
        argument: Value,
        fulfilled: bool,
    },
    /// `PromiseResolveThenableJob` (ES 27.2.1.9): a foreign thenable was passed
    /// to a resolving function, so its `then` has to be called with functions
    /// that settle the promise this job is adopting (`promise`).
    Thenable {
        promise: Gc<Object>,
        thenable: Value,
        /// The `then` function captured when the job was enqueued.
        then: Value,
    },
}

/// Which of the four `Promise` combinators an aggregation belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateKind {
    All,
    Race,
    AllSettled,
    Any,
}

/// Write an element result into an aggregation's slot list.
///
/// `values` grows with the iterator (see `promise_aggregate`), so the slot is
/// normally already there; the `resize` covers a handler that arrives for a
/// slot which was reserved *after* the element resolved (`C.resolve` returning
/// an already-settled promise still goes through a queued job, but the
/// aggregation may be re-entered from a host callback).
fn set_aggregate_value(values: &mut Vec<Value>, index: usize, value: Value) {
    if index >= values.len() {
        values.resize(index + 1, Value::Undefined);
    }
    values[index] = value;
}

/// State for one in-flight `Promise.all` / `race` / `allSettled` / `any`.
///
/// The per-element handlers are natives whose names carry `id`; when the queue
/// runs them they look the aggregation up here and mutate it. That is the
/// engine's usual way of giving a host function captured state (see
/// `__promise_resolve__`).
#[derive(Debug)]
pub struct PromiseAggregation {
    kind: AggregateKind,
    /// 结果 promise 及其 `[[Resolve]]` / `[[Reject]]`。
    ///
    /// 规范里聚合的收尾调的是那两个**函数**，不是内部 settle —— 于是
    /// `Promise.all.call(FakePromise, …)` 用的是 `FakePromise` 自己交给 executor
    /// 的 reject（test262 正是靠这一点数到 `rejectCallCount === 1`）。
    capability: PromiseCapability,
    /// `remainingElementsCount` — **starts at 1** for the loop itself and gains one
    /// per element, exactly like the spec's Record (ES 27.2.4.1.1 steps 4.f/5).
    ///
    /// The sentinel is what makes the loop *incremental*: with the count starting
    /// at zero, the first element to settle would conclude "everything is done"
    /// while the iterator is still running. It also makes the empty case fall out
    /// naturally (1 → 0), so there is no separate `finish_empty_aggregate` path.
    remaining: usize,
    /// Element results, by index (`all` / `allSettled` values, `any` reasons).
    /// Grows as the iterator produces elements — never pre-sized, because the
    /// element count is not known until the iterator is exhausted.
    values: Vec<Value>,
    /// `[[AlreadyCalled]]` per element resolve function for `all` /
    /// `allSettled` / `any`. `race` deliberately has no such guard: its
    /// capability resolve may be invoked repeatedly (ES 27.2.4.2 vs 27.2.4.1).
    called: Vec<bool>,
    /// `race` / `any` settle on the first match; once true later ones are noise.
    done: bool,
}

/// ES 27.2.1.5 `NewPromiseCapability(C)` 的落地形态。
///
/// `promise` 就是 `new C(executor)` 的结果；`resolve` / `reject` 是**构造器**
/// 交给 executor 的那两个函数 —— 规范在后面所有收尾点调的都是它们
/// （`Promise.all` 的 `[[Resolve]]`、`resolve` / `reject` 静态方法的
/// `[[Resolve]]` / `[[Reject]]`），而不是引擎内部的 settle。伪造构造器
/// （test262 的 `BadPromise`）正是靠这一点被观察到的。
#[derive(Clone, Debug)]
pub struct PromiseCapability {
    pub(crate) promise: Value,
    pub(crate) resolve: Value,
    pub(crate) reject: Value,
}

#[derive(Debug)]
pub enum RuntimeError {
    /// A feature that has not been implemented yet
    NotImplemented(String),
    /// TypeError from the JS specification
    TypeError(String),
    /// ReferenceError from the JS specification
    ReferenceError(String),
    /// RangeError from the JS specification
    RangeError(String),
    /// SyntaxError from the JS specification
    SyntaxError(String),
    /// An internal VM error (should not happen in correct code)
    InternalError(String),
    /// A JS exception thrown by user code (via `throw`)
    Thrown(Value),
}

/// 对象层的 `PropertyError` 是 `RuntimeError` 的**两个变体**：属性操作只会抛
/// `TypeError`，唯一的例外是 `ArraySetLength` 的 `RangeError`（ES 10.4.2.4）。
///
/// 这条 `From` 是唯一的还原点 —— 以前它是一段"把 `"RangeError: "` 前缀剥掉"
/// 的字符串解析（`PROPERTY_ERROR_RANGE_PREFIX`），而在那之前，任何一次
/// `format!` 拼接都会让 `Object.defineProperty([], "length", {value: -1})`
/// 悄悄变成 TypeError。
impl From<crate::vm::property::PropertyError> for RuntimeError {
    fn from(e: crate::vm::property::PropertyError) -> Self {
        use crate::vm::property::PropertyErrorKind;
        match e.kind() {
            PropertyErrorKind::Type => RuntimeError::TypeError(e.into_message()),
            PropertyErrorKind::Range => RuntimeError::RangeError(e.into_message()),
        }
    }
}

/// 反向：把 `RuntimeError` 折进属性通道（`ArraySetLength` 校验用的是
/// `RuntimeError`，而 `property_set` 的错误通道是 `PropertyError`）。
impl From<RuntimeError> for crate::vm::property::PropertyError {
    fn from(e: RuntimeError) -> Self {
        match e {
            RuntimeError::RangeError(msg) => crate::vm::property::PropertyError::range_error(msg),
            // 非 Range 一律按 TypeError 走，且保留 `RuntimeError` 的 Display
            // 形状（"TypeError: …"）—— 这是改动前的行为，消息不变。
            other => crate::vm::property::PropertyError::type_error(other.to_string()),
        }
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RuntimeError::NotImplemented(msg) => write!(f, "NotImplemented: {msg}"),
            RuntimeError::TypeError(msg) => write!(f, "TypeError: {msg}"),
            RuntimeError::ReferenceError(msg) => write!(f, "ReferenceError: {msg}"),
            RuntimeError::RangeError(msg) => write!(f, "RangeError: {msg}"),
            RuntimeError::SyntaxError(msg) => write!(f, "SyntaxError: {msg}"),
            RuntimeError::InternalError(msg) => write!(f, "InternalError: {msg}"),
            RuntimeError::Thrown(val) => {
                // Error-like objects should render as `Name: message`, not
                // `[object Object]`, so failures are diagnosable. `name` /
                // `message` are prototype properties for the standard error
                // types, so the whole chain has to be consulted.
                if let Some(obj_ref) = val.as_object() {
                    let get = |prop: &str| -> Option<String> {
                        // `name` / `message` 都是常用名 ⇒ 静态表命中，不需要堆。
                        let key = PropertyKey::well_known(prop)?;
                        crate::vm::prototype::find_descriptor(obj_ref, &key)
                        .ok()
                        .flatten()
                        .and_then(|(_, d)| match d.value {
                            Value::String(s) => Some(s.to_string()),
                            _ => None,
                        })
                    };
                    let name = get("name").unwrap_or_else(|| "Error".to_string());
                    match get("message") {
                        Some(msg) if !msg.is_empty() => return write!(f, "{name}: {msg}"),
                        _ => return write!(f, "{name}"),
                    }
                }
                write!(f, "{val}")
            }
        }
    }
}

impl std::error::Error for RuntimeError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::{Constant, Instr, Operand, Primitive, Register, RelPc};

    // ──────────────────────── State ────────────────────────

    #[test]
    fn test_state_new() {
        let mut heap = Heap::new();
        let state = State::new(&mut heap);
        assert_eq!(state.rsp, 0);
        assert_eq!(state.rbp, 0);
        assert!(state.seh_stack.is_empty());
        assert!(state.globals.borrow().is_empty());
    }

    #[test]
    fn test_state_push_pop() {
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        state.push(Value::Number(42.0)).unwrap();
        assert_eq!(state.rsp, 1);
        let val = state.pop().unwrap();
        assert_eq!(val, Value::Number(42.0));
        assert_eq!(state.rsp, 0);
    }

    #[test]
    fn test_state_push_pop_multiple() {
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        state.push(Value::Number(1.0)).unwrap();
        state.push(Value::Number(2.0)).unwrap();
        state.push(Value::Number(3.0)).unwrap();
        assert_eq!(state.rsp, 3);
        assert_eq!(state.pop().unwrap(), Value::Number(3.0));
        assert_eq!(state.pop().unwrap(), Value::Number(2.0));
        assert_eq!(state.pop().unwrap(), Value::Number(1.0));
        assert_eq!(state.rsp, 0);
    }

    #[test]
    fn test_state_pop_underflow() {
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        let result = state.pop();
        assert!(matches!(result, Err(RuntimeError::RangeError(_))));
    }

    #[test]
    fn state_trace_roots_pending_captured_cells() {
        // `ClosureVar` parks cells in `pending_captured` until the following
        // `Make*FuncObj` consumes them. The instruction boundary between the two
        // is a GC safe point, so a cell that is not traced here can be swept
        // before it is captured.
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        let obj = heap.alloc(crate::vm::gc::Object::Ordinary(
            crate::vm::object::OrdinaryObject::new(),
        ));
        let cell: EnvCell = Rc::new(RefCell::new(Some(Value::Object(obj))));
        state.pending_captured.push((7, cell));

        let mut roots = crate::vm::gc::Worklist::new();
        crate::vm::gc::Trace::trace(&state, &mut roots);
        assert!(
            roots
                .iter()
                .any(|root| crate::vm::gc::Gc::ptr_eq(root, &obj)),
            "pending_captured must be a GC root"
        );
    }

    #[test]
    fn invoke_boundary_is_popped_when_the_body_fails() {
        // A leaked entry disables collection for the rest of the run and makes
        // `handle_throw` use a stale frame boundary.
        let mut vm = VM::new();
        let result: Result<(), RuntimeError> = vm.with_invoke_boundary(0, |_| {
            Err(RuntimeError::RangeError("setup failed".to_string()))
        });
        assert!(result.is_err());
        assert!(
            vm.invoke_boundaries.is_empty(),
            "invoke boundary leaked: {:?}",
            vm.invoke_boundaries
        );
    }

    #[test]
    fn nested_invoke_boundaries_unwind_in_order() {
        // Drop 守卫支持嵌套：内层弹出后外层仍是栈顶，最后一层不剩。
        let mut vm = VM::new();
        let result: Result<usize, RuntimeError> = vm.with_invoke_boundary(1, |outer| {
            outer.with_invoke_boundary(2, |inner| Ok(inner.invoke_boundary().unwrap_or(0)))
        });
        assert_eq!(result.unwrap(), 2);
        assert!(vm.invoke_boundaries.is_empty());
    }

    #[test]
    fn invoke_boundary_is_popped_when_open_frame_fails() {
        // The innermost `map` callback is opened by `drive_bytecode_frame` at the
        // call-depth limit: `state.push` succeeds, `open_frame` fails. Before the
        // fix that early `?` leaked the boundary and disabled GC for the rest of
        // the run.
        let mut compiler = crate::Compiler::new();
        let module = compiler
            .compile(
                r#"
                function f(n) {
                    if (n === 0) {
                        return [1].map(function () {
                            return [1].map(function () { return 1; });
                        });
                    }
                    return f(n - 1);
                }
                f(510);
                "#,
            )
            .expect("compilation failed");
        let mut vm = VM::new();
        let err = vm.run(&module).expect_err("must hit the call-depth guard");
        assert!(
            matches!(err, RuntimeError::RangeError(_) | RuntimeError::Thrown(_)),
            "expected a stack-overflow error, got {err:?}"
        );
        assert!(
            vm.invoke_boundaries.is_empty(),
            "invoke boundary leaked: {:?}",
            vm.invoke_boundaries
        );
    }

    /// 单元测试用：压一个"顶层脚本帧"。
    ///
    /// `pc` 现在住在 `Frame` 里，所以任何要动 `pc` 的测试都必须先有帧 ——
    /// 这正是本步的意图：**没有帧就没有 pc**，不再有一条"帧外"的 pc 通道。
    fn state_with_script_frame() -> State {
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        // 用**运行期同一个**压帧入口，测试才不会验到另一种帧。
        state.open_script_frame().expect("open_script_frame");
        state
    }

    #[test]
    fn test_state_jump() {
        let mut state = state_with_script_frame();
        state.jump(100);
        assert_eq!(state.pc(), 100);
    }

    #[test]
    fn test_state_jump_offset() {
        let mut state = state_with_script_frame();
        state.jump(10);
        state.jump_offset(5);
        assert_eq!(state.pc(), 15);
        state.jump_offset(-3);
        assert_eq!(state.pc(), 12);
    }

    /// **`pc` 是每帧一个**：给上层帧跳转不会动下层帧的 `pc`。
    ///
    /// 这条钉住的正是"`pc` 进帧"换来的东西 —— 调用方不再需要一个"返回地址寄存器"：
    /// 它自己的下一条本来就在自己那一帧里（`Call` 等调用点在开帧前自己
    /// `jump_offset(1)`，取代了 `Ret` 的 `jump(return_pc)`）。
    #[test]
    fn pc_is_per_frame() {
        let mut state = state_with_script_frame();
        state.jump(7);
        // 压一个"被调帧"：它有自己的 pc，**由开帧点显式给**。
        state.enter_frame().expect("enter_frame");
        state.note_frame(FrameBirth {
            completion: None,
            geometry: None,
            pc: 42,
            func_id: 1,
            func: Value::Undefined,
            this: Value::Undefined,
            this_state: THIS_NONE,
            argc: 1,
            construct: false,
            new_target: Value::Undefined,
            closure_depth: 0,
            seh_depth: 0,
        });
        assert_eq!(state.pc(), 42, "被调帧的出生 pc 就是入口");
        assert_eq!(state.frames[0].pc, 7, "调用方那帧的 pc 必须没被动过");
        state.frames.pop();
        assert_eq!(state.pc(), 7, "收帧之后回到调用方的 pc");
    }

    /// 顶层脚本帧是 `frames[0]`：它由 `run` 在任何指令之前压好，
    /// 于是"最外层"是 `frames.len() == 1`（不再是"控制栈空不空"）。
    ///
    /// 这一条钉住的就是 1a 的全部内容：**脚本也有帧**。
    #[test]
    fn the_script_runs_in_a_frame() {
        let state = state_with_script_frame();
        assert_eq!(state.frames.len(), 1, "脚本帧");
        assert_eq!(
            state.frames.len(),
            1,
            "它自己就把 argc 带着（不再有平行的 frame_argc 栈）"
        );
        // 脚本帧不是"一次调用"：深度按 `frames.len() - 1` 算。
        assert_eq!(state.frames.len().saturating_sub(1), 0);
    }

    #[test]
    fn test_state_register() {
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        state.open_script_frame().expect("open frame");
        state
            .set_register(Register::R0, Value::Number(42.0))
            .unwrap();
        let val = state.get_register(Register::R0).unwrap();
        assert_eq!(val, Value::Number(42.0));
    }

    #[test]
    fn test_state_register_default_undefined() {
        let mut heap = Heap::new();
        let state = State::new(&mut heap);
        let val = state.get_register(Register::R0).unwrap();
        assert_eq!(val, Value::Undefined);
    }

    #[test]
    fn test_state_register_rsp_rbp_not_readable() {
        let mut heap = Heap::new();
        let state = State::new(&mut heap);
        let result = state.get_register(Register::Rsp);
        assert!(matches!(result, Err(RuntimeError::TypeError(_))));
    }

    #[test]
    fn test_state_register_rsp_rbp_not_writable() {
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        let result = state.set_register(Register::Rsp, Value::Number(0.0));
        assert!(matches!(result, Err(RuntimeError::TypeError(_))));
    }

    #[test]
    fn test_state_get_value_from_stack() {
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        state.rbp = 0;
        // The value stack grows lazily, so an untouched slot reads as undefined.
        assert_eq!(state.get_value_from_stack(0).unwrap(), Value::Undefined);
        state.set_value_to_stack(0, Value::Number(42.0)).unwrap();
        let val = state.get_value_from_stack(0).unwrap();
        assert_eq!(val, Value::Number(42.0));
    }

    #[test]
    fn test_state_set_value_to_stack() {
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        state.rbp = 0;
        state.set_value_to_stack(0, Value::Number(42.0)).unwrap();
        assert_eq!(state.data_stack[0], Value::Number(42.0));
    }

    #[test]
    fn test_state_stack_out_of_bounds() {
        let mut heap = Heap::new();
        let state = State::new(&mut heap);
        let result = state.get_value_from_stack(-1);
        assert!(matches!(result, Err(RuntimeError::RangeError(_))));
    }

    #[test]
    fn test_state_global() {
        let mut heap = Heap::new();
        let mut state = State::new(&mut heap);
        let key = PropertyKey::intern(&mut heap, "x");
        assert!(state.globals.borrow().get(&key).is_none());
        state
            .globals
            .borrow_mut()
            .insert(key, PropertyDescriptor::data_descriptor(Value::Number(42.0)));
        assert_eq!(
            state.globals.borrow().get(&key).map(|d| d.value.clone()),
            Some(Value::Number(42.0))
        );
    }

    // ──────────────────────── VM utility methods ────────────────────────

    #[test]
    fn test_vm_from_primitive() {
        assert_eq!(VM::from_primitive(Primitive::Null), Value::Null);
        assert_eq!(VM::from_primitive(Primitive::Undefined), Value::Undefined);
        assert_eq!(
            VM::from_primitive(Primitive::Boolean(true)),
            Value::Bool(true)
        );
        assert_eq!(
            VM::from_primitive(Primitive::Integer(42)),
            Value::Number(42.0)
        );
        assert_eq!(
            VM::from_primitive(Primitive::Float(3.14)),
            Value::Number(3.14)
        );
    }

    #[test]
    fn test_vm_from_constant() {
        let c = Constant::from("hello");
        assert_eq!(VM::from_constant(&c), Value::string("hello"));
    }

    // ──────────────────────── js_abstract_relational ────────────────────────

    #[test]
    fn test_js_abstract_relational_numbers() {
        assert!(VM::js_abstract_relational(&Value::Number(1.0), &Value::Number(2.0)).unwrap());
        assert!(!VM::js_abstract_relational(&Value::Number(2.0), &Value::Number(1.0)).unwrap());
        assert!(!VM::js_abstract_relational(&Value::Number(1.0), &Value::Number(1.0)).unwrap());
    }

    #[test]
    fn test_js_abstract_relational_strings() {
        assert!(VM::js_abstract_relational(&Value::string("a"), &Value::string("b")).unwrap());
        assert!(!VM::js_abstract_relational(&Value::string("b"), &Value::string("a")).unwrap());
        assert!(!VM::js_abstract_relational(&Value::string("a"), &Value::string("a")).unwrap());
    }

    #[test]
    fn test_js_abstract_relational_nan() {
        assert!(
            !VM::js_abstract_relational(&Value::Number(f64::NAN), &Value::Number(1.0)).unwrap()
        );
        assert!(
            !VM::js_abstract_relational(&Value::Number(1.0), &Value::Number(f64::NAN)).unwrap()
        );
    }

    #[test]
    fn test_js_abstract_relational_mixed_types() {
        // "2" < 3 → true (string coerced to number)
        assert!(VM::js_abstract_relational(&Value::string("2"), &Value::Number(3.0)).unwrap());
        // "hello" < 3 → false ("hello" → NaN)
        assert!(!VM::js_abstract_relational(&Value::string("hello"), &Value::Number(3.0)).unwrap());
    }

    // ──────────────────────── js_prop_get ────────────────────────

    #[test]
    fn test_js_prop_get_string_length() {
        let mut heap = Heap::new();
        let s = Value::string("hello");
        assert_eq!(VM::js_prop_get(&mut heap, &s, "length").unwrap(), Value::Number(5.0));
    }

    #[test]
    fn test_js_prop_get_string_unknown() {
        let mut heap = Heap::new();
        let s = Value::string("hello");
        assert_eq!(VM::js_prop_get(&mut heap, &s, "foo").unwrap(), Value::Undefined);
    }

    #[test]
    fn test_js_prop_get_array_length() {
        use crate::vm::object::new_array_object;
        let mut heap = Heap::new();
        let arr_val = {
            let arr = new_array_object(&mut heap);
            if let Value::Object(ref arr_ref) = arr {
                let mut obj = arr_ref.borrow_mut();
                if let Some(a) = obj.as_array_mut() {
                    a.push(Value::Number(1.0));
                    a.push(Value::Number(2.0));
                }
            }
            arr
        };
        assert_eq!(
            VM::js_prop_get(&mut heap, &arr_val, "length").unwrap(),
            Value::Number(2.0)
        );
    }

    #[test]
    fn test_js_prop_get_object() {
        use crate::vm::object::new_ordinary_object;
        use crate::vm::property::PropertyKey;
        let mut heap = Heap::new();
        let obj_val = {
            let obj = new_ordinary_object(&mut heap);
            if let Value::Object(ref obj_ref) = obj {
                let mut ob = obj_ref.borrow_mut();
                let key = PropertyKey::intern(&mut heap, "x");
                ob.property_set(&mut heap, key, Value::Number(42.0))
                    .unwrap();
            }
            obj
        };
        assert_eq!(VM::js_prop_get(&mut heap, &obj_val, "x").unwrap(), Value::Number(42.0));
        assert_eq!(VM::js_prop_get(&mut heap, &obj_val, "y").unwrap(), Value::Undefined);
    }

    #[test]
    fn test_js_prop_get_number() {
        let mut heap = Heap::new();
        let n = Value::Number(42.0);
        assert_eq!(VM::js_prop_get(&mut heap, &n, "toString").unwrap(), Value::Undefined);
    }

    // ──────────────────────── VM::run with simple modules ────────────────────────

    /// Helper to build a minimal module with given instructions
    fn make_module(
        instructions: Vec<Instr>,
        constants: Vec<Constant>,
    ) -> crate::bytecode::Module {
        // 手搭模块：把指令流放进函数 0（局部 pc 下脚本也是普通函数）。
        crate::bytecode::Module::new(
            Some("test".to_string()),
            constants,
            vec![crate::bytecode::FunctionCode {
                instructions,
                name: String::new(),
                arity: 0,
                flags: crate::bytecode::FnFlags::default(),
                exit_pc: None,
                source: String::new(),
                eh_regions: Vec::new(),
            }],
            Vec::new(),
            std::collections::HashSet::new(),
            Vec::new(),
        )
    }

    #[test]
    fn test_vm_run_halt() {
        let module = make_module(vec![Instr::Halt {}], vec![]);
        let mut vm = VM::new();
        let result = vm.run(&module).unwrap();
        assert_eq!(result, Value::Undefined);
    }

    #[test]
    fn test_vm_run_mov_halt() {
        let module = make_module(
            vec![
                Instr::Mov { dst: Operand::Register(Register::Rv), src: Operand::Primitive(Primitive::Boolean(true)) },
                Instr::Halt {},
            ],
            vec![],
        );
        let mut vm = VM::new();
        let result = vm.run(&module).unwrap();
        assert_eq!(result, Value::Bool(true));
    }

    #[test]
    fn test_vm_run_load_const() {
        // Load constant into Rv, halt
        let module = make_module(
            vec![
                Instr::LoadConst { dst: Operand::Register(Register::Rv), index: Operand::Immd(0) },
                Instr::Halt {},
            ],
            vec![Constant::from("hello")],
        );
        let mut vm = VM::new();
        let result = vm.run(&module).unwrap();
        assert_eq!(result, Value::string("hello"));
    }

    /// 坏字节码必须变成可恢复的 `InternalError`：release 是 `panic = "abort"`，
    /// 一条畸形指令会带走整个 test262 分片。0.5 的最后一截：运行期不再有
    /// `as_immd()`，跳转目标与常量索引都走 `immd()` / `constant_at()`。
    #[test]
    fn malformed_bytecode_returns_an_internal_error() {
        let jump = make_module(
            vec![
                Instr::Jump {
                    offset: crate::bytecode::RelPc::new(Operand::Register(Register::R0)),
                },
                Instr::Halt {},
            ],
            vec![],
        );
        let mut vm = VM::new();
        let err = vm.run(&jump).expect_err("非立即数的跳转偏移必须报错");
        assert!(matches!(err, RuntimeError::InternalError(_)), "{err}");

        let const_index = make_module(
            vec![
                Instr::LoadConst {
                    dst: Operand::Register(Register::Rv),
                    index: Operand::Immd(7),
                },
                Instr::Halt {},
            ],
            vec![],
        );
        let err = vm
            .run(&const_index)
            .expect_err("越界常量索引必须报错");
        assert!(matches!(err, RuntimeError::InternalError(_)), "{err}");
    }

    #[test]
    fn test_vm_run_arithmetic() {
        // R0 = 10, R1 = 3, R2 = R0 + R1, Rv = R2, halt
        let module = make_module(
            vec![
                Instr::Mov { dst: Operand::Register(Register::R0), src: Operand::Primitive(Primitive::Float(10.0)) },
                Instr::Mov { dst: Operand::Register(Register::R1), src: Operand::Primitive(Primitive::Float(3.0)) },
                Instr::Addx { dst: Operand::Register(Register::R2), lhs: Operand::Register(Register::R0), rhs: Operand::Register(Register::R1) },
                Instr::Mov { dst: Operand::Register(Register::Rv), src: Operand::Register(Register::R2) },
                Instr::Halt {},
            ],
            vec![],
        );
        let mut vm = VM::new();
        let result = vm.run(&module).unwrap();
        assert_eq!(result, Value::Number(13.0));
    }

    #[test]
    fn test_vm_run_jump() {
        // 0: jump +2 (skip instruction 1)
        // 1: mov rv, false (should be skipped)
        // 2: mov rv, true
        // 3: halt
        let module = make_module(
            vec![
                Instr::Jump { offset: RelPc::immediate(2) },
                Instr::Mov { dst: Operand::Register(Register::Rv), src: Operand::Primitive(Primitive::Boolean(false)) },
                Instr::Mov { dst: Operand::Register(Register::Rv), src: Operand::Primitive(Primitive::Boolean(true)) },
                Instr::Halt {},
            ],
            vec![],
        );
        let mut vm = VM::new();
        let result = vm.run(&module).unwrap();
        assert_eq!(result, Value::Bool(true));
    }

    #[test]
    fn test_vm_run_br_if_true() {
        // 0: br_if true, +2, +1
        // 1: mov rv, false (false branch)
        // 2: mov rv, true  (true branch)
        // 3: halt
        let module = make_module(
            vec![
                Instr::BrIf { condition: Operand::Primitive(Primitive::Boolean(true)), true_target: RelPc::immediate(2), false_target: RelPc::immediate(1) },
                Instr::Mov { dst: Operand::Register(Register::Rv), src: Operand::Primitive(Primitive::Boolean(false)) },
                Instr::Mov { dst: Operand::Register(Register::Rv), src: Operand::Primitive(Primitive::Boolean(true)) },
                Instr::Halt {},
            ],
            vec![],
        );
        let mut vm = VM::new();
        let result = vm.run(&module).unwrap();
        assert_eq!(result, Value::Bool(true));
    }

    #[test]
    fn test_vm_run_br_if_false() {
        // 0: br_if false, +1, +2
        // 1: mov rv, true (true branch)
        // 2: mov rv, false (false branch)
        // 3: halt
        let module = make_module(
            vec![
                Instr::BrIf { condition: Operand::Primitive(Primitive::Boolean(false)), true_target: RelPc::immediate(1), false_target: RelPc::immediate(2) },
                Instr::Mov { dst: Operand::Register(Register::Rv), src: Operand::Primitive(Primitive::Boolean(true)) },
                Instr::Mov { dst: Operand::Register(Register::Rv), src: Operand::Primitive(Primitive::Boolean(false)) },
                Instr::Halt {},
            ],
            vec![],
        );
        let mut vm = VM::new();
        let result = vm.run(&module).unwrap();
        assert_eq!(result, Value::Bool(false));
    }

    // ──────────────────────── RuntimeError ────────────────────────

    #[test]
    fn test_runtime_error_display() {
        assert_eq!(
            format!("{}", RuntimeError::TypeError("test".to_string())),
            "TypeError: test"
        );
        assert_eq!(
            format!("{}", RuntimeError::ReferenceError("x".to_string())),
            "ReferenceError: x"
        );
        assert_eq!(
            format!("{}", RuntimeError::RangeError("overflow".to_string())),
            "RangeError: overflow"
        );
        assert_eq!(
            format!("{}", RuntimeError::InternalError("oops".to_string())),
            "InternalError: oops"
        );
        assert_eq!(
            format!("{}", RuntimeError::NotImplemented("feature".to_string())),
            "NotImplemented: feature"
        );
        assert_eq!(
            format!("{}", RuntimeError::Thrown(Value::Number(42.0))),
            "42"
        );
    }
}
