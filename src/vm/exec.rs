//! 执行循环：`step` 与指令分派。
//!
//! `run_instruction` 在 P0-4 第一步之后只剩一张薄分派表（原来 1740 行的巨型
//! `match`），各语义组的分支体住在下面的 `run_<group>` 里。
//!
//! `step` 自己处理 `Halt` / `Ret`（它们决定还要不要继续跑），其余指令
//! 交给 `run_instruction`。

use std::io::Write;
use std::rc::Rc;
use std::time::Instant;

use crate::bytecode::{Constant, Instr, Module, Opcode, Operand, Register};
use crate::vm::gc::Object;
use crate::vm::object::{JSObject, PromiseState};
use crate::vm::{
    ArrayObject, BOUND_PREFIX, BoundFunction, CallArgs, CalleeKind, Control, FrameBirth,
    FrameMode, GUARD_CHECK_INTERVAL, GuardFired,
    ObjectKind, PropertyKey, RuntimeError, SehRecord, THIS_DERIVED_BOUND,
    THIS_DERIVED_UNBOUND, THIS_NONE, Value, VM, constant_at, finalize_json, immd,
    is_addressable, memory_pressure, pc_immd, to_int32, to_uint32, vm_trace_steps,
};

/// `ResumeExc`（finally 末尾）按区域身份认领到记录之后的四种收尾。
///
/// 与旧的"看栈顶 + 现场拆六个字段"相比，这里先把决策收成一个枚举：
/// 每种出口拿什么、弹不弹记录，一目了然。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinallyOutcome {
    /// 有待重抛的异常（catch 已关闭，或本来就没有 catch）。
    Rethrow,
    /// `break` / `continue` 的延迟跳转目标。
    DelayedJump,
    /// `return` 的延迟返回（落到本函数的尾 `Ret`）。
    DelayedReturn,
    /// 正常完成：finally 只是普通控制流的延续。
    Normal,
}

impl VM {
    /// Execute a single bytecode instruction. Returns `Ok(false)` when execution
    /// should stop (Halt, or the program counter is out of bounds), and `Ok(true)`
    /// to continue. This is factored out so that other methods can run a nested
    /// execution loop (e.g. for re-entrant function calls such as ToPrimitive).
    pub(crate) fn step(&mut self, module: &Module) -> Result<bool, RuntimeError> {
        // ── GC 安全点 ──
        //
        // `alloc()` 内部**绝不**触发收集（INV-4）：那会在调用方栈上的临时 `Gc`
        // 还没入根时就把对象收走。收集只在这里 —— **指令边界** —— 发生，此刻
        // 所有活着的 JS 值都在 VM 的状态里（`data_stack` / `registers` / `frames`…），
        // 由 `Trace for VM` 精确枚举。
        //
        // 两段式借用：先 `&self` 收根，再 `&mut self.heap` 收集。
        //
        // **`invoke_boundaries` 非空 ⇒ 跳过收集**：此刻正有一段由原生内建驱动的
        // 调用在飞行中（`Array.prototype.map` 的回调、Map/Set 构造器的迭代协议、
        // `JSON.parse` 的 reviver…），那些原生把 `Value` 握在 **Rust 局部变量**里，
        // 而收集器看不见机器栈 —— 收一次就会把它们收走（GC stress 实测 6 条失败：
        // "Map constructor: 'set' is not callable"）。
        //
        // 2026-10-18：这个闸门**曾经从代码里丢失**，只剩注释（`should_collect()`
        // 一查就收，没有问 `invoke_boundaries`）。`Scope` / `Roots` 那套宿主侧
        // 入根已经接了约 20 处，但原生回调握在 Rust 局部变量里的值还没有全部
        // 接入 —— 所以闸门不是"过渡措施"，它就是当前的安全契约。后续若要把重入
        // 期间的收集打开，前置工作是把这些局部值接入 `Roots`，而不是先删闸门。
        //
        // 跳过是有界的：`drive_bytecode_frame` / `run_generator_frame` 都在
        // 步数/时钟护栏之内，边界弹出后下一个安全点照常收集。
        if self.invoke_boundaries.is_empty() && self.heap.should_collect() {
            let mut roots = crate::vm::gc::Worklist::new();
            crate::vm::gc::Trace::trace(self, &mut roots);
            self.heap.collect(roots);
        }
        // Cheap geometry guard. The stronger `rbp == frames.last().base` is the
        // goal, but it does not hold on the generator suspension paths yet
        // (`handle_throw` / `restore_execution_state` deliberately restore the
        // pre-suspension snapshot; see `docs/ARCH-REFACTOR-2026-12-05.md` §4.7).
        // This one catches accidental downward rewinds without encoding that
        // known exception.
        #[cfg(debug_assertions)]
        debug_assert!(
            self.state.rbp <= self.state.rsp,
            "frame geometry: rbp {} > rsp {} at pc {}",
            self.state.rbp,
            self.state.rsp,
            self.state.pc()
        );
        // Borrowed, not cloned: `module` and `self` are distinct, so the
        // instruction can be matched in place — no 48-byte copy per step.
        let inst = match module.instructions.get(self.state.pc()) {
            Some(i) => i,
            None => return Ok(false),
        };
        vm_trace_steps(|w| {
            let op = format!("{inst:?}");
            let op = op.split([' ', '{']).next().unwrap_or("?");
            let _ = writeln!(
                w,
                "step={} pc={} op={} rsp={} rbp={} frames={}",
                self.steps,
                self.state.pc(),
                op,
                self.state.rsp,
                self.state.rbp,
                self.state.frames.len(),
            );
        });
        // A spent guard ends the run for good: JS may catch the `RangeError`,
        // but the next instruction fails with it again, so the test cannot
        // crawl back into the loop the guard just stopped.
        if let Some(fired) = self.guard_fired {
            return Err(RuntimeError::RangeError(fired.message(self.timeout)));
        }
        self.steps += 1;
        if let Some(limit) = self.step_limit {
            if self.steps > limit {
                return Err(RuntimeError::RangeError(
                    "execution step limit exceeded (possible infinite loop)".to_string(),
                ));
            }
        }
        if self.steps >= self.next_guard_check {
            self.next_guard_check = self.steps + GUARD_CHECK_INTERVAL;
            // The host's allocator crosses its budget *during* a step, so the
            // check has to live in the interpreter loop: there is nowhere else
            // to notice it before the process is killed.
            if memory_pressure() {
                self.guard_fired = Some(GuardFired::Memory);
            } else if self.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                self.guard_fired = Some(GuardFired::Timeout);
            }
            if let Some(fired) = self.guard_fired {
                return Err(RuntimeError::RangeError(fired.message(self.timeout)));
            }
        }
        // M2-1 互校：镜面与各平行栈必须一致。放在每条指令之前跑（debug 下），
        // 所以任何一处开/收帧的分叉都会在下一条指令上被抓到，而不是等到很久以后。
        match *inst {
            Instr::Halt {} => {
                return Ok(false);
            }
            Instr::Ret {} => {
                // Check if we need to execute any finally blocks before returning.
                //
                // The *innermost* pending one goes first, which is both what the
                // language requires and what the epilogue assumes: `ResumeExc`
                // reads `seh_stack.last()`, so it can only finish the record that
                // is on top. Scanning from the front made a nested
                // `try { try { return x } finally {…} } finally {…}` run the
                // outer `finally` while the inner record was still on top — the
                // epilogue then did nothing, fell into the implicit `Mov rv,
                // undefined`, and the return value was lost.
                //
                // **只扫本帧的记录**（`frame.seh_depth` 以下的不归这个 return 管）：
                // 调用方的 finally 不能替被调用方的 return 跑。漏掉这条界限的实测
                // 症状是 `try { return inner(); } finally {…}` ——  finally 在
                // `inner()` 里就跑了，且返回值丢失。
                let frame_seh_depth = self.state.frames.last().map_or(0, |f| f.seh_depth);
                let mut finally_to_execute = None;
                for (idx, record) in self
                    .state
                    .seh_stack
                    .iter()
                    .enumerate()
                    .skip(frame_seh_depth)
                    .rev()
                {
                    if record.finally_pc != 0 && !record.in_finally {
                        finally_to_execute = Some(idx);
                        break;
                    }
                }

                if let Some(idx) = finally_to_execute {
                    // Mark the record as in_finally and set delayed return flag
                    // 返回值先取出来再寄存：finally 体里的调用会覆写 `Rv`
                    // （见 `SehRecord::delayed_return_value`）。
                    let return_value = self.state.get_register(Register::Rv)?;
                    if let Some(record) = self.state.seh_stack.get_mut(idx) {
                        record.in_finally = true;
                        record.delayed_return = true;
                        // try 体已正常完成（这个 return 就是完成方式）⇒ catch 的
                        // 机会用掉了。finally 体里再抛异常必须向外传播，而不是
                        // 被送进 catch。
                        record.catch_closed = true;
                        record.delayed_return_value = Some(return_value);
                    }
                    let finally_pc = self.state.seh_stack[idx].finally_pc;
                    self.state.jump(finally_pc);
                } else {
                    // No pending finally blocks, proceed with normal return
                    // "已经回到最外层"：只剩顶层脚本那一帧。
                    // 以前问的是"控制栈空不空"，
                    // 而控制栈上还混着 `PushC`/`PopC` 的条目（两条知识混在一条栈上）。
                    if self.state.frames.len() == 1 {
                        // The return value is already in Rv; stop the loop so the
                        // caller can read it.
                        return Ok(false);
                    }
                    // A derived constructor that returns without `super()` —
                    // implicitly or via `return this` — has no `this` to return.
                    // Raised through the SEH machinery: `assert.throws(
                    // ReferenceError, () => new C())` has to see it.
                    if self.state.frames.last().map(|f| f.this_state) == Some(THIS_DERIVED_UNBOUND) {
                        let err = self.this_not_initialized();
                        if let Some(exc) = self.as_js_exception(&err) {
                            self.handle_throw(exc)?;
                            return Ok(true);
                        }
                        return Err(err);
                    }
                    // The frame's own constructor state, captured before the
                    // pops below take it off the stack.
                    let frame_ctor_state = self.state.frames.last().map(|f| f.this_state);
                    // 三个水位现在住在帧里（`Frame{closure_depth, seh_depth}`），
                    // （切片 1b 之前这里要从控制栈弹三项；那套簿记已退役。）
                    let (saved_seh_depth, saved_closure_depth) = {
                        let frame = self.state.frames.last().expect("Ret 时必有帧");
                        (frame.seh_depth, frame.closure_depth)
                    };
                    // The frame's own `this`, needed for [[Construct]] below.
                    // It has to be captured *before* the caller's binding is
                    // restored, otherwise a constructor would return the
                    // caller's `this` instead of the object it just built.
                    let frame_this = self.current_this();
                    // Captured before the [[Construct]] coercion below, which
                    // would replace a primitive return value with `this`.
                    let returned = self.state.get_register(Register::Rv)?;
                    // 调用方的 `this` 与构造器状态随 `frames.pop()` 一起回来 —— 它们在帧里。
                    // If this frame was invoked via `new`, apply [[Construct]] return
                    // semantics: a returned object becomes the result, otherwise the
                    // newly created `this` object is used.
                    // `[[Construct]]` 语义用的 flag 也在帧里（以前要 pop 一条平行栈）。
                    let frame_construct = self.state.frames.last().is_some_and(|f| f.construct);
                    if frame_construct {
                        let rv = self.state.get_register(Register::Rv)?;
                        if !rv.is_object() {
                            self.state.set_register(Register::Rv, frame_this)?;
                        }
                    }
                    // 本帧收掉了；它自己带着所有按帧的值，退帧只有上面这一处。
                    self.unwind_frames_to(
                        self.state.frames.len() - 1,
                        saved_closure_depth,
                        saved_seh_depth,
                    );
                    // ES 9.2.2 step 13c: a derived constructor that returns a
                    // primitive other than `undefined` raises a TypeError. The
                    // frame is fully unwound by now — its own SEH records in
                    // particular are gone — so a `try` inside the constructor
                    // cannot swallow it, while `assert.throws(TypeError, () =>
                    // new C())` in the caller still can. That asymmetry is what
                    // `derived-class-return-override-catch.js` checks.
                    if frame_ctor_state == Some(THIS_DERIVED_BOUND)
                        && !returned.is_undefined()
                        && !returned.is_object()
                    {
                        let err = RuntimeError::TypeError(
                            "derived constructor can only return an Object or undefined"
                                .to_string(),
                        );
                        if let Some(exc) = self.as_js_exception(&err) {
                            self.handle_throw(exc)?;
                            return Ok(true);
                        }
                        return Err(err);
                    }
                    // 不再 jump(return_pc) —— 见 State::pc 的说明。
                }
            }
            _ => {
                if let Err(err) = self.run_instruction(&inst, module) {
                    // Spec-level errors (`TypeError`, `RangeError`, …) and
                    // uncaught JS throws are ordinary exceptions as far as user
                    // code is concerned: `try { … } catch (e)` and
                    // `assert.throws(TypeError, …)` must see them. Route them
                    // through the structured-exception machinery instead of
                    // aborting the whole program.
                    if let Some(exc) = self.as_js_exception(&err) {
                        self.handle_throw(exc)?;
                        return Ok(true);
                    }
                    return Err(err);
                }
            }
        }

        Ok(true)
    }

    /// Turn a VM error into the JS value user code would catch.
    ///
    /// Returns `None` for errors that are *not* part of the language (internal

    /// errors, unimplemented features) — those must abort execution.
    pub(crate) fn as_js_exception(&mut self, err: &RuntimeError) -> Option<Value> {
        match err {
            RuntimeError::TypeError(_)
            | RuntimeError::RangeError(_)
            | RuntimeError::ReferenceError(_)
            | RuntimeError::SyntaxError(_)
            | RuntimeError::Thrown(_) => {
                Some(crate::builtins::runtime_error_to_js_error(&mut self.heap, err, &self.builtins))
            }
            // Not part of the language: let it abort execution.
            _ => None,
        }
    }

    /// ES `ToPrimitive` (https://tc39.es/ecma262/#sec-toprimitive).
    ///
    /// Returns the primitive value of `val`. An object with
    /// `Symbol.toPrimitive` converts through it; otherwise `valueOf()` and
    /// `toString()` are tried in hint order and the first primitive wins.
    /// ES `ToNumeric`（无 BigInt 的简化版）：先 `ToPrimitive(hint number)`，
    /// 再把 Symbol 拒成 TypeError。
    ///
    /// `Value::to_number` 对 Symbol 答 NaN —— 它不知道"这里该抛"。所有 ToNumeric
    /// 的位置（`+ - * / % **`、位运算、一元 `-` / `~`）都要先过这里：
    /// `{valueOf(){return Symbol()}} | 0` 必须是 TypeError 而不是 0。
    fn to_numeric(&mut self, val: &Value, module: &Module) -> Result<f64, RuntimeError> {
        let prim = self.to_primitive(val, "number", module)?;
        if matches!(prim, Value::Symbol(_)) {
            return Err(RuntimeError::TypeError(
                "Cannot convert a Symbol value to a number".to_string(),
            ));
        }
        Ok(prim.to_number())
    }

    pub fn to_primitive(
        &mut self,
        val: &Value,
        hint: &str,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // 裸 `Value::Function(id)` 在 JS 里是对象：先装箱，否则 `"" + fn`
        // 会绕过 Function.prototype.toString，直接得到内建占位串。
        let boxed;
        let val = if matches!(val, Value::Function(_)) {
            boxed = self.as_object_value(val);
            &boxed
        } else {
            val
        };
        if !val.is_object() {
            return Ok(val.clone());
        }

        // ES 20.3.4.2 `Date.prototype[@@toPrimitive]`：hint 是 "default" 时按
        // "string" 走（`date + date` 是字符串拼接，`date == str` 比日期串）。
        // 那个内建方法本体要实现 OrdinaryToPrimitive（调 valueOf/toString），
        // 只有 VM 能做，所以在这里折算 hint —— 可观察结果与规范一致。
        let is_date = matches!(
            val,
            Value::Object(obj_ref) if matches!(&*obj_ref.borrow(), crate::vm::gc::Object::Date(_))
        );
        let hint = if hint == "default" && is_date {
            "string"
        } else {
            hint
        };

        // ES 7.1.1 ToPrimitive step 2 uses **GetMethod(input, @@toPrimitive)**,
        // not a raw `[[Get]]`: `null` / `undefined` mean "absent" and fall
        // through to OrdinaryToPrimitive, while any *other* non-callable value
        // is a TypeError. Treating only `undefined` as absent broke
        // `{ [Symbol.toPrimitive]: null, valueOf() { return 1 } }`.
        let exotic = self.get_member(
            val,
            &crate::builtins::to_primitive_symbol_key(),
            module,
        )?;
        if !exotic.is_undefined() && !exotic.is_null() {
            if !exotic.is_callable() {
                return Err(RuntimeError::TypeError(
                    "Symbol.toPrimitive is not a function".to_string(),
                ));
            }
            let result = self.invoke(&exotic, val.clone(), &[Value::string(hint)], module)?;
            if result.is_object() {
                return Err(RuntimeError::TypeError(
                    "Cannot convert object to primitive value".to_string(),
                ));
            }
            return Ok(result);
        }

        // OrdinaryToPrimitive: call `valueOf()` then `toString()` (or the reverse
        // when the hint is "string"), returning the first primitive result.
        // NOTE: `Symbol.toPrimitive` is not yet honoured because property lookup
        // here is keyed by string; it would be a no-op either way.
        let value_of_first = hint != "string";
        let first = if value_of_first {
            "valueOf"
        } else {
            "toString"
        };
        let second = if value_of_first {
            "toString"
        } else {
            "valueOf"
        };

        for name in [first, second] {
            // `[[Get]]`, not a descriptor lookup: the method may be an accessor
            // whose getter has to run (and can throw).
            let key = PropertyKey::intern(&mut self.heap, name);
            let method = self.get_member(val, &key, module)?;
            // `OrdinaryToPrimitive` skips a method that is missing or not
            // callable and falls through to the next name — a `{ toString: null,
            // get valueOf() { … } }` object must reach `valueOf`.
            if !method.is_callable() {
                continue;
            }
            let result = if method.is_user_function() {
                // User-defined valueOf/toString: invoke it re-entrantly.
                self.call_reentrant(&method, val.clone(), module)?
            } else {
                // 原生方法：调**解析出来的那个函数**，不要再按属性名分派一次 ——
                // `name` 认不出具体实现（函数接收者的 `toString` 是
                // `Function.prototype.toString`，而按名字分派会落到
                // `Object.prototype.toString`，于是 `fn + 1` 得到
                // `"[object Function]"` 而不是函数源码形式）。
                self.invoke(&method, val.clone(), &[], module)?
            };
            if result.is_primitive() && !result.is_object() {
                return Ok(result);
            }
        }

        Err(RuntimeError::TypeError(
            "Cannot convert object to primitive value".to_string(),
        ))
    }

    /// Create the wrapper returned by `Function.prototype.bind`.
    pub(crate) fn make_bound(
        &mut self,
        target: Value,
        this_arg: Value,
        bound_args: Vec<Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // ES 10.2.1.2 步骤 8–10：`length` 是
        // `max(0, ToIntegerOrInfinity(target.length) - boundArgs.length)`，
        // `name` 是 `"bound " + target.name`（target.name 不是字符串时是 `"bound "`）。
        // 两者都是 **Get**（target 上是 accessor 时也要执行，`instance-name-error`
        // 就是靠它把 getter 的异常传播出来）。以前只有一个合成名 `__bound__<id>`，
        // `length` 恒为 0。
        let length_key = PropertyKey::well_known("length").expect("well-known name");
        let name_key = PropertyKey::well_known("name").expect("well-known name");
        // ES 2024 BoundFunctionCreate：只有 target **自有**的 `length`
        // 参与计算；原型链上的 `length`（`bar.__proto__ = {length: 42}`）
        // 不算，否则 `bound.length` 会错误地变成 41。
        let has_own_length = match &target {
            Value::Object(obj_ref) => obj_ref.borrow().property_get(&length_key).is_some(),
            _ => false,
        };
        let target_length = if has_own_length {
            self.get_member(&target, &length_key, module)?
        } else {
            Value::Number(0.0)
        };
        // `ToIntegerOrInfinity` 用 f64 表达：`Infinity` 必须原样保留
        // （`instance-length-tointeger` 断言 `length` 仍是 Infinity），
        // 所以不能用 `i64` 的饱和转换。
        let target_length = {
            let n = target_length.to_number();
            if n.is_nan() {
                0.0
            } else {
                n.trunc()
            }
        };
        let target_name = self.get_member(&target, &name_key, module)?;
        let bound_name = match &target_name {
            Value::String(s) => format!("bound {s}"),
            _ => "bound ".to_string(),
        };
        let remaining = (target_length - bound_args.len() as f64).max(0.0);

        let id = self.next_bound_id;
        self.next_bound_id += 1;
        self.bound_functions.insert(
            id,
            BoundFunction {
                target,
                this_arg,
                bound_args,
            },
        );
        let bound = Value::Object(self.heap.alloc(Object::NativeFunction(
            crate::vm::object::NativeFunctionObject::new(&format!("{BOUND_PREFIX}{id}"))
                .with_entry(crate::vm::native::NativeEntry::State(
                    crate::vm::native::NativeState::Bound(id),
                )),
        )));
        // 重定义 `length` / `name`（`NativeFunctionObject::new` 已按合成名装过一份，
        // 两者都是 `configurable: true`，重定义不改属性顺序）。
        if let Value::Object(obj_ref) = &bound {
            let mut borrowed = obj_ref.borrow_mut();
            let _ = borrowed.define_property(
                &mut self.heap,
                length_key,
                crate::vm::property::PropertyDescriptor {
                    value: Value::Number(remaining),
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: None,
                    setter: None,
                },
            );
            let _ = borrowed.define_property(
                &mut self.heap,
                name_key,
                crate::vm::property::PropertyDescriptor {
                    value: Value::string(&bound_name),
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: None,
                    setter: None,
                },
            );
        }
        Ok(bound)
    }

    /// Argument list for `f.call(...)` / `f.apply(...)`, minus the `thisArg`.
    pub(crate) fn call_or_apply_args(
        &mut self,
        method: &str,
        args: &[Value],
        module: &Module,
    ) -> Result<Vec<Value>, RuntimeError> {
        if method == "call" {
            return Ok(args.iter().skip(1).cloned().collect());
        }
        match args.get(1) {
            None | Some(Value::Undefined) | Some(Value::Null) => Ok(Vec::new()),
            Some(list) => self.create_list_from_array_like(list, module),
        }
    }

    /// ES 7.3.18 `CreateListFromArrayLike(obj)`。
    ///
    /// `length` 与每个索引都走**真 `[[Get]]`**（accessor 会执行、异常会传播），
    /// 并且 `obj` 必须先是对象 —— `f.apply(null, 1)` 是 TypeError，
    /// `f.apply(null, { get length() { throw … } })` 要把那个异常原样抛出来。
    /// 以前这里用非重入的 `array_like_elements`：getter 不跑、异常被吞。
    fn create_list_from_array_like(
        &mut self,
        obj: &Value,
        module: &Module,
    ) -> Result<Vec<Value>, RuntimeError> {
        if !matches!(obj, Value::Object(_)) && !matches!(obj, Value::Function(_)) {
            return Err(RuntimeError::TypeError(
                "CreateListFromArrayLike called on non-object".to_string(),
            ));
        }
        let length_key = PropertyKey::well_known("length").expect("well-known name");
        let len_value = self.get_member(obj, &length_key, module)?;
        // `ToLength`：负数取 0，`NaN` 取 0。上限沿用与数组元素一致的硬报错，
        // 免得 `apply(null, {length: 2**32})` 把进程拖进无界分配。
        let len = crate::builtins::to_integer_or_infinity(Some(&len_value)).max(0);
        if len > crate::vm::object::MAX_DENSE_ELEMENTS as i64 {
            return Err(RuntimeError::RangeError(format!(
                "CreateListFromArrayLike: length {len} is out of the supported range"
            )));
        }
        let mut out = Vec::with_capacity(len as usize);
        for index in 0..len {
            let key = PropertyKey::from_index(index as u32);
            out.push(self.get_member(obj, &key, module)?);
        }
        Ok(out)
    }

    /// Reject a class constructor that is being called without `new`.
    pub(crate) fn check_class_ctor(&self, callee: &Value) -> Result<(), RuntimeError> {
        let flag = PropertyKey::well_known(crate::builtins::CLASS_CTOR_FLAG)
            .expect("class ctor flag is a well-known name");
        if let Value::Object(obj_ref) = callee {
            let borrowed = obj_ref.borrow();
            if borrowed.as_function().is_some() && borrowed.property_get(&flag)
                    .map(|d| d.value.to_boolean())
                    .unwrap_or(false)
            {
                return Err(RuntimeError::TypeError(
                    "Class constructor cannot be invoked without 'new'".to_string(),
                ));
            }
        }
        Ok(())
    }

    /// Re-entrantly invoke a callable `callee` with `this` bound and no arguments,
    /// returning its result. This drives a nested execution loop so that user
    /// defined `valueOf` / `toString` methods can be honoured during coercion.
    pub(crate) fn call_reentrant(
        &mut self,
        callee: &Value,
        this: Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        self.invoke(callee, this, &[], module)
    }

    /// Re-entrant invocation of **any** callable with an explicit `this` and
    /// argument list.
    ///
    /// This is the single entry point built-ins use to call back into JavaScript
    /// (`Function.prototype.call`, `Array.prototype.map`, …). It:
    ///
    /// 1. runs native built-ins directly (no bytecode frame), and
    /// 2. for bytecode functions pushes a fresh frame, drives a nested execution
    ///    loop until the callee returns, then restores the caller's context.
    /// The bytecode function behind a callee, in either spelling
    /// (`Value::Function(id)` or the boxed `FunctionObject`).
    ///
    /// Call paths that build the callee frame themselves need this to ask
    /// "is this a generator?" the same way `invoke` does.
    pub(crate) fn callable_func_id(&self, callee: &Value) -> Option<u32> {
        match callee {
            Value::Function(id) => Some(*id),
            Value::Object(obj_ref) => obj_ref
                .borrow().as_function()
                .map(|func_obj| func_obj.func_id),
            _ => None,
        }
    }

    /// 生成器函数的函数号（`None` = 不是生成器）。
    ///
    /// **判定的唯一来源**：`callable_func_id` + 那个函数自己的 `FnFlags::generator`。
    /// 代理、原生内建、绑定函数都没有字节码函数号，所以这里不必再判它们是不是 ——
    /// 而以前五个调用点各写一遍这套组合（写法还各不相同：`CallMethod` 先
    /// `callable_func_id` 再查集合，`New` 反过来用"生成器不是构造器"，`Call` 只有裸函数号）。
    pub(crate) fn generator_of(&self, callee: &Value, module: &Module) -> Option<u32> {
        self.callable_func_id(callee)
            .filter(|id| module.is_generator(*id))
    }

    /// `async` 函数的函数号（`None` = 不是 async）。判定同样只有这一处。
    pub(crate) fn async_of(&self, callee: &Value, module: &Module) -> Option<u32> {
        self.callable_func_id(callee)
            .filter(|id| module.is_async(*id))
    }

    /// 一个可调用体的种类（[`CalleeKind`]）。给需要"一眼看全"的地方用
    /// （`invoke_with_new_target` 与 `New` 的"生成器不是构造器"）。
    pub(crate) fn callee_kind(&self, callee: &Value, module: &Module) -> CalleeKind {
        if Self::is_proxy(callee) {
            return CalleeKind::Proxy;
        }
        if crate::builtins::is_native_function(callee) {
            return CalleeKind::Native;
        }
        match self.callable_func_id(callee) {
            Some(id) if module.is_generator(id) => CalleeKind::Generator,
            Some(id) if module.is_async(id) => CalleeKind::Async,
            Some(_) => CalleeKind::Bytecode,
            None => CalleeKind::NotCallable,
        }
    }

    /// `[[Call]]` 的统一入口（P1-2c）：`CallEx`（以及接下来的 `CallMethod` /
    /// `CallNative` / `CallSpread`）都走这里，可调用体种类的分支只有**这一份**。
    ///
    /// 分支顺序与原来 `CallEx` 那条 arm 一字不差：代理 → 原生内建 → 字节码函数
    /// （生成器 / async / 开帧）。差别只在"结果写哪儿"（`dst`）与"参数从哪来"
    /// （`CallArgs`），而 `this` 由调用方给：普通调用给 `Undefined`，方法调用给对象 ——
    /// 这正是 `CallEx` 与 `CallMethod` 原本各写一遍的那份分支结构的全部差异。
    ///
    /// `Construct` 形态**不在这里**：`New` 的开帧顺序（`this_val` 先被覆盖、
    /// `enter_frame` 后跑）至今是个待查项（§3.3.3），在弄清楚之前不动它。
    pub(crate) fn enter_call(
        &mut self,
        callee: &Value,
        this: Value,
        args: CallArgs<'_>,
        dst: Register,
        module: &Module,
    ) -> Result<Control, RuntimeError> {
        let target = Operand::Register(dst);
        // 1. 代理的 `apply` 陷阱决定整次调用（ES 10.5.12）。
        if Self::is_proxy(callee) {
            let args = self.call_args_vec(args)?;
            let result = self.invoke(callee, this, &args, module)?;
            self.set_value(target, result)?;
            return Ok(Control::Done);
        }
        // 2. 原生内建：走函数对象自带的实现（未迁移的那批仍按名字分发，
        //    `Function.prototype.bind` 的产物也在其中）。
        if crate::builtins::is_native_function(callee) {
            let args = self.call_args_vec(args)?;
            let result = self.invoke_native(callee, this, &args, module)?;
            self.set_value(target, result)?;
            return Ok(Control::Done);
        }
        // 3. 字节码函数。两种拼写（`Value::Function` / 装箱后的 `FunctionObject`）
        //    的差别只有 `this` 怎么定 —— 装箱的那份可能捕获了 `this`。
        match callee {
            Value::Function(id) => {
                if self.generator_of(callee, module).is_some() {
                    let args = self.call_args_vec(args)?;
                    let gobj =
                        self.create_generator(*id, this, args, Vec::new(), module)?;
                    self.set_value(target, gobj)?;
                    return Ok(Control::Done);
                }
                if self.async_of(callee, module).is_some() {
                    let args = self.call_args_vec(args)?;
                    let result = self.invoke(callee, this, &args, module)?;
                    self.set_value(target, result)?;
                    return Ok(Control::Done);
                }
                // 内联开帧：参数**留在栈上**，只记个数。
                let Some(argc) = Self::call_args_argc(args) else {
                    return Err(RuntimeError::InternalError(
                        "enter_call: 内联开帧要求参数仍在栈上".to_string(),
                    ));
                };
                let function_val = self.materialize_function(*id);
                self.open_frame(
                    *id,
                    argc,
                    this,
                    function_val,
                    &[],
                    false,
                    Value::Undefined,
                    module,
                )?;
                Ok(Control::Entered)
            }
            Value::Object(obj_ref) => {
                // 类构造器不能被直接调用。
                self.check_class_ctor(&Value::Object(*obj_ref))?;
                let borrowed = obj_ref.borrow();
                if borrowed.kind() != ObjectKind::Function {
                    return Err(RuntimeError::TypeError("not a function".to_string()));
                }
                let Some(func_obj) = borrowed.as_function()
                else {
                    return Err(RuntimeError::TypeError("not a constructor".to_string()));
                };
                let id = func_obj.func_id;
                let captured_this = func_obj.captured_this.clone();
                let captured_new_target = func_obj.captured_new_target.clone();
                let captured_vars = func_obj.captured_vars.clone();
                drop(borrowed);
                // 装箱的那份可能捕获了 `this`（箭头函数 / 绑定函数）；没有就用调用方
                // 传进来的 —— 普通调用是 `undefined`（`CallEx`），方法调用是接收者
                // （`CallMethod`）。**这里必须用调用方给的那个**：早先写成
                // `captured_this.unwrap_or(Value::Undefined)` 就把方法调用的 `this`
                // 弄丢了（`f.getX()` 里 `this.x` 变成在 `undefined` 上取属性）。
                let boxed = Value::Object(*obj_ref);
                let frame_this = captured_this.clone().unwrap_or(this);
                if self.generator_of(&boxed, module).is_some() {
                    let args = self.call_args_vec(args)?;
                    let gobj = self.create_generator(id, frame_this, args, captured_vars, module)?;
                    self.set_value(target, gobj)?;
                    return Ok(Control::Done);
                }
                if self.async_of(&boxed, module).is_some() {
                    let args = self.call_args_vec(args)?;
                    let result = self.invoke(&boxed, frame_this, &args, module)?;
                    self.set_value(target, result)?;
                    return Ok(Control::Done);
                }
                let Some(argc) = Self::call_args_argc(args) else {
                    return Err(RuntimeError::InternalError(
                        "enter_call: 内联开帧要求参数仍在栈上".to_string(),
                    ));
                };
                self.open_frame(
                    id,
                    argc,
                    frame_this,
                    boxed,
                    &captured_vars,
                    false,
                    captured_new_target.unwrap_or(Value::Undefined),
                    module,
                )?;
                Ok(Control::Entered)
            }
            _ => Err(RuntimeError::TypeError("not a function".to_string())),
        }
    }

    /// `CallArgs` → `Vec<Value>`。**只有需要 `&[Value]` 的分支才调它**；内联开帧
    /// 那条分支一个参数都不许碰（它们还留在数据栈上，帧要原地读）。
    pub(crate) fn call_args_vec(&mut self, args: CallArgs<'_>) -> Result<Vec<Value>, RuntimeError> {
        match args {
            CallArgs::OnStack(n) => self.collect_call_args(n),
            CallArgs::OnStackWithCopy { args, .. } => Ok(args.to_vec()),
            CallArgs::Collected(values) => Ok(values.to_vec()),
        }
    }

    /// 内联开帧要的"参数个数"——只有参数**仍在栈上**时才有。
    pub(crate) fn call_args_argc(args: CallArgs<'_>) -> Option<usize> {
        match args {
            CallArgs::OnStack(n) => Some(n),
            CallArgs::OnStackWithCopy { argc, .. } => Some(argc),
            // `Collected` 的参数已经被弹走（或根本不在栈上），开帧会读到别人的东西。
            CallArgs::Collected(_) => None,
        }
    }

    pub fn invoke(
        &mut self,
        callee: &Value,
        this: Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        self.invoke_with_new_target(callee, this, args, None, module)
    }

    /// [`Self::invoke`], with an explicit `new.target` for the callee frame.
    ///
    /// `super(...)` is the only caller that needs this: ES `SuperCall` performs
    /// `Construct(func, args, newTarget)` with the *current* frame's
    /// `new.target`, so a grandchild class sees `new.target === Child` in every
    /// constructor up the chain.
    pub fn invoke_with_new_target(
        &mut self,
        callee: &Value,
        this: Value,
        args: &[Value],
        new_target_override: Option<Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // A proxy's `apply` trap decides the *whole* call, including whether it
        // is legal: the target's callability is the no-trap answer, not a
        // precondition (ES 10.5.12).
        if Self::is_proxy(callee) {
            return match self.proxy_apply(callee, &this, args, module)? {
                Some(result) => Ok(result),
                // No `apply` trap: `[[Call]]` on the target itself, with the
                // same `this` and the same arguments.
                None => {
                    let (target, _handler) = self.proxy_parts(callee, "apply")?;
                    self.invoke_with_new_target(&target, this, args, new_target_override, module)
                }
            };
        }
        // Native built-ins never need a bytecode frame — except when a
        // `super(...)` supplies a `new.target`: then the built-in has to build
        // the instance with `newTarget.prototype` (ES 9.1.14
        // GetPrototypeFromConstructor), which is what makes
        // `class C extends Error {}` produce a real error object.
        if crate::builtins::is_native_function(callee) {
            if let Some(new_target) = &new_target_override {
                if new_target.is_object()
                    && let Some(name) = crate::builtins::native_function_name(callee)
                {
                    return self.native_construct(
                        &name,
                        callee,
                        args,
                        Some(new_target),
                        module,
                    );
                }
            }
            return self.invoke_native(callee, this, args, module);
        }

        let (func_id, effective_this, captured_this_new_target, captured_vars) = match callee {
            Value::Function(id) => (*id, this.clone(), None, Vec::new()),
            Value::Object(obj_ref) => {
                let borrowed = obj_ref.borrow();
                match borrowed.as_function()
                {
                    Some(func_obj) => (
                        func_obj.func_id,
                        func_obj.captured_this.clone().unwrap_or(this.clone()),
                        func_obj.captured_new_target.clone(),
                        func_obj.captured_vars.clone(),
                    ),
                    None => {
                        return Err(RuntimeError::TypeError("not a function".to_string()));
                    }
                }
            }
            Value::Undefined => {
                return Err(RuntimeError::TypeError(
                    "undefined is not a function".to_string(),
                ));
            }
            _ => return Err(RuntimeError::TypeError("not a function".to_string())),
        };

        // A generator function reached through `invoke` — the iterator protocol,
        // `Array.prototype.map`, any builtin that calls back — must build a
        // generator object exactly like the `Call` opcode does. Running the body
        // eagerly would execute its *parameter binding* right there, and a
        // parameter with a destructuring pattern re-enters `make_iterator`,
        // which reaches this call again: unbounded recursion for a source as
        // ordinary as `Array.prototype[Symbol.iterator] = function* () {…}`.
        if self.generator_of(callee, module).is_some() {
            return self.create_generator(
                func_id,
                effective_this,
                args.to_vec(),
                captured_vars,
                module,
            );
        }

        // An `async` function answers a promise, so the frame is driven first
        // and its outcome wrapped: a return fulfils the promise, a throw rejects
        // it (ES 27.7.5.1 `AsyncFunctionStart`).
        if self.async_of(callee, module).is_some() {
            let promise = self.new_promise();
            let outcome = self.drive_bytecode_frame(
                func_id,
                callee,
                args,
                &captured_vars,
                FrameMode::Call {
                    this_val: effective_this.clone(),
                    captured_new_target: captured_this_new_target.clone(),
                    new_target_override: new_target_override.clone(),
                },
                module,
            );
            match outcome {
                Ok(value) => self.promise_resolve(&promise, value, module),
                Err(err) => {
                    let value = self.error_value(err);
                    self.promise_settle(&promise, PromiseState::Rejected, value);
                }
            }
            return Ok(Self::promise_value(&promise));
        }

        self.drive_bytecode_frame(
            func_id,
            callee,
            args,
            &captured_vars,
            FrameMode::Call {
                this_val: effective_this,
                captured_new_target: captured_this_new_target,
                new_target_override,
            },
            module,
        )
    }

    /// 开一帧：压好参数之后的全部准备工作。
    ///
    /// `enter_frame` → `this` / 函数对象 → 闭包捕获变量 →
    /// 组装出生值 → `note_frame` → `jump` 到函数入口。**顺序有讲究**：
    /// `this` 与函数对象都是**出生参数**（直接进新帧），所以这里不再有"先快照调用方的值"
    /// 这一步 —— 调用方那一帧里本来就有它自己的 `this` 与函数对象。
    ///
    /// 这段以前出现在 7 个地方（`drive_bytecode_frame` 与 `CallEx` / `CallMethod` /
    /// `New` 的内联开帧），差别只有调用方是谁（opcode 走自己的帧，被 `invoke`
    /// 调用时用哨兵 `instructions.len()`）、`this` 与函数对象的来源、
    /// `construct` 标志，以及各自要不要先清 `Rv`（那是记账，留在调用点）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_frame(
        &mut self,
        func_id: u32,
        argc: usize,
        this: Value,
        function_val: Value,
        captured_vars: &[(String, crate::vm::EnvCell)],
        construct: bool,
        new_target: Value,
        module: &Module,
    ) -> Result<(), RuntimeError> {
        // **帧的窗口基址只有一个写入时机**：开帧。
        //
        // 以前它分散在 8 处调用点（每次调用前 `rbp = rsp`），而那些调用点里有一半
        // 最终**不开帧**（原生被调方）—— 于是 `rbp` 同时承担"当前帧的窗口基址"与
        // "调用准备 / 原生实参参照系"两个角色，这也是本次 Migrating 连续回退的根源
        // （见 `docs/archive/deep-arch-log.md` §25/§42）。
        // 收尾的 `rsp` 复位已经改成 `popc rsp`（不依赖 `rbp`），实参也改成 `rsp` 相对
        // 读取 —— 两件事做完之后，"只在开帧时设定一次"才第一次成为可能。
        self.state.rbp = self.state.rsp;
        self.state.enter_frame()?;
        // The callee inherits its captured **cells** — the very objects the
        // The frame's environment starts **here**: everything pushed from this
        // point on belongs to this frame — the cells it inherits first, its own
        // captured locals after. `env_cell` scans from this boundary, and the
        // frame releases this whole range when it returns.
        let closure_depth = self.state.closure_var_stack.len();
        // The callee inherits its captured **cells** — the very objects the
        // defining frame holds, not copies of their current contents.
        for (name, cell) in captured_vars {
            self.state.push_env_cell(name.clone(), cell.clone());
        }
        let location = match module.entry_pc(func_id) {
            Some(location) => location,
            None => {
                return Err(RuntimeError::ReferenceError(format!(
                    "undefined function: {func_id}"
                )));
            }
        };
        let seh_depth = self.state.seh_stack.len();
        self.state.note_frame(FrameBirth {
            pc: location,
            func: function_val.clone(),
            this,
            this_state: THIS_NONE,
            argc,
            construct,
            new_target,
            closure_depth,
            seh_depth,
        });
        Ok(())
    }

    /// Push the callee's frame, run it to completion, then restore the caller's
    /// execution context and answer the frame's `Rv`.
    ///
    /// The frame is driven by a nested `step` loop that stops at the sentinel
    /// return address one past the last instruction.
    ///
    /// **两种模式共用这一份实现**（P1）：`[[Call]]` 与 `[[Construct]]` 的差别只有四处 ——
    /// `this`（传入的 vs 新建的实例）、函数对象/`new.target`、`construct` 标志
    /// 的标志位、以及构造帧先把 `Rv` 清成 `undefined`。以前这四处差异是靠**两份 100 行
    /// 的拷贝**表达的（`drive_bytecode_frame` 与 `invoke_construct`），改一处忘一处就是
    /// B45/B46 那种"为了一个特性到处打补丁"。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn drive_bytecode_frame(
        &mut self,
        func_id: u32,
        callee: &Value,
        args: &[Value],
        captured_vars: &[(String, crate::vm::EnvCell)],
        mode: FrameMode,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // 0.2：边界由 `with_invoke_boundary` 的 Drop 守卫管理，函数体不再
        // 手动 push/pop —— setup 失败与正常返回都不会漏弹。
        let boundary = self.state.frames.len();
        self.with_invoke_boundary(boundary, |vm| {
            vm.drive_bytecode_frame_inner(
                boundary,
                func_id,
                callee,
                args,
                captured_vars,
                mode,
                module,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn drive_bytecode_frame_inner(
        &mut self,
        boundary: usize,
        func_id: u32,
        callee: &Value,
        args: &[Value],
        captured_vars: &[(String, crate::vm::EnvCell)],
        mode: FrameMode,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let saved_rsp = self.state.rsp;
        let saved_closure = self.state.closure_var_stack.len();
        let saved_pending = self.state.pending_captured.len();
        let saved_seh = self.state.seh_stack.len();
        // `boundary` = 调用方的帧深度：既决定嵌套循环何时停，也告诉
        // `handle_throw` 哪些 SEH 记录属于外层帧。
        // Setup is fallible (`push` can hit the stack cap, `open_frame` the call
        // depth cap). Running it in a closure means the `?`s below cannot skip
        // the `invoke_boundaries.pop()` and leave GC disabled for the rest of
        // the run. The loop itself already captures its error in `outcome`.
        let setup = (|| -> Result<(), RuntimeError> {
            // `PushC`/`PopC` 的保存项也需要一个水位：异常逃出被调帧时，它自己那几条
            // 没来得及 `PopC` 的项必须丢掉 —— 否则外层之后会 `PopC` 到过期的 `rsp`/`rbp`。

            // Push the arguments and open the callee's frame at the new stack top,
            // using the same convention as the `Call`/`CallEx` opcodes (arg0 ends up
            // at `[rbp-1]`).
            for arg in args.iter().rev() {
                self.state.push(arg.clone())?;
            }
            // 不再在这里切 `rbp`：下面 `open_frame` 会在开帧时设定（唯一的写入时机）。

            // Sentinel return address one past the last instruction: when the callee
            // returns, `Ret` lands here and the nested loop stops.
            // 哨兵返回地址 = **整个模块的下一位**，而不是被调函数自己的出口。
            //
            // 嵌套 `step` 循环的终止条件是 `module.instructions.get(pc) == None`，即
            // **pc 越界**；它不是"pc == 某个返回值"。所以哨兵必须是一个**不存在的 pc**。
            // （试过用 `module.body_of(func_id).end` 当哨兵 —— 那是个合法的 pc，于是
            // `Ret` 之后循环接着跑下一段函数的代码，array / async / promise 一片红。
            // 要改成 per-function 哨兵，得先让循环在"pc == 本帧哨兵"时停止 —— 那是
            // 深改第 4 步（帧模型重写）的事，见 `docs/archive/architecture-redesign.md`。）

            // 模式差异在一处算清；开帧那 15 行在 `open_frame` 里，与各 opcode 内联开帧共用。
            let (this_val, function_val, new_target_val, is_construct) = match mode {
                FrameMode::Call {
                    this_val,
                    captured_new_target,
                    new_target_override,
                } => (
                    this_val,
                    match callee {
                        Value::Function(id) => self.materialize_function(*id),
                        other => other.clone(),
                    },
                    new_target_override
                        .or(captured_new_target)
                        .unwrap_or(Value::Undefined),
                    false,
                ),
                // 构造帧的 `this` 是刚建好的实例，`function_val` 与 `new.target` 都是
                // `new_target`（`Reflect.construct` 会把它换成第三个参数）。
                FrameMode::Construct {
                    new_obj,
                    new_target,
                } => (new_obj, new_target.clone(), new_target, true),
            };
            if is_construct {
                // 构造器不显式返回对象时，结果就是 `this` —— 先把 `Rv` 清成
                // `undefined`，让"看 `Rv` 是不是对象"这一步能成立。
                self.state.set_register(Register::Rv, Value::Undefined)?;
            }
            self.open_frame(
                func_id,
                args.len(),
                this_val,
                function_val,
                captured_vars,
                is_construct,
                new_target_val,
                module,
            )?;
            Ok(())
        })();
        // A failed setup still has to restore the caller's geometry: `open_frame`
        // may have pushed a partial frame before returning `Err`.
        if let Err(err) = setup {
            self.unwind_frames_to(boundary, saved_closure, saved_seh);
            self.state.pending_captured.truncate(saved_pending);
            self.state.rsp = saved_rsp;
            self.state.rbp = self.state.frame_base();
            return Err(err);
        }

        // Drive the nested frame. On error the caller's context is restored
        // first, so an enclosing `try` still sees the exception: unwinding has
        // to happen before the error is propagated upwards.
        let outcome = (|| -> Result<(), RuntimeError> {
            loop {
                if self.state.frames.len() <= boundary {
                    break;
                }
                if !self.step(module)? {
                    break;
                }
            }
            Ok(())
        })();

        // Restore the caller's execution context *before* propagating: the
        // callee frame is gone either way, whether it returned or was unwound
        // by an exception escaping to an outer handler.
        //
        // 正常返回时被调帧自己已经 `PopC` 干净了；异常逃出去的那条路上没有 ——
        // 所以在这里把它的保存项都丢掉。没有这一步，一个 *接住* 异常并继续
        // 在同一帧里跑的原生（`Promise` 的执行器）会 `PopC` 到过期的 `rbp`。
        // 调用方的 `pc` / `this` / `func` / `argc` / `new.target` / **窗口基址** 都由
        // 下面这条 `frames.truncate(boundary)` 一起恢复 —— 它们全在帧里。
        //
        // `rbp` 因此**不需要快照**：它是 `frames.last().base` 的派生值（M2-2b）。
        // 实测（526 条 feature + 全量 test262 4 片）这处"快照值 == 退栈后当前帧的
        // base"**零例外**，而 `handle_throw` / `restore_execution_state` 那两处
        // 不成立 —— 它们跨生成器的挂起边界，快照属于**挂起前**那一次几何。
        self.unwind_frames_to(boundary, saved_closure, saved_seh);
        self.state.pending_captured.truncate(saved_pending);
        // 快照**压过** `unwind_frames_to` 刚定好的派生值：这里是 Rust 驱动调用，
        // `saved_rsp` 是驱动**之前**记录的（实参压栈之前），而派生值是"被弹出那一帧
        // 的出生 `rsp"`（实参压栈之后）—— 两者不同，所以这份快照必须赢。
        self.state.rsp = saved_rsp;
        self.state.rbp = self.state.frame_base();

        outcome?;
        let rv = self.state.get_register(Register::Rv)?;
        Ok(rv)
    }

    /// ES `ToPropertyDescriptor` (7.3.3).
    ///
    /// The six descriptor fields are read through `[[Get]]`, so an accessor
    /// field runs with the descriptor object as `this`; the result is a plain
    /// object holding only the fields that were present. `get`/`set` must be
    /// callable or undefined.
    pub(crate) fn to_property_descriptor(
        &mut self,
        value: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if !matches!(value, Value::Object(_) | Value::Function(_)) {
            return Err(RuntimeError::TypeError(
                "Property description must be an object".to_string(),
            ));
        }
        let desc = Value::Object(self.heap.alloc(Object::Ordinary(
            crate::vm::object::OrdinaryObject::new(),
        )));
        // ES 6.2.4.6 step 10: a descriptor that carries both accessor fields
        // (`get`/`set`) and data fields (`value`/`writable`) is invalid — the
        // mixed objects caught here are exactly the ones test262 expects to
        // raise `TypeError` (`defineProperty/15.2.3.6-3-*`, `defineProperties/
        // 15.2.3.7-5-b-*`).
        let mut has_accessor_field = false;
        let mut has_data_field = false;
        for present_name in ["value", "writable", "get", "set"] {
            let key = PropertyKey::intern(&mut self.heap, present_name);
            let present = match value {
                Value::Object(obj) => {
                    crate::vm::prototype::internal_has_property(*obj, &key)
                        .unwrap_or(false)
                }
                _ => false,
            };
            if !present {
                continue;
            }
            if present_name == "get" || present_name == "set" {
                has_accessor_field = true;
            } else {
                has_data_field = true;
            }
        }
        if has_accessor_field && has_data_field {
            return Err(RuntimeError::TypeError(
                "Invalid property descriptor: cannot both specify accessors and a value or writable attribute"
                    .to_string(),
            ));
        }
        for name in ["enumerable", "configurable", "value", "writable", "get", "set"] {
            let key = PropertyKey::intern(&mut self.heap, name);
            let present = match value {
                Value::Object(obj) => {
                    crate::vm::prototype::internal_has_property(*obj, &key)
                        .unwrap_or(false)
                }
                _ => false,
            };
            if !present {
                continue;
            }
            let raw = self.get_member(value, &key, module)?;
            let converted = match name {
                "get" | "set" => {
                    if !raw.is_undefined() && !raw.is_callable() {
                        return Err(RuntimeError::TypeError(
                            "Getter or setter is not callable".to_string(),
                        ));
                    }
                    raw
                }
                "value" => raw,
                _ => Value::Bool(raw.to_boolean()),
            };
            if let Value::Object(desc_ref) = &desc {
                let _ = desc_ref.borrow_mut().property_set(&mut self.heap, key, converted);
            }
        }
        Ok(desc)
    }

    /// `ToPropertyDescriptor` for every own enumerable key of `props`
    /// (`Object.defineProperties` / the `Object.create` properties argument).
    pub(crate) fn to_property_descriptors(
        &mut self,
        props: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let Value::Object(props_ref) = props else {
            return Err(RuntimeError::TypeError(
                "Properties must be an object".to_string(),
            ));
        };
        // Own enumerable keys first, then a real [[Get]] for each value: the
        // properties object may itself hold accessors (ES 19.1.2.3.1 step 3).
        let keys: Vec<PropertyKey> = {
            let borrowed = props_ref.borrow();
            borrowed
                .own_keys()
                .into_iter()
                .filter(|k| {
                    borrowed
                        .property_get(k)
                        .is_some_and(|d| d.enumerable)
                })
                .collect()
        };
        let out = Value::Object(self.heap.alloc(Object::Ordinary(
            crate::vm::object::OrdinaryObject::new(),
        )));
        for key in keys {
            let value = self.get_member(props, &key, module)?;
            let converted = self.to_property_descriptor(&value, module)?;
            if let Value::Object(out_ref) = &out {
                let _ = out_ref.borrow_mut().property_set(&mut self.heap, key, converted);
            }
        }
        Ok(out)
    }

    /// ES 19.1.2.1 `Object.assign(target, ...sources)`.
    ///
    /// Values are read through real `[[Get]]` and written through real
    /// `[[Set]]`, so own or prototype accessors on either side run; targets
    /// and sources are boxed with ToObject.
    pub(crate) fn object_assign(&mut self, args: &[Value], module: &Module) -> Result<Value, RuntimeError> {
        let Some(target) = args.first() else {
            return Err(RuntimeError::TypeError(
                "Object.assign requires at least 1 argument".to_string(),
            ));
        };
        let target = crate::builtins::to_object(&mut self.heap, target)?;
        for source in args.iter().skip(1) {
            if matches!(source, Value::Undefined | Value::Null) {
                continue;
            }
            let source = crate::builtins::to_object(&mut self.heap, source)?;
            // ES 19.1.2.1：OwnPropertyKeys 与 [[GetOwnProperty]] 都要走
            // Proxy trap；静态 own_keys 会让 Proxy 源看起来是空的。
            let keys_value = match self.proxy_static_trap("Reflect.ownKeys", &[source.clone()], module)? {
                Some(result) => result,
                None => {
                    let keys = match &source {
                        Value::Object(src_ref) => src_ref.borrow().own_keys(),
                        _ => Vec::new(),
                    };
                    let values = keys
                        .into_iter()
                        .map(|key| match key {
                            PropertyKey::Str(atom) => {
                                let text = self.heap.resolve(atom).to_string();
                                Value::string(&text)
                            }
                            PropertyKey::Symbol(id) => crate::builtins::symbol_value_by_id(id),
                            PropertyKey::Index(i) => Value::string(&i.to_string()),
                        })
                        .collect::<Vec<_>>();
                    Value::Object(self.heap.alloc(crate::vm::gc::Object::Array(
                        crate::vm::object::ArrayObject::from_vec(values),
                    )))
                }
            };
            let items = self.array_like_elements(&keys_value).unwrap_or_default();
            for key_value in items {
                let key = crate::builtins::reflect::to_key(&mut self.heap, &key_value);
                let enumerable = if let Some(desc) = self.proxy_static_trap(
                    "Reflect.getOwnPropertyDescriptor",
                    &[source.clone(), key_value],
                    module,
                )? {
                    if desc.is_undefined() {
                        continue;
                    }
                    let enumerable_key = PropertyKey::intern(&mut self.heap, "enumerable");
                    self.get_member(&desc, &enumerable_key, module)?.to_boolean()
                } else if let Value::Object(src_ref) = &source {
                    src_ref
                        .borrow()
                        .property_get(&key)
                        .is_some_and(|d| d.enumerable)
                } else {
                    false
                };
                if !enumerable {
                    continue;
                }
                let value = self.get_member(&source, &key, module)?;
                self.set_member(&target, key, value, module)?;
            }
        }
        Ok(target)
    }

    /// `CreateListFromArrayLike` 的可观察版本：length 与每个下标都走
    /// `[[Get]]`（Proxy 的 `get` trap、getter 可抛）。
    fn json_array_like_elements(
        &mut self,
        val: &Value,
        module: &Module,
    ) -> Result<Vec<Value>, RuntimeError> {
        let length_key = PropertyKey::well_known("length").expect("well-known name");
        let len = self.get_member(val, &length_key, module)?;
        let n = len.to_number();
        if !n.is_finite() || n < 0.0 {
            return Ok(Vec::new());
        }
        let n = (n.min((1u64 << 24) as f64)) as usize;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let key = PropertyKey::element(&mut self.heap, i as u64);
            out.push(self.get_member(val, &key, module)?);
        }
        Ok(out)
    }

    /// `EnumerableOwnProperties` 的可观察版本，供 JSON.stringify 使用。
    fn json_enumerable_keys(
        &mut self,
        value: &Value,
        module: &Module,
    ) -> Result<Vec<(PropertyKey, String)>, RuntimeError> {
        let keys_value = match self.proxy_static_trap("Reflect.ownKeys", &[value.clone()], module)? {
            Some(result) => result,
            None => {
                let keys = match value {
                    Value::Object(o) => o.borrow().own_keys(),
                    _ => Vec::new(),
                };
                let values = keys
                    .iter()
                    .map(|key| match key {
                        PropertyKey::Str(atom) => {
                            let text = self.heap.resolve(*atom).to_string();
                            Value::string(&text)
                        }
                        PropertyKey::Symbol(id) => crate::builtins::symbol_value_by_id(*id),
                        PropertyKey::Index(i) => Value::string(&i.to_string()),
                    })
                    .collect::<Vec<_>>();
                Value::Object(self.heap.alloc(Object::Array(
                    crate::vm::object::ArrayObject::from_vec(values),
                )))
            }
        };
        let items = self.array_like_elements(&keys_value).unwrap_or_default();
        let mut out = Vec::new();
        for item in items {
            let key = match item {
                Value::String(text) => PropertyKey::intern(&mut self.heap, &text),
                Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
                _ => continue,
            };
            let key_name = match &key {
                PropertyKey::Str(atom) => self.heap.resolve(*atom).to_string(),
                PropertyKey::Index(i) => i.to_string(),
                PropertyKey::Symbol(_) => continue,
            };
            let key_value = match &key {
                PropertyKey::Str(atom) => Value::string(&self.heap.resolve(*atom).to_string()),
                PropertyKey::Index(i) => Value::string(&i.to_string()),
                PropertyKey::Symbol(_) => continue,
            };
            let enumerable = if let Some(desc) = self.proxy_static_trap(
                "Reflect.getOwnPropertyDescriptor",
                &[value.clone(), key_value],
                module,
            )? {
                if desc.is_undefined() {
                    continue;
                }
                let key = PropertyKey::intern(&mut self.heap, "enumerable");
                self.get_member(&desc, &key, module)?.to_boolean()
            } else if let Value::Object(o) = value {
                o.borrow().property_get(&key).is_some_and(|d| d.enumerable)
            } else {
                false
            };
            if enumerable {
                out.push((key, key_name));
            }
        }
        Ok(out)
    }

    /// ES 25.5.2 `JSON.stringify(value[, replacer[, space]])`.
    ///
    /// The traversal has to run in the VM: `toJSON` and `replacer` are user
    /// functions, and every property read goes through `[[Get]]` (so accessors
    /// fire). The builtin layer only has a data-only fallback
    /// (`builtins::json_stringify`).
    pub(crate) fn json_stringify_full(
        &mut self,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let value = args.first().cloned().unwrap_or(Value::Undefined);
        let replacer = args.get(1).cloned().unwrap_or(Value::Undefined);

        // ── replacer: a function, or an array of property names ──
        let mut replacer_fn: Option<Value> = None;
        let mut property_list: Option<Vec<String>> = None;
        if replacer.is_callable() {
            replacer_fn = Some(replacer.clone());
        } else if self.is_array_including_proxies(&replacer, module)? {
            let mut list: Vec<String> = Vec::new();
            for item in self.json_array_like_elements(&replacer, module)? {
                let name = match &item {
                    Value::String(s) => Some(s.to_string()),
                    Value::Number(n) => Some(crate::builtins::number_to_string(*n)),
                    Value::Object(o) => match o.borrow().kind() {
                        // A boxed String/Number counts, converted with `ToString`
                        // (so a user `toString` wins over the internal slot);
                        // any other object does not.
                        ObjectKind::String | ObjectKind::Number => {
                            let primitive = self.to_primitive(&item, "string", module)?;
                            Some(primitive.to_js_string())
                        }
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(name) = name {
                    if !list.contains(&name) {
                        list.push(name);
                    }
                }
            }
            property_list = Some(list);
        }

        // ── space → gap (ES 25.5.2.1 steps 5-8) ──
        let space = args.get(2).cloned().unwrap_or(Value::Undefined);
        let space = match &space {
            Value::Object(o) => match o.borrow().kind() {
                ObjectKind::Number => {
                    let primitive = self.to_primitive(&space, "number", module)?;
                    Value::Number(primitive.to_number())
                }
                ObjectKind::String => {
                    let primitive = self.to_primitive(&space, "string", module)?;
                    Value::string(&primitive.to_js_string())
                }
                _ => space.clone(),
            },
            other => other.clone(),
        };
        let gap = match &space {
            Value::Number(_) => " "
                .repeat(crate::builtins::to_integer_or_infinity(Some(&space)).clamp(0, 10) as usize),
            Value::String(s) => s.chars().take(10).collect(),
            _ => String::new(),
        };

        // The value is reached through a synthetic wrapper object holding it
        // under the empty key, exactly as the spec's algorithm starts.
        let mut wrapper = crate::vm::object::OrdinaryObject::new();
        if let Some(proto) = crate::builtins::wrapper_prototype(&self.heap, "Object") {
            wrapper.set_prototype(Some(proto));
        }
        let root_key = PropertyKey::intern(&mut self.heap, "");
        let _ = wrapper.define_property(&mut self.heap, root_key,
            crate::vm::property::PropertyDescriptor::data_descriptor(value),
        );
        let wrapper = Value::Object(self.heap.alloc(Object::Ordinary(wrapper)));

        let mut indent = String::new();
        let mut stack: Vec<Value> = Vec::new();
        let serialized = self.json_serialize_property(
            &root_key,
            &wrapper,
            &gap,
            &replacer_fn,
            &property_list,
            &mut indent,
            &mut stack,
            module,
        )?;
        Ok(match serialized {
            Some(text) => Value::string(&text),
            None => Value::Undefined,
        })
    }

    /// `SerializeJSONProperty(state, key, holder)` (ES 25.5.2.2).
    ///
    /// `None` means the value must be omitted (object member) or replaced by
    /// `null` (array element).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn json_serialize_property(
        &mut self,
        key: &PropertyKey,
        holder: &Value,
        gap: &str,
        replacer_fn: &Option<Value>,
        property_list: &Option<Vec<String>>,
        indent: &mut String,
        stack: &mut Vec<Value>,
        module: &Module,
    ) -> Result<Option<String>, RuntimeError> {
        let mut value = self.get_member(holder, key, module)?;

        // `toJSON` first (a Date or a user object can define one).
        if value.as_object().is_some() || matches!(value, Value::Function(_)) {
            let to_json = self.get_member(&value, &PropertyKey::well_known("toJSON").expect("well-known name"), module)?;
            if to_json.is_callable() {
                value = self.invoke(
                    &to_json,
                    value.clone(),
                    &[Value::string(&key.display(&self.heap))],
                    module,
                )?;
            }
        }
        if let Some(replacer) = replacer_fn {
            value = self.invoke(
                replacer,
                holder.clone(),
                &[Value::string(&key.display(&self.heap)), value.clone()],
                module,
            )?;
        }
        // Boxed primitives serialize as the primitive they wrap.
        let wrapper_kind = match &value {
            Value::Object(obj_ref) => Some(obj_ref.borrow().kind()),
            _ => None,
        };
        // Boxed primitives: the spec asks for `ToNumber` / `ToString` (which run
        // user `valueOf` / `toString`), except for `[[BooleanData]]` where the
        // internal slot is read directly.
        match wrapper_kind {
            Some(ObjectKind::Number) => {
                let primitive = self.to_primitive(&value, "number", module)?;
                value = Value::Number(primitive.to_number());
            }
            Some(ObjectKind::String) => {
                let primitive = self.to_primitive(&value, "string", module)?;
                value = Value::string(&primitive.to_js_string());
            }
            Some(ObjectKind::Boolean) => value = Value::Bool(value.to_number() != 0.0),
            _ => {}
        }

        match &value {
            Value::Null => Ok(Some("null".to_string())),
            Value::Bool(b) => Ok(Some(if *b { "true" } else { "false" }.to_string())),
            Value::String(s) => {
                let mut out = String::new();
                crate::builtins::quote_json_string(s, &mut out);
                Ok(Some(out))
            }
            Value::Number(n) => Ok(Some(crate::builtins::json_number(*n))),
            // A function is not serializable, even when boxed as an object.
            Value::Object(obj_ref) if obj_ref.borrow().kind() == ObjectKind::Function => Ok(None),
            Value::Object(_) => {
                if self.is_array_including_proxies(&value, module)? {
                    self.json_serialize_array(
                        &value,
                        gap,
                        replacer_fn,
                        property_list,
                        indent,
                        stack,
                        module,
                    )
                } else {
                    self.json_serialize_object(
                        &value,
                        gap,
                        replacer_fn,
                        property_list,
                        indent,
                        stack,
                        module,
                    )
                }
            }
            // `undefined`, functions and symbols.
            _ => Ok(None),
        }
    }

    /// `SerializeJSONObject` (ES 25.5.2.4).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn json_serialize_object(
        &mut self,
        value: &Value,
        gap: &str,
        replacer_fn: &Option<Value>,
        property_list: &Option<Vec<String>>,
        indent: &mut String,
        stack: &mut Vec<Value>,
        module: &Module,
    ) -> Result<Option<String>, RuntimeError> {
        if stack.iter().any(|v| v.strict_eq(value)) {
            return Err(RuntimeError::TypeError(
                "Converting circular structure to JSON".to_string(),
            ));
        }
        stack.push(value.clone());
        let stepback = indent.clone();
        indent.push_str(gap);
        let inner = indent.clone();

        // 显式 replacer 列表给的是名字；没有列表时用对象的（键, 名字）对 ——
        // 键直接用于查值，名字只用于输出。
        let keys: Vec<(PropertyKey, String)> = match property_list {
            Some(list) => list
                .iter()
                .map(|name| (PropertyKey::intern(&mut self.heap, name), name.clone()))
                .collect(),
            None => self.json_enumerable_keys(value, module)?,
        };
        let mut partial = Vec::new();
        for (key, name) in keys {
            if let Some(serialized) = self.json_serialize_property(
                &key,
                value,
                gap,
                replacer_fn,
                property_list,
                indent,
                stack,
                module,
            )? {
                let mut quoted = String::new();
                crate::builtins::quote_json_string(&name, &mut quoted);
                let colon = if gap.is_empty() { ":" } else { ": " };
                partial.push(format!("{quoted}{colon}{serialized}"));
            }
        }
        stack.pop();
        *indent = stepback.clone();
        Ok(Some(finalize_json(partial, gap, &inner, &stepback, '{', '}')))
    }

    /// `SerializeJSONArray` (ES 25.5.2.5).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn json_serialize_array(
        &mut self,
        value: &Value,
        gap: &str,
        replacer_fn: &Option<Value>,
        property_list: &Option<Vec<String>>,
        indent: &mut String,
        stack: &mut Vec<Value>,
        module: &Module,
    ) -> Result<Option<String>, RuntimeError> {
        if stack.iter().any(|v| v.strict_eq(value)) {
            return Err(RuntimeError::TypeError(
                "Converting circular structure to JSON".to_string(),
            ));
        }
        stack.push(value.clone());
        let stepback = indent.clone();
        indent.push_str(gap);
        let inner = indent.clone();

        let len = self.json_array_like_elements(value, module)?.len();
        let mut partial = Vec::new();
        for index in 0..len {
            let key = PropertyKey::element(&mut self.heap, index as u64);
            let serialized = self.json_serialize_property(
                &key,
                value,
                gap,
                replacer_fn,
                property_list,
                indent,
                stack,
                module,
            )?;
            partial.push(serialized.unwrap_or_else(|| "null".to_string()));
        }
        stack.pop();
        *indent = stepback.clone();
        Ok(Some(finalize_json(partial, gap, &inner, &stepback, '[', ']')))
    }

    /// ES 25.5.1 `JSON.parse(text[, reviver])`.
    pub(crate) fn json_parse_full(
        &mut self,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let text_value = args.first().cloned().unwrap_or(Value::Undefined);
        // `ToString(text)`: a symbol has no string form (7.1.17 step 2), and
        // objects convert through `ToPrimitive("string")`, so a user `toString`
        // runs (and can throw).
        if matches!(text_value, Value::Symbol(_)) {
            return Err(RuntimeError::TypeError(
                "Cannot convert a Symbol value to a string".to_string(),
            ));
        }
        let primitive = self.to_primitive(&text_value, "string", module)?;
        let text = primitive.to_js_string();
        let parsed = crate::builtins::json_parse(&mut self.heap, &text)?;

        let reviver = args.get(1).cloned().unwrap_or(Value::Undefined);
        if !reviver.is_callable() {
            return Ok(parsed);
        }

        let mut holder = crate::vm::object::OrdinaryObject::new();
        if let Some(proto) = crate::builtins::wrapper_prototype(&self.heap, "Object") {
            holder.set_prototype(Some(proto));
        }
        let key = PropertyKey::intern(&mut self.heap, "");
        let _ = holder.define_property(&mut self.heap, key,
            crate::vm::property::PropertyDescriptor::data_descriptor(parsed),
        );
        let holder = Value::Object(self.heap.alloc(Object::Ordinary(holder)));
        let root_key = PropertyKey::intern(&mut self.heap, "");
        self.json_internalize(&holder, &root_key, &reviver, module)
    }

    /// `InternalizeJSONProperty` (ES 25.5.1.1): walk bottom-up, letting the
    /// reviver replace or delete each property.
    pub(crate) fn json_internalize(
        &mut self,
        holder: &Value,
        name: &PropertyKey,
        reviver: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // 宿主侧入根：`holder` 与 `value` 都跨下面的 `self.invoke(reviver, …)`
        // 存活，而 reviver 是用户函数 ⇒ 必须登记（否则被回收 ⇒ 测试
        // `json::parse_reviver_walks_bottom_up` 在 GC stress 下输出错位）。
        let _root_holder = self.root(holder);
        let value = self.get_member(holder, name, module)?;
        let _root_value = self.root(&value);
        if matches!(&value, Value::Object(_)) {
            // ES IsArray 要看穿 Proxy（`Array.isArray(new Proxy([], {}))`）。
            let is_array = self.is_array_including_proxies(&value, module)?;
            let keys: Vec<(PropertyKey, bool)> = if is_array {
                // `length` 是真 `[[Get]]`（Proxy 的 get trap 可抛 / 可 coercion）。
                let length_key = PropertyKey::well_known("length").expect("well-known name");
                let length_val = self.get_member(&value, &length_key, module)?;
                let len = crate::builtins::to_number_throwing(&length_val)?;
                let len = if len.is_nan() || len <= 0.0 {
                    0
                } else if len >= usize::MAX as f64 {
                    usize::MAX
                } else {
                    len as usize
                };
                (0..len)
                    .map(|i| (PropertyKey::element(&mut self.heap, i as u64), true))
                    .collect()
            } else {
                // OwnPropertyKeys 必须走 Proxy 的 ownKeys trap。
                let owned = match self.proxy_static_trap("Reflect.ownKeys", &[value.clone()], module)? {
                    Some(result) => result,
                    None => {
                        let obj_ref = match &value {
                            Value::Object(o) => o,
                            _ => unreachable!(),
                        };
                        let keys = obj_ref.borrow().own_keys();
                        Value::Object(self.heap.alloc(Object::Array(
                            crate::vm::object::ArrayObject::from_vec(
                                keys
                                    .into_iter()
                                    .map(|key| match key {
                                        PropertyKey::Str(atom) => {
                                            let text = self.heap.resolve(atom).to_string();
                                            Value::string(&text)
                                        }
                                        PropertyKey::Symbol(id) => {
                                            crate::builtins::symbol_value_by_id(id)
                                        }
                                        PropertyKey::Index(i) => Value::string(&i.to_string()),
                                    })
                                    .collect(),
                            ),
                        )))
                    }
                };
                let items = self.array_like_elements(&owned).unwrap_or_default();
                let mut out = Vec::new();
                for item in items {
                    let key = match item {
                        Value::String(text) => PropertyKey::intern(&mut self.heap, &text),
                        Value::Symbol(sym) => PropertyKey::Symbol(sym.id),
                        _ => continue,
                    };
                    let key_value = match &key {
                        PropertyKey::Str(atom) => {
                            let text = self.heap.resolve(*atom).to_string();
                            Value::string(&text)
                        }
                        PropertyKey::Symbol(id) => crate::builtins::symbol_value_by_id(*id),
                        PropertyKey::Index(i) => Value::string(&i.to_string()),
                    };
                    // enumerable 要在任何 reviver 调用**之前**快照：前面的回调
                    // 可能已经删掉了后面的属性，那时仍要按原始清单访问。
                    let enumerable = if let Some(desc) = self.proxy_static_trap(
                        "Reflect.getOwnPropertyDescriptor",
                        &[value.clone(), key_value],
                        module,
                    )? {
                        let enumerable_key = PropertyKey::intern(&mut self.heap, "enumerable");
                        self.get_member(&desc, &enumerable_key, module)?.to_boolean()
                    } else if let Value::Object(obj_ref) = &value {
                        obj_ref.borrow().property_get(&key).map(|d| d.enumerable).unwrap_or(false)
                    } else {
                        false
                    };
                    out.push((key, enumerable));
                }
                out
            };
            for (key, enumerable) in keys {
                if !enumerable {
                    continue;
                }
                let key_value = match &key {
                    PropertyKey::Str(atom) => {
                        let text = self.heap.resolve(*atom).to_string();
                        Value::string(&text)
                    }
                    PropertyKey::Symbol(id) => crate::builtins::symbol_value_by_id(*id),
                    PropertyKey::Index(i) => Value::string(&i.to_string()),
                };
                let new_element = self.json_internalize(&value, &key, reviver, module)?;
                if matches!(new_element, Value::Undefined) {
                    self.delete_member(&value, &key, module)?;
                } else {
                    // CreateDataProperty：Proxy 走 defineProperty trap；普通对象
                    // 的失败（如不可配置属性）按规范忽略。
                    let mut desc = crate::vm::object::OrdinaryObject::new();
                    for (name, field) in [
                        ("value", new_element.clone()),
                        ("writable", Value::Bool(true)),
                        ("enumerable", Value::Bool(true)),
                        ("configurable", Value::Bool(true)),
                    ] {
                        let field_key = PropertyKey::intern(&mut self.heap, name);
                        let _ = desc.define_property(
                            &mut self.heap,
                            field_key,
                            crate::vm::property::PropertyDescriptor::data_descriptor(field),
                        );
                    }
                    let desc_val = Value::Object(self.heap.alloc(Object::Ordinary(desc)));
                    let trap_result = self.proxy_static_trap(
                        "Reflect.defineProperty",
                        &[value.clone(), key_value, desc_val],
                        module,
                    )?;
                    if trap_result.is_none() {
                        if let Value::Object(obj_ref) = &value {
                            let _ = obj_ref.borrow_mut().define_property(
                                &mut self.heap,
                                key,
                                crate::vm::property::PropertyDescriptor::data_descriptor(new_element),
                            );
                        }
                    }
                }
            }
        }
        self.invoke(
            reviver,
            holder.clone(),
            &[Value::string(&name.display(&self.heap)), value],
            module,
        )
    }

    /// ES 19.1.3.6 `Object.prototype.toString`.
    ///
    /// A string-valued `Symbol.toStringTag` takes precedence over the built-in
    /// class tag (`[object Array]`, `[object Function]`, …). Non-string tags are
    /// ignored, as the spec requires.
    pub(crate) fn object_prototype_to_string(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if !matches!(this, Value::Undefined | Value::Null) {
            let tag = self.get_member(
                this,
                &crate::builtins::to_string_tag_symbol_key(),
                module,
            )?;
            if !tag.is_undefined() {
                // ES 19.1.3.6：@@toStringTag 存在但不是字符串时，忽略它；
                // 对生成器这类内建，规范/测试期望回退到 "[object Object]"。
                let tag = match tag {
                    Value::String(tag) => tag.as_str().to_string(),
                    _ => "Object".to_string(),
                };
                return Ok(Value::string(&format!("[object {tag}]")));
            }
        }
        crate::builtins::object_prototype_to_string(this, args)
    }


    pub(crate) fn run_instruction(&mut self, inst: &Instr, module: &Module) -> Result<(), RuntimeError> {
        // 按**命名字段**解构，而不是"从 3 个槽位里按下标取"（旧编码的形状）。
        // `match *inst` 而非 `match inst`：`Instr` 是 Copy，按值匹配后每个绑定都是
        // `Operand` 而不是 `&Operand`，于是 arm 体里原来的表达式不用改类型。
        // 分组 arm（`A | B`）用位置别名 `a0/a1/a2`，因为 or-模式要求各分支绑定同名，
        // 而 `IndexGet { index }` 与 `PropGet { property }` 的字段名并不相同。
        // 分派：`run_instruction` 只剩这一张表 —— 每条指令在这里**一次性**定位到
        // 自己的 `run_<group>`（一次跳转表命中 + 一次调用），而不是挨个问 17 个组
        // "这条归你吗"。后者写起来更省事，但实测解释器吞吐 -17%。
        //
        // 表是穷尽的（漏一条就编译不过），而它与各组 arm 的对应关系是从 arm 头
        // 反推出来的（90 条不重不漏），不是手抄的。
        //
        // 组函数返回 `true` 表示"这条指令归我"：组内的 `return Ok(true)` 就是原来
        // 的 `return Ok(())`；而不 return 的分支落到组末尾的 `jump_offset(1)`，
        // 与搬移前落到 `match` 之后的行为一致。
        let handled = match *inst {
            Instr::PrologueEnd { .. } | Instr::Yield { .. } |
              Instr::Await { .. } => self.run_suspend(inst, module)?,
            Instr::Call { .. } | Instr::CallEx { .. } => self.run_call(inst, module)?,
            Instr::Jump { .. } | Instr::DelayedJump { .. } | Instr::BrIf { .. } => self.run_jump(inst, module)?,
            Instr::Mov { .. } | Instr::Push { .. } | Instr::Pop { .. } | Instr::AddC { .. } | Instr::SubC { .. } => self.run_stack(inst, module)?,
            Instr::LoadConst { .. } | Instr::MakeRegExp { .. } | Instr::DeclareLexical { .. } |
              Instr::InitLexical { .. } | Instr::SetFunctionName { .. }
              | Instr::SetFunctionNamePrefixed { .. } | Instr::LoadEnv { .. } => self.run_load(inst, module)?,
            Instr::Addx { .. } | Instr::Subx { .. } | Instr::Mulx { .. } | Instr::Divx { .. } |
              Instr::Remx { .. } | Instr::Pow { .. } | Instr::Not { .. } |
              Instr::BitNot { .. } | Instr::BitAnd { .. } | Instr::BitOr { .. } |
              Instr::BitXor { .. } | Instr::Shl { .. } | Instr::Shr { .. } |
              Instr::UShr { .. } | Instr::Neg { .. } => self.run_arith(inst, module)?,
            Instr::And { .. } | Instr::Or { .. } | Instr::Greater { .. } |
              Instr::GreaterEqual { .. } | Instr::Less { .. } | Instr::LessEqual { .. } |
              Instr::Equal { .. } | Instr::NotEqual { .. } | Instr::StrictEqual { .. } |
              Instr::StrictNotEqual { .. } => self.run_compare(inst, module)?,
            Instr::TypeOf { .. } | Instr::TypeOfEnv { .. } | Instr::InstanceOf { .. } | Instr::In { .. } => self.run_type(inst, module)?,
            Instr::DelegateOpen { .. } | Instr::DelegateClose { .. } | Instr::MakeIter { .. } |
              Instr::IterNext { .. } | Instr::IterClose { .. } |
              Instr::RequireObjectCoercible { .. } | Instr::MakeRest { .. } => self.run_iteration(inst, module)?,
            Instr::CallSpread { .. } | Instr::CallSuperSpread { .. } | Instr::NewSpread { .. } => self.run_call_spread(inst, module)?,
            Instr::ToString { .. } | Instr::ToNumber { .. } => self.run_convert(inst, module)?,
            Instr::MakeArray { .. } | Instr::ArrayPushSpread { .. } | Instr::MarkHole { .. } |
              Instr::ArrayPush { .. } | Instr::MakeTemplate { .. } => self.run_array(inst, module)?,
            Instr::MakeObject { .. } | Instr::IndexGet { .. } | Instr::PropGet { .. } |
              Instr::IndexSet { .. } | Instr::DefineOwn { .. } | Instr::PropSet { .. } | Instr::IndexDelete { .. } |
              Instr::PropDelete { .. } | Instr::Arguments { .. } | Instr::StoreEnv { .. } |
              Instr::CallMethod { .. } => self.run_object(inst, module)?,
            Instr::Try { .. } | Instr::EndTry { .. } | Instr::ThrowExc { .. } | Instr::LoadException { .. } => self.run_exception(inst, module)?,
            Instr::CreateClosure { .. } | Instr::New { .. } => self.run_construct(inst, module)?,
            Instr::LoadThis { .. } | Instr::LoadNewTarget { .. } |
              Instr::LoadCurrentFunction { .. } | Instr::MakeFuncObj { .. } |
              Instr::MakeArrowFuncObj { .. } | Instr::MakeCell { .. } | Instr::PopEnvCell { .. } |
              Instr::DeclareGlobalVar { .. } | Instr::ClosureVar { .. } | Instr::CallNative { .. } => self.run_function(inst, module)?,
            Instr::Halt { .. } | Instr::Ret { .. } | Instr::ResumeExc { .. } => self.run_halt(inst, module)?,
        };
        if !handled {
            // 两处写法漂了才会到这里：兜底成"空操作 + 前进一步"，不静默改语义。
            self.state.jump_offset(1);
        }
        Ok(())
    }

    /// `PrologueEnd`/`Yield`/`Await`
    pub(crate) fn run_suspend(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // `yield expr`: suspend the enclosing generator. The frame stays on
            // the value stack; `generator_next` lifts it out before rewinding
            // `rsp`. Jumping past the last instruction ends the nested `step`
            // loop the resumer is driving, exactly as a `Ret` to the sentinel
            // return address would.
            Instr::PrologueEnd {  } => {
                // Only reached while `create_generator` runs the parameter
                // prologue: on any later resume the instruction is already behind
                // the frame's pc. Parking mirrors `Yield` exactly — the frame is
                // what `run_generator_frame` snapshots — but no value is reported:
                // the generator is still `suspendedStart`, and its first `next()`
                // continues right after this instruction.
                if self.running_generator_prologue {
                    self.generator_yielded = Some(Value::Undefined);
                    self.generator_yield_pc = self.state.pc();
                    self.state.jump(module.instructions.len());
                }
            }
            Instr::Yield { value, .. } => {
                // `-1` is the "no operand" marker emitted for a bare `yield`
                // (codegen has nothing to point at, but the field is not
                // optional — P0b turns this into `Option<Operand>`).
                let value = match value {
                    Operand::Immd(-1) => Value::Undefined,
                    src => self.get_value(src)?,
                };
                // `yield expr` evaluates to the value the resumer supplied.
                self.generator_yielded = Some(value);
                self.generator_yield_pc = self.state.pc();
                self.state.jump(module.instructions.len());
            }
            Instr::Await { dst, src } => {
                // Same `-1` marker as `Yield`: a bare `await` has nothing to
                // await, so the operand carries the "absent" marker.
                let value = match src {
                    Operand::Immd(-1) => Value::Undefined,
                    src => self.get_value(src)?,
                };
                let awaited = self.await_value(value, module)?;
                self.set_value(dst, awaited)?;
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `Call`/`CallEx`
    pub(crate) fn run_call(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Control Flow =====
            Instr::Call { func, argc } => {
                let func_id = immd(&func, "Call func")?;
                // The argument count is its own operand (see `CodeGen::gen_call`).
                let arg_count = immd(&argc, "Call argc")? as usize;
                // An `async` function answers a promise. Route it through
                // `invoke`, which drives the body and wraps its outcome, instead
                // of entering the frame directly.
                if self
                    .async_of(&Value::Function(func_id as u32), module)
                    .is_some()
                {
                    // 不再切 `rbp`：`collect_call_args` 已经改成 `rsp` 相对（第 1 步），
                    // 而 `invoke` 内部开帧由 `open_frame` 负责 —— 这条路径根本不开帧。
                    let args = self.collect_call_args(arg_count)?;
                    let result = self.invoke(
                        &Value::Function(func_id as u32),
                        Value::Undefined,
                        &args,
                        module,
                    )?;
                    self.state.set_register(Register::Rv, result)?;
                    self.state.jump_offset(1);
                    return Ok(true);
                }
                match module.entry_pc(func_id as u32) {
                    Some(location) => {
                        self.state.enter_frame()?;
                        let callee_func = self.materialize_function(func_id as u32);
                        let closure_depth = self.state.closure_var_stack.len();
                        let seh_depth = self.state.seh_stack.len();
                        // 调用点自己把**调用方**的 pc 推进一步（以前由 `Ret` 的 jump(return_pc) 做）。
                        self.state.jump_offset(1);
                                                                        self.state.note_frame(FrameBirth {
                            pc: location,
                            func: callee_func,
                            this: Value::Undefined,
                            this_state: THIS_NONE,
                            argc: arg_count,
                            construct: false,
                            new_target: Value::Undefined,
                            closure_depth,
                            seh_depth,
                        });
                        return Ok(true);
                    }
                    None => {
                        return Err(RuntimeError::ReferenceError(format!(
                            "undefined function: {func_id}"
                        )));
                    }
                }
            }
            Instr::CallEx { callee, argc } => {
                let arg_count = immd(&argc, "CallEx argc")? as usize;
                // Operands are read with the *caller's* frame pointer still in
                // place: a stack-slot operand would otherwise resolve inside the
                // callee's frame. The frame switch happens once they are read.
                let callee = self.get_value(callee)?;
                // 不再"调用前切换 rbp" —— 切换是 `open_frame` 的事（只有真正开帧的路径才需要）。
                // 统一入口（P1-2c）：代理 / 原生 / 字节码（生成器 / async / 开帧）
                // 的分支只有一份；`this` 由这里给 —— 普通调用是 `undefined`，
                // 方法调用要给对象（`CallMethod` 走同一个入口，只是 `this` 不同）。
                // 调用点自己把**调用方**的 pc 推进一步（以前由 `Ret` 的 jump(return_pc) 做）。
                self.state.jump_offset(1);
                match self.enter_call(
                    &callee,
                    Value::Undefined,
                    CallArgs::OnStack(arg_count),
                    Register::Rv,
                    module,
                )? {
                    // 帧已压好：接着跑被调方（不递归 —— 普通调用没有额外开销）。
                    Control::Entered => return Ok(true),
                    // 结果已写进 `Rv`；收尾照跑（见 `CallMethod` 那条同名注释）。
                    Control::Done => return Ok(true),
                }
            }
            // 本组每一条分支都自己决定 pc（调用点自己推进），所以没有"落到组末尾"
            // 的分支 —— match 各臂全部分歧，它就是函数的尾表达式。
            _ => return Ok(false),
        }
    }

    /// `Jump`/`DelayedJump`/`BrIf`
    pub(crate) fn run_jump(&mut self, inst: &Instr, _module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            Instr::Jump { offset } => {
                let offset = pc_immd(offset.try_immd(), "Jump offset")?;
                self.state.jump_offset(offset);
                return Ok(true);
            }
            Instr::DelayedJump { target, seh_depth } => {
                let offset = pc_immd(target.try_immd(), "DelayedJump target")?;
                // 坏字节码里出现负深度时不要 `as usize` 变成一个巨型循环。
                let seh_depth = immd(&seh_depth, "DelayedJump seh depth")?.max(0) as usize;

                // Check if we need to execute any finally blocks
                let mut finally_to_execute = None;
                let stack_len = self.state.seh_stack.len();
                // 扫描范围同样限定在**本帧**的记录里（调用方的区域不归这个
                // break/continue 管），与 `Ret` 的尾声同一条界限。
                let frame_seh_depth = self.state.frames.last().map_or(0, |f| f.seh_depth);
                let start_idx = stack_len.saturating_sub(seh_depth).max(frame_seh_depth);

                // Innermost first, for the same reason as `Opcode::Ret`: the
                // epilogue can only finish the record on top of the stack.
                for idx in (start_idx..stack_len).rev() {
                    if let Some(record) = self.state.seh_stack.get(idx) {
                        if record.finally_pc != 0 && !record.in_finally {
                            finally_to_execute = Some((idx, record.finally_pc));
                            break;
                        }
                    }
                }

                if let Some((idx, finally_pc)) = finally_to_execute {
                    // Mark the record as in_finally and set delayed jump target
                    if let Some(record) = self.state.seh_stack.get_mut(idx) {
                        record.in_finally = true;
                        record.delayed_jump_target = Some(offset);
                        // break/continue 也是受保护体的一种正常完成 ⇒ catch 的
                        // 机会用掉了（同上：finally 体里抛出的异常向外传播）。
                        record.catch_closed = true;
                    }
                    self.state.jump(finally_pc);
                    return Ok(true);
                }

                // No `finally` to run anywhere on the way out: leave the frames
                // being unwound and land on the trampoline directly.
                //
                // The operand is an **absolute** PC — codegen patches it from the
                // block map precisely because `ResumeExc` (the finally path)
                // reads the same value as an address. Jumping *relative* here
                // landed past the last instruction and silently dropped
                // everything left in the program; that was
                // `for (x of y) { try { break; } catch (e) {} }`.
                for _ in 0..seh_depth {
                    self.state.seh_stack.pop();
                }
                self.state.jump(offset.max(0) as usize);
                return Ok(true);
            }
            Instr::BrIf { condition, true_target, false_target } => {
                let cond = self.get_value(condition)?;
                let b = cond.to_boolean();
                let offset = if b {
                    pc_immd(true_target.try_immd(), "BrIf true target")?
                } else {
                    pc_immd(false_target.try_immd(), "BrIf false target")?
                };
                self.state.jump_offset(offset);
                return Ok(true);
            }
            // Opcode::Ret is handled directly in run()
            // 跳转组的每条分支都自己设置 pc，同样没有落到组末尾的分支。
            _ => return Ok(false),
        }
    }

    /// `Mov`/`Push`/`Pop`/`AddC`/`SubC`
    pub(crate) fn run_stack(&mut self, inst: &Instr, _module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Stack / Register Manipulation =====
            Instr::Mov { dst, src } => {
                let value = self.get_value(src)?;
                self.set_value(dst, value)?;
            }
            Instr::Push { src } => {
                let value = self.get_value(src)?;
                self.state.push(value)?;
            }
            Instr::Pop { dst } => {
                let value = self.state.pop()?;
                self.set_value(dst, value)?;
            }
            Instr::AddC { dst, src, value } => match (dst, src) {
                (Operand::Register(Register::Rsp), Operand::Register(Register::Rsp)) => {
                    self.state.rsp += immd(&value, "AddC value")? as usize;
                }
                _ => {
                    return Err(RuntimeError::TypeError(format!(
                        "unsupported AddC operands: {inst}"
                    )));
                }
            },
            Instr::SubC { dst, src, value } => match (dst, src) {
                (Operand::Register(Register::Rsp), Operand::Register(Register::Rsp)) => {
                    self.state.rsp -= immd(&value, "SubC value")? as usize;
                }
                _ => {
                    return Err(RuntimeError::TypeError(format!(
                        "unsupported SubC operands: {inst}"
                    )));
                }
            },
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `LoadConst`/`MakeRegExp`/`DeclareLexical`/`InitLexical`/`SetFunctionName`/`LoadEnv`
    pub(crate) fn run_load(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Load Instructions =====
            Instr::LoadConst { dst, index } => {
                let const_index = immd(&index, "LoadConst index")?;
                let value = Self::from_constant(constant_at(module, const_index, "LoadConst index")?);
                self.set_value(dst, value)?;
            }
            Instr::MakeRegExp { dst, source, flags } => {
                let source = match constant_at(module, immd(&source, "MakeRegExp source")?, "MakeRegExp source")? {
                    Constant::String(v) => v.to_string(),
                };
                let flags = match constant_at(module, immd(&flags, "MakeRegExp flags")?, "MakeRegExp flags")? {
                    Constant::String(v) => v.to_string(),
                };
                let proto = Some(Value::Object(self.builtins.regexp_prototype));
                let value = crate::builtins::regexp_construct_value(
                    &mut self.heap,
                    &[Value::string(&source), Value::string(&flags)],
                    proto,
                )?;
                self.set_value(dst, value)?;
            }
            Instr::DeclareLexical { name } => {
                let name_index = immd(&name, "DeclareLexical name")?;
                let name = match constant_at(module, name_index, "DeclareLexical name")? {
                    Constant::String(s) => s.as_str().to_string(),
                };
                // Idempotent, and never overwrites a value: the declaration that
                // follows is what initializes it.
                self.state.script_env.entry(name).or_insert(None);
            }
            Instr::InitLexical { name, value } => {
                let name_index = immd(&name, "InitLexical name")?;
                let name = match constant_at(module, name_index, "InitLexical name")? {
                    Constant::String(s) => s.as_str().to_string(),
                };
                let value = self.get_value(value)?;
                // Ends the dead zone. This is the declaration's own write, so it
                // is allowed even though a plain `StoreEnv` to an uninitialized
                // binding would throw.
                //
                // A captured lexical has the same two states — its cell starts
                // uninitialized (`MakeCell`), and this is the one write that
                // fills it in.
                if let Some(cell) = self.state.env_cell(&name) {
                    *cell.borrow_mut() = Some(value);
                } else {
                    self.state.script_env.insert(name, Some(value));
                }
            }
            Instr::SetFunctionName { func, name } => {
                let func = self.get_value(func)?;
                let name = self.get_value(name)?;
                // ES SetFunctionName: 字符串键直接用，Symbol 键用 `[description]`
                //（`Symbol()` 得到 `[]`），这正是计算属性名推导函数 name 的形状。
                let inferred = match &name {
                    Value::String(text) => Some(text.to_string()),
                    Value::Symbol(sym) => sym
                        .description
                        .as_ref()
                        .map(|desc| format!("[{desc}]")),
                    _ => None,
                };
                if let Some(text) = inferred {
                    self.set_function_name(&func, &text);
                }
            }
            Instr::SetFunctionNamePrefixed {
                func,
                name,
                prefix,
            } => {
                let func = self.get_value(func)?;
                let name = self.get_value(name)?;
                let prefix_index = immd(&prefix, "SetFunctionNamePrefixed prefix")?;
                let prefix = match constant_at(
                    module,
                    prefix_index,
                    "SetFunctionNamePrefixed prefix",
                )? {
                    Constant::String(s) => s.as_str().to_string(),
                };
                let inferred = match &name {
                    Value::String(text) => Some(format!("{prefix}{text}")),
                    Value::Symbol(sym) => Some(match &sym.description {
                        Some(desc) => format!("{prefix}[{desc}]"),
                        None => prefix,
                    }),
                    _ => None,
                };
                if let Some(text) = inferred {
                    self.set_function_name(&func, &text);
                }
            }
            Instr::LoadEnv { dst, name } => {
                let name_index = immd(&name, "LoadEnv name")?;
                let name = constant_at(module, name_index, "LoadEnv name")?;
                match name {
                    Constant::String(name) => {
                        match self.state.resolve_env_name(name.as_str())? {
                            Some(value) => {
                                self.set_value(dst, value)?;
                            }
                            None => {
                                // 走全局对象的 [[Get]]：accessor / Proxy / 原型链
                                // 必须生效，不能只读 descriptor.value。
                                match self.get_global_binding(name.as_str(), module)? {
                                    Some(value) => {
                                        self.set_value(dst, value)?;
                                    }
                                    None => {
                                        return Err(RuntimeError::ReferenceError(format!(
                                            "undefined variable: {name}"
                                        )));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `Addx`/`Subx`/`Mulx`/`Divx`/`Remx`/`Pow`/`Not`/`BitNot`/`BitAnd`/`Shl`/`Neg`
    pub(crate) fn run_arith(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Arithmetic =====
            Instr::Addx { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                // ES `Add`: ToPrimitive both operands, then string-concat if either
                // is a string, otherwise numeric addition.
                let lprim = self.to_primitive(&lhs, "default", module)?;
                let rprim = self.to_primitive(&rhs, "default", module)?;
                // Symbol 在两个分支里都是 TypeError：隐式 `ToString(Symbol)`
                // 不行（只有显式 `String(sym)` 可以），`ToNumeric(Symbol)` 也不行。
                let has_symbol = matches!(lprim, Value::Symbol(_)) || matches!(rprim, Value::Symbol(_));
                let value = if lprim.is_string() || rprim.is_string() {
                    if has_symbol {
                        return Err(RuntimeError::TypeError(
                            "Cannot convert a Symbol value to a string".to_string(),
                        ));
                    }
                    Value::String(Rc::new(format!(
                        "{}{}",
                        lprim.to_js_string(),
                        rprim.to_js_string()
                    )))
                } else if has_symbol {
                    return Err(RuntimeError::TypeError(
                        "Cannot convert a Symbol value to a number".to_string(),
                    ));
                } else {
                    Value::Number(lprim.to_number() + rprim.to_number())
                };
                self.set_value(dst, value)?;
            }
            Instr::Subx { dst, lhs, rhs } => {
                // ToNumeric（含 ToPrimitive 与 Symbol 检查）在 `to_numeric` 里。
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let lnum = self.to_numeric(&lhs, module)?;
                let rnum = self.to_numeric(&rhs, module)?;
                self.set_value(dst, Value::Number(lnum - rnum))?;
            }
            Instr::Mulx { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let lnum = self.to_numeric(&lhs, module)?;
                let rnum = self.to_numeric(&rhs, module)?;
                self.set_value(dst, Value::Number(lnum * rnum))?;
            }
            Instr::Divx { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let lnum = self.to_numeric(&lhs, module)?;
                let rnum = self.to_numeric(&rhs, module)?;
                self.set_value(dst, Value::Number(lnum / rnum))?;
            }
            Instr::Remx { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let lnum = self.to_numeric(&lhs, module)?;
                let rnum = self.to_numeric(&rhs, module)?;
                self.set_value(dst, Value::Number(lnum % rnum))?;
            }
            Instr::Pow { dst, lhs, rhs } => {
                // ES `ExponentiationExpression`: ToNumeric on both operands,
                // then `**`. Like the other arithmetic opcodes this does not
                // model the BigInt case (the engine has no BigInt).
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let lnum = self.to_numeric(&lhs, module)?;
                let rnum = self.to_numeric(&rhs, module)?;
                self.set_value(dst, Value::Number(lnum.powf(rnum)))?;
            }

            // ===== Unary =====
            Instr::Not { dst, src } => {
                let value = self.get_value(src)?;
                let result = Value::Bool(!value.to_boolean());
                self.set_value(dst, result)?;
            }
            Instr::BitNot { dst, src } => {
                // Bitwise NOT: convert to 32-bit signed integer, flip bits
                let value = self.get_value(src)?;
                let num = to_int32(self.to_numeric(&value, module)?);
                let result = Value::Number((!num) as f64);
                self.set_value(dst, result)?;
            }
            Instr::BitAnd { dst: a0, lhs: a1, rhs: a2 }
              | Instr::BitOr { dst: a0, lhs: a1, rhs: a2 }
              | Instr::BitXor { dst: a0, lhs: a1, rhs: a2 } => {
                let opcode = inst.opcode();
                let lhs = self.get_value(a1)?;
                let rhs = self.get_value(a2)?;
                // 同 `>>>`：位运算的 ToNumeric 也要先做 ToPrimitive，并拒绝 Symbol。
                let a = to_int32(self.to_numeric(&lhs, module)?);
                let b = to_int32(self.to_numeric(&rhs, module)?);
                let result = match opcode {
                    Opcode::BitAnd => a & b,
                    Opcode::BitOr => a | b,
                    _ => a ^ b,
                };
                self.set_value(a0, Value::Number(result as f64))?;
            }
            Instr::Shl { dst: a0, lhs: a1, rhs: a2 }
              | Instr::Shr { dst: a0, lhs: a1, rhs: a2 }
              | Instr::UShr { dst: a0, lhs: a1, rhs: a2 } => {
                let opcode = inst.opcode();
                let lhs = self.get_value(a1)?;
                let rhs = self.get_value(a2)?;
                // ToNumeric：对象操作数（`{valueOf(){return -4}} >>> 1`）必须先跑
                // valueOf，Symbol 必须抛 TypeError。
                let lnum = self.to_numeric(&lhs, module)?;
                let rnum = self.to_numeric(&rhs, module)?;
                let shift_count = (to_uint32(rnum) & 0x1F) as u32;
                let result = match opcode {
                    Opcode::Shl => to_int32(lnum).wrapping_shl(shift_count) as f64,
                    // `>>` 是**算术**右移（保留符号位）。
                    Opcode::Shr => to_int32(lnum).wrapping_shr(shift_count) as f64,
                    // `>>>` 的结果是 **u32**：`-1 >>> 0` 是 4294967295，不是 -1。
                    // 以前这里 `as i32` 把它折回有符号，整条无符号右移语义都错了。
                    _ => to_uint32(lnum).wrapping_shr(shift_count) as f64,
                };
                self.set_value(a0, Value::Number(result))?;
            }
            Instr::Neg { dst, src } => {
                // 一元 `-` 是 ToNumeric（先 ToPrimitive）：`-{valueOf(){return 2}}`
                // 是 -2，而不是 NaN。
                let value = self.get_value(src)?;
                let num = self.to_numeric(&value, module)?;
                self.set_value(dst, Value::Number(-num))?;
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `And`/`Or`/`Greater`/`GreaterEqual`/`Less`/`LessEqual`/`Equal`/`NotEqual`/`StrictEqual`/`StrictNotEqual`
    pub(crate) fn run_compare(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Logical =====
            Instr::And { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                // JS logical AND: returns first falsy or last value
                let value = if !lhs.to_boolean() { lhs } else { rhs };
                self.set_value(dst, value)?;
            }
            Instr::Or { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                // JS logical OR: returns first truthy or last value
                let value = if lhs.to_boolean() { lhs } else { rhs };
                self.set_value(dst, value)?;
            }

            // ===== Comparison =====
            // js_abstract_relational(x, y) returns x < y
            Instr::Greater { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                // lhs > rhs  ⟺  rhs < lhs
                let (lhs, rhs) = self.coerce_for_relational(lhs, rhs, module)?;
                let result = Self::js_abstract_relational(&rhs, &lhs)?;
                self.set_value(dst, Value::Bool(result))?;
            }
            Instr::GreaterEqual { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                // lhs >= rhs  ⟺  !(lhs < rhs)，但 `lhs < rhs` 为 undefined
                //（NaN 参与）时结果是 false，不能取反成 true。
                let (lhs, rhs) = self.coerce_for_relational(lhs, rhs, module)?;
                let nan = Self::js_relational_is_nan(&lhs, &rhs);
                let less = Self::js_abstract_relational(&lhs, &rhs)?;
                self.set_value(dst, Value::Bool(!nan && !less))?;
            }
            Instr::Less { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let (lhs, rhs) = self.coerce_for_relational(lhs, rhs, module)?;
                let result = Self::js_abstract_relational(&lhs, &rhs)?;
                self.set_value(dst, Value::Bool(result))?;
            }
            Instr::LessEqual { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                // lhs <= rhs  ⟺  !(rhs < lhs)，NaN 同样得 false。
                let (lhs, rhs) = self.coerce_for_relational(lhs, rhs, module)?;
                let nan = Self::js_relational_is_nan(&lhs, &rhs);
                let less = Self::js_abstract_relational(&rhs, &lhs)?;
                self.set_value(dst, Value::Bool(!nan && !less))?;
            }
            Instr::Equal { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let result = self.abstract_eq(&lhs, &rhs, module)?;
                self.set_value(dst, Value::Bool(result))?;
            }
            Instr::NotEqual { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let result = !self.abstract_eq(&lhs, &rhs, module)?;
                self.set_value(dst, Value::Bool(result))?;
            }
            Instr::StrictEqual { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let result = lhs.strict_eq(&rhs);
                self.set_value(dst, Value::Bool(result))?;
            }
            Instr::StrictNotEqual { dst, lhs, rhs } => {
                let lhs = self.get_value(lhs)?;
                let rhs = self.get_value(rhs)?;
                let result = !lhs.strict_eq(&rhs);
                self.set_value(dst, Value::Bool(result))?;
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `TypeOf`/`TypeOfEnv`/`InstanceOf`/`In`
    pub(crate) fn run_type(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Type =====
            Instr::TypeOf { dst, src } => {
                let value = self.get_value(src)?;
                let type_str = value.type_of().to_string();
                self.set_value(dst, Value::String(Rc::new(type_str)))?;
            }
            Instr::TypeOfEnv { dst, name } => {
                // `typeof unresolvableName` is "undefined" — never a
                // ReferenceError. The name is a constant-pool index.
                let name_index = immd(&name, "TypeOfEnv name")?;
                let name = match constant_at(module, name_index, "TypeOfEnv name")? {
                    Constant::String(s) => s.as_str().to_string(),
                };
                // A dead-zone read *does* throw here — unlike an unresolvable
                // name, which is the one case `typeof` has to tolerate.
                // 全局回退同样走对象的 [[Get]]：resolvable 的 accessor 必须
                // 执行 getter（含其副作用），unresolvable 才是 "undefined"。
                let value = match self.state.resolve_env_name(&name)? {
                    Some(value) => Some(value),
                    None => self.get_global_binding(&name, module)?,
                };
                let type_str = match value {
                    Some(v) => v.type_of().to_string(),
                    None => "undefined".to_string(),
                };
                self.set_value(dst, Value::String(Rc::new(type_str)))?;
            }
            Instr::InstanceOf { dst, lhs, rhs } => {
                let obj = self.get_value(lhs)?;
                let ctor = self.get_value(rhs)?;
                let result = self.instanceof_operator(&obj, &ctor, module)?;
                self.set_value(dst, Value::Bool(result))?;
            }
            Instr::In { dst, lhs, rhs } => {
                let key = self.resolve_property_key(lhs, module)?;
                let obj = self.get_value(rhs)?;
                let obj = self.as_object_value(&obj);
                let result = match obj {
                    // `[[HasProperty]]` 的链式实现：链上每一跳都会检查 Proxy，
                    // 让 `has` trap 能接管（ES 10.5.7）。
                    Value::Object(obj_ref) => self.object_has_property(obj_ref, &key, module)?,
                    _ => {
                        return Err(RuntimeError::TypeError(
                            "Cannot use 'in' operator on non-object".to_string(),
                        ));
                    }
                };
                self.set_value(dst, Value::Bool(result))?;
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// ES 12.9.4 `InstanceofOperator(O, C)` → 7.3.19 `OrdinaryHasInstance`。
    ///
    /// 单独成一个函数是为了**递归**：C 是 bound function 时规范要求对它的
    /// target 重新做一次（step 2）—— bound function 自己没有 `prototype`
    /// 属性，直接走 step 4 会拿到 `undefined` 然后抛 TypeError
    ///（`new (F.bind(null))() instanceof F.bind(null)` 就这样失败）。
    fn instanceof_operator(
        &mut self,
        obj_value: &Value,
        ctor_value: &Value,
        module: &Module,
    ) -> Result<bool, RuntimeError> {
        // 两侧都可能是裸函数引用（`Value::Function(id)`）：物化之后才有
        // `[[Prototype]]` 可走。以前只物化了 RHS，于是
        // `function MyFunct(){}; MyFunct instanceof Function` 得到 false。
        let obj = self.as_object_value(obj_value);
        let ctor = self.as_object_value(ctor_value);

        // 12.9.4 step 4：可调用的 `@@hasInstance` 取代整条判断。
        if ctor.is_object() {
            let has_instance = self.get_member(
                &ctor,
                &crate::builtins::has_instance_symbol_key(),
                module,
            )?;
            if !has_instance.is_undefined() {
                if !has_instance.is_callable() {
                    return Err(RuntimeError::TypeError(
                        "Symbol.hasInstance is not a function".to_string(),
                    ));
                }
                let result = self.invoke(&has_instance, ctor.clone(), &[obj.clone()], module)?;
                return Ok(result.to_boolean());
            }
        }

        self.ordinary_has_instance(&obj, &ctor, module)
    }

    /// ES 7.3.19 `OrdinaryHasInstance(C, O)` —— 不含 `@@hasInstance` 的分派
    /// （`Function.prototype[@@hasInstance]` 就是直接调它，否则会自递归）。
    pub(crate) fn ordinary_has_instance(
        &mut self,
        obj_value: &Value,
        ctor_value: &Value,
        module: &Module,
    ) -> Result<bool, RuntimeError> {
        let obj = self.as_object_value(obj_value);
        let ctor = self.as_object_value(ctor_value);

        // 12.10.4 step 4：不可调用的对象是 TypeError，不回落到原型链。
        if !matches!(&ctor, Value::Object(_)) || !ctor.is_callable() {
            return Err(RuntimeError::TypeError(
                "Right-hand side of 'instanceof' is not callable".to_string(),
            ));
        }

        // 7.3.19 step 2：bound function ⇒ 对 target 递归。
        if let Some(target) = self.bound_function_target(&ctor) {
            return self.ordinary_has_instance(&obj, &target, module);
        }

        // 7.3.19 step 3：左侧不是对象 ⇒ false，**在** `Get(C, "prototype")` 之前
        // （getter 不跑，也不会因为 prototype 是 primitive 而抛 ——
        // `0 instanceof Function.prototype`）。
        let Value::Object(obj_ref) = &obj else {
            return Ok(false);
        };

        // 7.3.19 step 4–6：`prototype` 走 **Get**（accessor 会执行），且结果必须
        // 是对象，否则 TypeError。以前用 own-only 的 `property_get`。
        let prototype_key = PropertyKey::well_known("prototype").expect("well-known name");
        let proto_value = self.get_member(&ctor, &prototype_key, module)?;
        let Value::Object(target_proto) = proto_value else {
            return Err(RuntimeError::TypeError(format!(
                "Function has non-object prototype '{}' in instanceof check",
                proto_value.to_js_string()
            )));
        };

        // 起点也要走 [[GetPrototypeOf]]：左值本身就是 Proxy 时 trap 必须触发。
        let obj_value = Value::Object(obj_ref.clone());
        let mut current = match &obj_value {
            Value::Object(o) if o.borrow().is_proxy() => {
                match self.proxy_trap(&obj_value, "getPrototypeOf", module)? {
                    Some((target, handler, trap)) => {
                        match self.invoke(&trap, handler, &[target], module)? {
                            Value::Object(next) => Some(next),
                            Value::Null => None,
                            _ => {
                                return Err(RuntimeError::TypeError(
                                    "Object.getPrototypeOf returned a non-object".to_string(),
                                ))
                            }
                        }
                    }
                    None => o.borrow().get_prototype(),
                }
            }
            Value::Object(o) => o.borrow().get_prototype(),
            _ => None,
        };
        while let Some(proto_ref) = current {
            if Value::Object(proto_ref) == Value::Object(target_proto) {
                return Ok(true);
            }
            // 沿原型链走要用 [[GetPrototypeOf]]，Proxy 的 getPrototypeOf trap
            // 必须可观察（trap 抛错原样传播）。
            let current_value = Value::Object(proto_ref);
            current = match &current_value {
                Value::Object(o) if o.borrow().is_proxy() => {
                    match self.proxy_trap(&current_value, "getPrototypeOf", module)? {
                        Some((target, handler, trap)) => {
                            match self.invoke(&trap, handler, &[target], module)? {
                                Value::Object(next) => Some(next),
                                Value::Null => None,
                                _ => {
                                    return Err(RuntimeError::TypeError(
                                        "Object.getPrototypeOf returned a non-object".to_string(),
                                    ))
                                }
                            }
                        }
                        None => o.borrow().get_prototype(),
                    }
                }
                Value::Object(o) => o.borrow().get_prototype(),
                _ => None,
            };
        }
        Ok(false)
    }

    /// bound function 的 target（不是 bound function 时是 `None`）。
    fn bound_function_target(&self, val: &Value) -> Option<Value> {
        let name = crate::builtins::native_function_name(val)?;
        let id: u32 = name.strip_prefix(BOUND_PREFIX)?.parse().ok()?;
        self.bound_functions.get(&id).map(|b| b.target.clone())
    }

    /// `DelegateOpen`/`DelegateClose`/`MakeIter`/`IterNext`/`IterClose`/`RequireObjectCoercible`/`MakeRest`
    pub(crate) fn run_iteration(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Iteration =====
            Instr::DelegateOpen { iter } => {
                let iter = self.get_value(iter)?;
                self.delegate_stack.push(iter);
            }
            Instr::DelegateClose { .. } => {
                self.delegate_stack.pop();
            }
            Instr::MakeIter { dst, src } => {
                let src = self.get_value(src)?;
                let iter_val = self.make_iterator(src, module)?;
                self.set_value(dst, iter_val)?;
            }
            Instr::IterNext { dst, has_next, src } => {
                // Operand order comes from codegen: (item, has_next, src).
                let iter_val = self.get_value(src)?;
                let (item, done) = self.iterator_next(iter_val, None, module)?;
                self.set_value(dst, item)?;
                self.set_value(has_next, Value::Bool(!done))?;
            }
            Instr::IterClose { iter } => {
                let iter_val = self.get_value(iter)?;
                self.iterator_close(iter_val, None, false, module)?;
            }
            Instr::RequireObjectCoercible { src } => {
                let src = self.get_value(src)?;
                crate::builtins::require_object_coercible(&src)?;
            }
            Instr::MakeRest { dst, from } => {
                // Collect the tail of the incoming arguments into a fresh
                // array: args[from..] where arg i lives at [rbp - (i + 1)].
                let from = immd(&from, "MakeRest from")?.max(0) as usize;
                let argc = self.current_argc();
                let rbp = self.state.rbp as isize;
                // rest 参数是**真数组**（`Array.isArray(rest)` 必须 true），
                // 不要标成 arguments。
                let mut arr = ArrayObject::new();
                if argc > from {
                    for i in from..argc {
                        let index = rbp - (i as isize) - 1;
                        let val = self
                            .state
                            .data_stack
                            .get(index.max(0) as usize)
                            .cloned()
                            .unwrap_or(Value::Undefined);
                        arr.push(val);
                    }
                }
                arr.set_prototype(Some(self.builtins.array_prototype));
                let value = Value::Object(self.heap.alloc(Object::Array(arr)));
                self.set_value(dst, value)?;
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `CallSpread`/`CallSuperSpread`/`NewSpread`
    pub(crate) fn run_call_spread(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            Instr::CallSpread { callee, this, args } => {
                // operands: (callee, this, args-array); result goes to Rv.
                let callee = self.get_value(callee)?;
                let this = self.get_value(this)?;
                let args_val = self.get_value(args)?;
                let args = self
                    .array_like_elements(&args_val)
                    .ok_or_else(|| {
                        RuntimeError::TypeError(
                            "CallSpread: arguments must be array-like".to_string(),
                        )
                    })?;
                let result = self.invoke(&callee, this, &args, module)?;
                self.state.set_register(Register::Rv, result)?;
            }
            Instr::CallSuperSpread { callee, this, args } => {
                // `super(...)`: same shape as CallSpread, but the parent
                // constructor inherits this frame's `new.target`.
                let callee = self.get_value(callee)?;
                // The receiver is normally the *frame's* `this`, not an operand
                // (lowering a `load_this` would raise in a derived constructor,
                // whose `this` is still uninitialized here). An arrow body that
                // calls `super()` still carries it as an operand, though.
                let operand_this = self.get_value(this)?;
                let this = if operand_this.is_undefined() {
                    self.current_this()
                } else {
                    operand_this
                };
                let args_val = self.get_value(args)?;
                let args = self
                    .array_like_elements(&args_val)
                    .ok_or_else(|| {
                        RuntimeError::TypeError(
                            "CallSuperSpread: arguments must be array-like".to_string(),
                        )
                    })?;
                let new_target = self.current_new_target();
                // ES 12.3.5.1: `super()` binds the derived constructor's `this`.
                // Cleared *before* the call runs, because the parent's own frame
                // pushes an entry onto the same stack.
                // The innermost frame with an unbound `this` is the one being
                // bound — an arrow body can run the `super()` on its enclosing
                // constructor's behalf, and only derived constructors ever set
                // the flag at all.
                if let Some(frame) = self
                    .state
                    .frames
                    .iter_mut()
                    .rev()
                    .find(|frame| frame.this_state == THIS_DERIVED_UNBOUND)
                {
                    frame.this_state = THIS_DERIVED_BOUND;
                }
                let result =
                    self.invoke_with_new_target(&callee, this, &args, Some(new_target), module)?;
                // ES 12.3.5.1 `BindThisValue`: whatever `super()` produced *is*
                // the derived `this`. A built-in parent builds its own instance
                // (`Error` sets `message`), so the pre-created object has to be
                // replaced by it; a bytecode parent hands the same one back.
                if result.is_object() {
                    // 中帧写：把本帧的 `this` 换成 `super()` 产出的对象。
                    // （上面那条 BOUND 标记打在**最内层未绑定**的那一帧上，与本行写的
                    //  "当前帧"在"箭头函数代跑 `super()`"时可能不是同一帧 —— 那是既有行为，
                    //  切片 1d 保持原样，只换数据位置。）
                    if let Some(frame) = self.state.frames.last_mut() {
                        frame.this = result.clone();
                    }
                }
                self.state.set_register(Register::Rv, result)?;
            }
            Instr::NewSpread { dst, ctor, args } => {
                // operands: (dst, constructor, args-array)
                let ctor = self.get_value(ctor)?;
                let args_val = self.get_value(args)?;
                let args = self
                    .array_like_elements(&args_val)
                    .ok_or_else(|| {
                        RuntimeError::TypeError(
                            "NewSpread: arguments must be array-like".to_string(),
                        )
                    })?;
                let constructed = self.construct(&ctor, &args, module)?;
                self.set_value(dst, constructed)?;
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `ToString`/`ToNumber`
    pub(crate) fn run_convert(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            Instr::ToString { dst, src } => {
                let src = self.get_value(src)?;
                // An abrupt completion from `ToPrimitive` **propagates**: the
                // user's `toString`/`valueOf` threw, and `${obj}` / `String(obj)`
                // must rethrow (ES 12.2.8.5 step 4 `ReturnIfAbrupt`). Falling
                // back to `src.to_js_string()` here silently turned that into
                // "[object Object]".
                let prim = self.to_primitive(&src, "string", module)?;
                self.set_value(dst, Value::string(&prim.to_js_string()))?;
            }
            Instr::ToNumber { dst, src } => {
                // ES 7.1.4 ToNumber: objects convert through
                // ToPrimitive(hint "number"), which may run user code — and its
                // abrupt completion propagates for the same reason as above.
                let src = self.get_value(src)?;
                let prim = self.to_primitive(&src, "number", module)?;
                self.set_value(dst, Value::Number(prim.to_number()))?;
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `MakeArray`/`ArrayPushSpread`/`MarkHole`/`ArrayPush`
    pub(crate) fn run_array(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Object/Array Operations =====
            Instr::MakeArray { dst } => {
                let mut arr = crate::vm::object::ArrayObject::new();
                arr.set_prototype(Some(self.builtins.array_prototype));
                let arr_val = Value::Object(self.heap.alloc(Object::Array(arr)));
                self.set_value(dst, arr_val)?;
            }
            Instr::MakeTemplate { dst, site } => {
                let site = immd(&site, "MakeTemplate site")? as usize;
                let strings = self.make_template_object(site, module)?;
                self.set_value(dst, strings)?;
            }
            Instr::ArrayPushSpread { array, src } => {
                // `[...src]` / `f(...src)`: append every element of `src`. The
                // loop runs here rather than in lowered bytecode so that no value
                // has to stay live across a basic-block boundary.
                //
                // ES 13.2.5.5 (`ArrayAccumulation`) and 13.3.8.1 both go through
                // `GetIterator`, so a replaced or deleted `@@iterator` has to be
                // honoured and accessors on the source have to run. This used to
                // call `array_like_elements`, a `length` + integer-key snapshot:
                // neither the protocol nor accessors were observable, and
                // `delete Array.prototype[Symbol.iterator]` left `[...[1]]`
                // working (see §2.3 of the conformance log).
                //
                // No `IteratorClose` is owed: the source is iterated to
                // exhaustion, and an abrupt `next()` propagates as-is — ES
                // 13.2.5.5 has no close step.
                let array_val = self.get_value(array)?;
                let src = self.get_value(src)?;
                let iter = self.make_iterator(src, module)?;
                let mut items: Vec<Value> = Vec::new();
                loop {
                    let (item, done) = self.iterator_next(iter.clone(), None, module)?;
                    if done {
                        break;
                    }
                    items.push(item);
                }
                match array_val {
                    Value::Object(obj_ref) => {
                        let mut obj = obj_ref.borrow_mut();
                        let Some(arr) = obj.as_array_mut() else {
                            return Err(RuntimeError::TypeError(
                                "ArrayPushSpread on non-array object".to_string(),
                            ));
                        };
                        for item in items {
                            arr.push(item);
                        }
                        Ok(())
                    }
                    _ => Err(RuntimeError::TypeError(
                        "ArrayPushSpread on non-object".to_string(),
                    )),
                }?;
            }
            Instr::MarkHole { array } => {
                let Value::Object(obj_ref) = self.get_value(array)? else {
                    return Ok(true);
                };
                let mut borrowed = obj_ref.borrow_mut();
                if let Some(arr) = borrowed.as_array_mut()
                {
                    let index = arr.len().saturating_sub(1);
                    arr.mark_hole(index);
                }
            }
            Instr::ArrayPush { array, value } => {
                let array_val = self.get_value(array)?;
                let elem = self.get_value(value)?;
                match array_val {
                    Value::Object(obj_ref) => {
                        let mut obj = obj_ref.borrow_mut();
                        if let Some(arr) = obj.as_array_mut() {
                            arr.push(elem);
                            Ok(())
                        } else {
                            Err(RuntimeError::TypeError(
                                "ArrayPush on non-array object".to_string(),
                            ))
                        }
                    }
                    _ => Err(RuntimeError::TypeError(
                        "ArrayPush on non-object".to_string(),
                    )),
                }?;
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `MakeObject`/`IndexGet`/`IndexSet`/`IndexDelete`/`Arguments`/`StoreEnv`/`CallMethod`
    pub(crate) fn run_object(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            Instr::MakeObject { dst } => {
                let mut obj = crate::vm::object::OrdinaryObject::new();
                obj.set_prototype(Some(self.builtins.object_prototype));
                let obj_val = Value::Object(self.heap.alloc(Object::Ordinary(obj)));
                self.set_value(dst, obj_val)?;
            }
            Instr::IndexGet { dst: a0, object: a1, index: a2 }
              | Instr::PropGet { dst: a0, object: a1, property: a2 } => {
                let obj = self.get_value(a1)?;
                let key = self.resolve_property_key(a2, module)?;
                // Boxing a bare function reference has to be written back so that
                // later uses of the same slot observe the same prototype object.
                let obj = self.as_object_value(&obj);
                // Only writable locations can cache the boxed function object;
                // an inline `Value::Function` operand (e.g. `(function(){}).x`)
                // is not addressable.
                if is_addressable(a1) {
                    if matches!(self.get_value(a1)?, Value::Function(_)) {
                        self.set_value(a1, obj.clone())?;
                    }
                }
                let value = self.get_member(&obj, &key, module)?;
                self.set_value(a0, value)?;
            }
            // `CreateDataPropertyOrThrow(object, key, value)` —— 对象字面量的
            // 属性（ES 12.2.6.8）。与 `[[Set]]` 的关键差别：它**总是**建自己的
            // 数据属性，所以原型链上同名的只读/访问器属性不会让 `{ x: 1 }` 失败。
            // 这条指令存在的理由是可观察语义 + 成本：走 `Object.defineProperty`
            // 要建描述符对象再调原生函数，全量墙钟会从 ~85s 涨到 ~500s。
            Instr::DefineOwn { object: a0, key: a1, value: a2 } => {
                let obj = self.get_value(a0)?;
                let key = self.resolve_property_key(a1, module)?;
                let val = self.get_value(a2)?;
                let obj = self.as_object_value(&obj);
                if let Value::Object(obj_ref) = &obj {
                    obj_ref
                        .borrow_mut()
                        .define_property(
                            &mut self.heap,
                            key,
                            crate::vm::property::PropertyDescriptor::data_descriptor(val),
                        )
                        .map_err(RuntimeError::from)?;
                }
                if is_addressable(a0) {
                    self.set_value(a0, obj)?;
                }
            }
            Instr::IndexSet { object: a0, index: a1, value: a2 }
              | Instr::PropSet { object: a0, property: a1, value: a2 } => {
                let obj = self.get_value(a0)?;
                let key = self.resolve_property_key(a1, module)?;
                let val = self.get_value(a2)?;
                let obj = self.as_object_value(&obj);
                self.set_member(&obj, key, val, module)?;
                // Persist the boxed function object back into its slot.
                if is_addressable(a0) {
                    self.set_value(a0, obj)?;
                }
            }
            Instr::IndexDelete { dst: a0, object: a1, index: a2 }
              | Instr::PropDelete { dst: a0, object: a1, property: a2 } => {
                let obj = self.get_value(a1)?;
                let key = self.resolve_property_key(a2, module)?;
                let obj = self.as_object_value(&obj);
                let removed = self.delete_member(&obj, &key, module)?;
                // ES 12.5.4.1：`[[Delete]]` 答 false 时，**严格模式**抛 TypeError，
                // sloppy 模式只是求值为 false。以前两种模式都静默返回 false，
                // `"use strict"; delete Object.freeze(o).x` 因此不抛。
                if !removed && self.current_strict() {
                    return Err(RuntimeError::TypeError(format!(
                        "Cannot delete property '{}' of {}",
                        key.display(&self.heap),
                        obj.type_of()
                    )));
                }
                self.set_value(a0, Value::Bool(removed))?;
            }
            Instr::Arguments { dst } => {
                // The callee's arguments live just below its frame pointer:
                // `arg i` sits at `rbp - argc + i` (see `enter_frame`).
                let argc = self.current_argc();
                let rbp = self.state.rbp;
                let mut arr = ArrayObject::new();
                // arguments 不是数组：Object.prototype.toString 答 [object Arguments]，
                // Array.isArray(arguments) 是 false。
                arr.mark_arguments();
                for i in 0..argc {
                    // `load_arg(i)` reads `[rbp - (i + 1)]`, so `arguments[i]`
                    // must use exactly the same slot.
                    let index = rbp as isize - i as isize - 1;
                    let val = if index >= 0 {
                        self.state
                            .data_stack
                            .get(index as usize)
                            .cloned()
                            .unwrap_or(Value::Undefined)
                    } else {
                        Value::Undefined
                    };
                    arr.push(val);
                }
                // 类名由 `ArrayObject::is_arguments` 决定（`[object Arguments]`，
                // 且 `Array.isArray(arguments)` 是 false），不需要额外的属性。
                let obj = Value::Object(self.heap.alloc(Object::Array(arr)));
                self.set_value(dst, obj)?;
            }
            Instr::StoreEnv { name, value } => {
                let name_index = immd(&name, "StoreEnv name")?;
                let name = match constant_at(module, name_index, "StoreEnv name")? {
                    Constant::String(s) => s.as_str().to_string(),
                };
                // `SetMutableBinding` 落在不可变绑定上（`const` / `class`）是
                // TypeError。编译期在赋值点就能判的已经抛了；走到环境这条路的
                // 情形是**嵌套函数**写脚本作用域的 `const`（它的符号表里没有
                // 这个名字），所以这里还要再判一次。
                if module.const_names.contains(&name) {
                    return Err(RuntimeError::TypeError(format!(
                        "Assignment to constant variable '{name}'"
                    )));
                }
                let value = self.get_value(value)?;
                // A captured local lives in its **cell**: write through it, or
                // every closure that captured the binding would keep seeing the
                // creation-time value (the `counter()` answering `1,1,1` bug).
                // The cell check comes first: a function-local cell shadows a
                // script-level binding of the same name.
                if let Some(cell) = self.state.env_cell(&name) {
                    // Still in its dead zone: only the declaration's
                    // `InitLexical` may fill an uninitialized cell in.
                    if cell.borrow().is_none() {
                        return Err(RuntimeError::ReferenceError(format!(
                            "Cannot access '{name}' before initialization"
                        )));
                    }
                    *cell.borrow_mut() = Some(value);
                } else {
                    match self.state.script_env.get_mut(&name) {
                        Some(slot @ Some(_)) => *slot = Some(value),
                        // Writing into a binding that has not been initialized is the
                        // dead zone too (a `let x;` declared after the loop that
                        // assigns to it).
                        Some(None) => {
                            return Err(RuntimeError::ReferenceError(format!(
                                "Cannot access '{name}' before initialization"
                            )))
                        }
                        None => {
                            // ES `SetMutableBinding` on an **unresolvable** reference:
                            // strict code throws instead of creating a global
                            // property (ES 8.1.1.4 / 13.15). Sloppy code still
                            // creates one, which is what REPL-style sources
                            // without a directive expect today.
                            let key = PropertyKey::intern(&mut self.heap, &name);
                            if self.current_strict()
                                && !module.declared_names.contains(&name)
                                && !self.state.globals.borrow().contains_key(&key)
                            {
                                return Err(RuntimeError::ReferenceError(format!(
                                    "assignment to undeclared variable {name}"
                                )));
                            }
                            // 写全局走它的**描述符**：只读（`writable: false`）的全局
                            // 属性必须被观察到，stric 代码抛 TypeError、sloppy 静默失败。
                            // （以前这里直接 `insert`，于是 `Object.defineProperty(
                            // globalThis, 'x', {writable:false})` 之后 `x = 2` 照样改。）
                            let global_object = self.state.global_object.clone();
                            let existing = self.state.globals.borrow().get(&key).cloned();
                            match existing {
                                Some(descriptor) if descriptor.is_accessor_descriptor() => {
                                    let _ = self.set_member(&global_object, key, value, module)?;
                                }
                                Some(descriptor) => {
                                    if !descriptor.writable {
                                        // 声明与赋值已在 IR 层分开：hoisted `var`
                                        // 走 `DeclareGlobalVar`（不覆盖已有只读属性），
                                        // 到这里的一定是真正的赋值（P2 §2.6）。
                                        if self.current_strict() {
                                            return Err(RuntimeError::TypeError(format!(
                                                "Cannot assign to read-only property '{name}'"
                                            )));
                                        }
                                    } else {
                                        self.state
                                            .globals
                                            .borrow_mut()
                                            .get_mut(&key)
                                            .expect("checked above")
                                            .value = value;
                                    }
                                }
                                None => {
                                    // ES `CreateGlobalVarBinding`: a `var` (or a
                                    // top-level function declaration) creates a
                                    // **non-configurable** property —— `delete
                                    // globalThis.x` is a no-op (a TypeError in
                                    // strict code), while a sloppy assignment to
                                    // an undeclared name stays configurable.
                                    // 判据是"这个名字在本程序里被声明过"（`let`/`const`
                                    // 走 script_env，到不了这里）。
                                    let mut descriptor =
                                        crate::vm::property::PropertyDescriptor::data_descriptor(value);
                                    descriptor.configurable = !module.declared_names.contains(&name);
                                    self.state.globals.borrow_mut().insert(key, descriptor);
                                }
                            }
                        }
                    }
                }
            }
            Instr::CallMethod { callee, property, argc } => {
                let mut obj_val = self.get_value(callee)?;
                // A bare function reference must be boxed before looking up the
                // method, otherwise `F.method()` silently resolves to undefined.
                obj_val = self.as_object_value(&obj_val);
                if is_addressable(callee)
                    && matches!(self.get_value(callee)?, Value::Function(_))
                {
                    self.set_value(callee, obj_val.clone())?;
                }
                let arg_count = immd(&argc, "CallMethod argc")? as usize;

                let method_name = match property {
                    Operand::Immd(id) => match constant_at(module, id, "CallMethod property")? {
                        Constant::String(s) => s.as_str().to_string(),
                    },
                    _ => {
                        let prop_val = self.get_value(property)?;
                        prop_val.to_js_string()
                    }
                };

                // Symbol-keyed method call (`obj[Symbol.iterator]()`): the key
                // must be resolved through the property map by symbol identity;
                // stringifying it (the default path below) would never match.
                // The key value is read with the caller's frame pointer; the
                // dispatch itself happens after the frame switch below.
                let symbol_key = if matches!(property, Operand::Immd(_)) {
                    None
                } else {
                    match self.get_value(property)? {
                        Value::Symbol(sym) => Some(PropertyKey::Symbol(sym.id)),
                        _ => None,
                    }
                };

                // 操作数已用**调用方**的帧指针读完。这里不再切换 `rbp`：
                // 切换属于 `open_frame`（只有真正开帧的路径才需要），而收尾的
                // `popc rsp` / `popc rbp` 也不再依赖 `rbp` —— 旧注释里那条
                // "the switch must happen on EVERY path" 的前提已被移除。

                // Read the outgoing arguments. These live below the *new* frame
                // pointer, so they must not go through the "missing argument"
                // rule (which is about the callee's own parameters).
                let mut raw_args = Vec::with_capacity(arg_count);
                for i in 0..arg_count {
                    let index = self.state.rsp - i - 1;
                    raw_args.push(self.state.raw_stack_value(index));
                }
                // Box bare function references: the builtin layer matches on
                // `Value::Object`, so `Object.keys(fn)` & friends would
                // otherwise be handed a `Value::Function(id)` it cannot read.
                let args: Vec<Value> = raw_args
                    .iter()
                    .map(|a| self.as_object_value(a))
                    .collect();

                if let Some(key) = symbol_key {
                    let method_val = match &obj_val {
                        Value::Object(obj_ref) => {
                            match crate::vm::prototype::find_descriptor(
                                *obj_ref,
                                &key,
                            )
                            .map_err(RuntimeError::TypeError)?
                            {
                                Some((_owner, desc)) => desc.value,
                                None => Value::Undefined,
                            }
                        }
                        _ => Value::Undefined,
                    };
                    if !method_val.is_callable() {
                        return Err(RuntimeError::TypeError(
                            "not a function".to_string(),
                        ));
                    }
                    let result =
                        self.invoke(&method_val, obj_val.clone(), &args, module)?;
                    self.state.set_register(Register::Rv, result)?;
                    self.state.jump_offset(1);
                    return Ok(true);
                }

                // `f.call(thisArg, …)` / `f.apply(thisArg, argsArray)` — the
                // only way to invoke a callable with an explicit `this`.
                // `f.bind(thisArg, ...args)` — returns a wrapper that remembers
                // the bound `this` and leading arguments.
                if method_name == "bind" && obj_val.is_callable() {
                    let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
                    let bound_args: Vec<Value> = args.iter().skip(1).cloned().collect();
                    let wrapper = self.make_bound(obj_val, this_arg, bound_args, module)?;
                    self.state.set_register(Register::Rv, wrapper)?;
                    self.state.jump_offset(1);
                    return Ok(true);
                }

                if (method_name == "call" || method_name == "apply") && obj_val.is_callable() {
                    let call_args = self.call_or_apply_args(&method_name, &args, module)?;
                    let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
                    let result = self.invoke(&obj_val, this_arg, &call_args, module)?;
                    self.state.set_register(Register::Rv, result)?;
                    self.state.jump_offset(1);
                    return Ok(true);
                }

                // Array 一族已迁到函数对象自带的 `NativeEntry::VmArray`：回调族、
                // 读族、species 族统一由 `VM::array_proto_host` 处理，不再在
                // `CallMethod` 里按方法名抢先拦截。
                // String 的协议方法与参数强转已并入 `VM::string_proto_host`。
                // `then` / `catch` / `finally` 已迁到函数对象自带的
                // `NativeEntry::Vm`，由下面的属性解析 + `invoke_native` 处理。

                // 静态方法已全部带 `NativeEntry`：不再按 `Owner.method` 拼名字
                // 预先探测纯 builtin 表，统一由下面的属性解析 + `invoke_native`
                // 分派。这样既少了一次 `format!`，也不会让「名字查不到」和
                // 「内建真的失败」混在同一个 Err 里。

                // species 族同上，已并入 `VM::array_proto_host`。

                // 先解析方法，再决定用哪条路调它。
                //
                // 以前是"按**属性名**打内建分派，失败才查用户方法"，于是
                // `({ toString() { return "mine" } }).toString()` 返回
                // `"[object Object]"`：接收者自己的方法被同名内建吃掉了。
                // 现在按规范顺序走一次 `[[Get]]`：
                //
                // * 拿到**原生函数** ⇒ 按它的**内建名**分派。属性名不足以定位
                //   实现（`Function.prototype.toString` 与
                //   `Object.prototype.toString` 同名不同义），内建名可以。
                // * 拿到**用户函数** ⇒ 跳过内建分派，直接调用。
                // * 没有（原语接收者、真的缺方法）⇒ 保持原来的按名分派，
                //   内建原型方法只有这条路能到。
                let receiver = self.as_object_value(&obj_val);
                let method_val = self.lookup_property_on_object(&receiver, &method_name, module)?;
                // 原语接收者走不到真正的 `[[Get]]`（`lookup_property_on_object`
                // 只读对象），所以 `String.prototype` 这条需要 VM 的路径在这里
                // 单独接一次：接收者的 `ToString` 与参数的 `ToPrimitive` 都要
                // 跑用户代码，按名字分派的兜底拿不到 `module`。
                // 是原生内建吗？只判种类，不复制名字（热路径）。
                let is_native = crate::builtins::is_native_function(&method_val);
                if !is_native {
                    // 原语 Number 也查不到属性表：这三个格式化方法的参数
                    // ToInteger 可跑用户代码，必须走同一个 VM host。
                    if let Value::Number(_) = &obj_val
                        && matches!(method_name.as_str(), "toFixed" | "toExponential" | "toPrecision")
                    {
                        let result = self.number_format_host(
                            &method_name,
                            &obj_val,
                            &args,
                            module,
                        )?;
                        self.state.set_register(Register::Rv, result)?;
                        self.state.jump_offset(1);
                        return Ok(true);
                    }
                    if let Value::String(_) = &obj_val {
                        // 原语接收者查不到属性表：属于 String.prototype 的方法
                        // 在这里统一走 `string_proto_host`，与对象接收者同源。
                        if let Some(op) = crate::vm::native::StringOp::from_name(&method_name) {
                            let result =
                                self.string_proto_host(op, &obj_val, &args, module)?;
                            self.state.set_register(Register::Rv, result)?;
                            self.state.jump_offset(1);
                            return Ok(true);
                        }
                        match self.string_prototype_method(&obj_val, &method_name, &args, module) {
                            Ok(result) => {
                                self.state.set_register(Register::Rv, result)?;
                                self.state.jump_offset(1);
                                return Ok(true);
                            }
                            // 没有这个方法：照旧回落到用户方法 / TypeError。
                            Err(err) if crate::builtins::is_unknown_builtin(&err) => {}
                            Err(err) => return Err(err),
                        }
                    }
                }
                // 用户（或 Proxy/访问器）提供的可调用值：内建分派无权插手。
                let user_method = !matches!(method_val, Value::Undefined) && !is_native;
                if !user_method {
                    // `Object.prototype.hasOwnProperty(P)` 的 P 走 ToPropertyKey：
                    // 带 `Symbol.toPrimitive` / `toString` 的 key 只有 VM 能转换。
                    // 只影响这次内建分派，用户方法回退仍用原参数。
                    let converted_args;
                    // 这些方法的**第一个参数**是属性键，要走 `ToPropertyKey`（可以跑
                    // 用户 `toString` / `Symbol.toPrimitive`）。
                    let key_first = matches!(
                        method_name.as_str(),
                        "hasOwnProperty" | "propertyIsEnumerable"
                        // Annex B 四个方法不再在这里预转换：它们的
                        // `ToPropertyKey` 由 `object_accessor_method` 自己做，
                        // 且 `__define*` 的 callable 检查**先于** key 转换
                        // （`getter-non-callable` 要求 toStringCount === 0）。
                    );
                    let dispatch_args: &[Value] = if key_first && !args.is_empty() {
                        let mut v = args.clone();
                        v[0] = self.to_property_key_value(&args[0], module)?;
                        converted_args = v;
                        &converted_args
                    } else {
                        &args
                    };
                    let dispatched = if is_native {
                        self.invoke_native(&method_val, receiver.clone(), dispatch_args, module)
                    } else {
                        crate::builtins::call_prototype_method(
                            &mut self.heap,
                            &receiver,
                            &method_name,
                            dispatch_args,
                        )
                    };
                    match dispatched {
                        Ok(result) => {
                            self.state.set_register(Register::Rv, result)?;
                            self.state.jump_offset(1);
                            return Ok(true);
                        }
                        Err(err) if crate::builtins::is_unknown_builtin(&err) => {}
                        Err(err) => return Err(err),
                    }
                }

                // 方法没找到（或找到的是 `undefined`）：`obj.missing()` 必须抛
                // TypeError（ES 的 CallMethod：`IsCallable(func)` 为假即抛）。
                // 旧行为是静默 `Rv = undefined` —— 已登记为已知 bug #3。
                if matches!(method_val, Value::Undefined) {
                    return Err(RuntimeError::TypeError(format!(
                        "{method_name} is not a function"
                    )));
                }
                // 其余全部交给统一入口（P1-2c）：原生原型方法 / 生成器方法 /
                // async 方法 / 两种 callee 形状的开帧。`this` 是接收者；参数是
                // "栈上原地读 + 已备好一份装箱副本" —— 装箱必须发生在进入口之前
                // （内建层按 `Value::Object` 匹配），见 §3.3.5 的方案 A。
                //
                // 顺带**修掉一个既有 bug**：原来这条 arm 的生成器分支传 `Vec::new()`，
                // 把闭包变量丢了 ——
                // `function outer() { var x = 42; return { *g() { yield x; } }; }`
                // 的 `outer().g().next().value` 会返回 `[object Function]`（node 是 42）。
                // 统一入口按 `CallEx` 的原样传真 `captured_vars`。
                //
                // 唯一的错误信息变化：不是可调用物时，原文说
                // `"{method_name} is not a function"`，现在统一入口说 `"not a function"`
                // —— 错误类型不变，只是少了方法名。
                // 调用点自己把**调用方**的 pc 推进一步（以前由 `Ret` 的 jump(return_pc) 做）。
                self.state.jump_offset(1);
                match self.enter_call(
                    &method_val,
                    obj_val.clone(),
                    CallArgs::OnStackWithCopy {
                        argc: arg_count,
                        args: &args,
                    },
                    Register::Rv,
                    module,
                )? {
                    // 帧已压好：接着跑被调方（不递归）。
                    Control::Entered => return Ok(true),
                    // 结果已写进 `Rv`，**收尾照跑**，不再"跳过下一条指令"。
                    //
                    // 以前这里要多推进一步，因为被跳过的那条是 `movc rsp, rbp`：
                    // 在 `Done` 路径上 `invoke` 已经把 `rbp` 恢复成**调用方**的基址，
                    // 拿它复位 `rsp` 会把调用方的栈打回基址 —— 所以只能跳过。
                    // 收尾改成 `popc rsp`（复位到 `pushc rsp` 显式保存的"实参之后"）
                    // 之后，`rsp` 的复位不再依赖 `rbp` ⇒ `Entered` 与 `Done` 两条
                    // 路径的收尾**第一次完全一致**，这条隐式约定就此消失。
                    Control::Done => return Ok(true),
                }
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `Try`/`EndTry`/`ThrowExc`/`LoadException`
    pub(crate) fn run_exception(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Exception Handling =====
            Instr::Try { .. } => {
                // **以 EH 表为准**（M1.1 之后它才可信：区域由编译期声明、配对是结构化的）。
                // 之前退回用指令偏移的两条理由都已消失：
                // 1. "表不可靠" —— `EhRegion` 不再从指令流派生，§10.3 的根因已修；
                // 2. 查表开销 —— `eh_index` 是一次 O(1) 哈希，而这一步同时省掉了两次偏移加法。
                //
                // 处理器地址是**运行时真正要用的那部分**，所以它必须来自唯一的权威来源；
                // 指令操作数保留下来只作互校（见下），不再参与决定控制流。
                let region = module.eh_region_starting_at(self.state.pc()).ok_or_else(|| {
                    RuntimeError::InternalError(format!(
                        "Try(pc={}) 没有对应的 EH 区域声明 —— 编译期漏声明",
                        self.state.pc()
                    ))
                })?;
                let (catch_pc, finally_pc) = (region.catch.unwrap_or(0), region.finally.unwrap_or(0));
                // 互校：指令操作数由 `codegen` 的 `PatchFn` 回填，表由 `resolve_eh_regions`
                // 用 `block_map` 解析 —— **两条独立的计算路径**，分叉了就说明其中一条错了。
                // 只在 debug 下读操作数，所以这里重新取一次指令（避免 release 下绑定未使用）。
                #[cfg(debug_assertions)]
                if let Instr::Try {
                    catch_offset,
                    finally_offset,
                } = module.instructions[self.state.pc()]
                {
                    let abs = |off: isize| -> usize {
                        if off == 0 {
                            0
                        } else {
                            (self.state.pc() as isize + off) as usize
                        }
                    };
                    debug_assert_eq!(
                        (
                            abs(catch_offset.try_immd().unwrap_or(0)),
                            abs(finally_offset.try_immd().unwrap_or(0))
                        ),
                        (catch_pc, finally_pc),
                        "Try(pc={})：指令操作数与 EH 表不一致 —— 两条回填路径分叉了",
                        self.state.pc()
                    );
                }
                let record = SehRecord {
                    handler_pc: catch_pc,
                    finally_pc,
                    saved_rsp: self.state.rsp,
                    saved_rbp: self.state.rbp,
                    in_finally: false,
                    pending_exception: None,
                    catch_closed: false,
                    delayed_jump_target: None,
                    delayed_return: false,
                    delayed_return_value: None,
                    saved_closure_depth: self.state.closure_var_stack.len(),
                    saved_frame_depth: self.state.frames.len(),
                    // 区域身份 = 这条 `Try` 自己的 pc。`EndTry` / `ResumeExc`
                    // 按它认领记录（见 `SehRecord::region`）。
                    region: self.state.pc(),
                };
                self.state.seh_stack.push(record);
            }
            Instr::EndTry {  } => {
                // 这条断言**现在成立**了，而且它曾经是 §10.3 的证物：
                // 当时它在这里响过 —— `EndTry(pc=73)` 关掉的不是派生表里的任何区域，
                // 因为那时"配对"靠扫指令流 + 深度计数，而 `EndTry` 与 `Try` 根本不一配对。
                //
                // M1.1 之后配对是结构化的（`PopSeh { region }` → 区域表的 `exits`），
                // 所以每条 `EndTry` 的 pc 必然登记在某个区域上。留着它当守卫：
                // 它一响就说明发射端与表之间又出现了新的分叉。
                let region = module.eh_region_ending_at(self.state.pc());
                debug_assert!(
                    region.is_some(),
                    "EndTry(pc={}) 不是任何区域的退出点 —— 发射端与 EH 表分叉了",
                    self.state.pc()
                );
                match region {
                    Some(r) => {
                        // 按身份找最靠上的那条记录（结构化配对说它就是栈顶；
                        // 按身份找而不是直接 pop，是为了让"认领"这个动作可验证）。
                        let idx = self
                            .state
                            .seh_stack
                            .iter()
                            .rposition(|rec| rec.region == r.start);
                        match (idx, r.finally) {
                            (Some(idx), Some(_)) => {
                                // 受保护体**正常结束**，finally 即将运行。记录
                                // **保持存活**：标记 in_finally / catch_closed，
                                // 由 finally 末尾的 `ResumeExc` 收尾弹出 ——
                                // 一次 push 对一次 pop。直接在这里 pop 会把记录
                                // 的寿命砍短，finally 体里的 throw/break 就再也
                                // 找不到它（实测：finally 跑两遍、外层 handler
                                // 被吃、内层 finally 正常完成时跳过外层 finally
                                // 的剩余代码）。
                                let rec = &mut self.state.seh_stack[idx];
                                rec.in_finally = true;
                                rec.catch_closed = true;
                            }
                            (Some(idx), None) => {
                                // 没有 finally：区域到这里就结束，弹掉。
                                self.state.seh_stack.remove(idx);
                            }
                            (None, _) => {
                                debug_assert!(false, "EndTry 认不到自己的区域记录");
                                self.state.seh_stack.pop();
                            }
                        }
                    }
                    None => {
                        self.state.seh_stack.pop();
                    }
                }
            }
            Instr::ThrowExc { value } => {
                let exc_val = match value {
                    Operand::Immd(id) => {
                        let constant = constant_at(module, id, "ThrowExc value")?;
                        VM::from_constant(constant)
                    }
                    _ => self.get_value(value)?,
                };
                return self.handle_throw(exc_val).map(|_| true);
            }
            Instr::LoadException { dst } => {
                let exc_val = self.state.get_register(Register::Rv)?;
                self.set_value(dst, exc_val)?;
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `CreateClosure`/`New`
    pub(crate) fn run_construct(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            // ===== Function/Closure =====
            Instr::CreateClosure { dst, func } => {
                let func_id = immd(&func, "CreateClosure func")?;
                self.set_value(dst, Value::Function(func_id as u32))?;
            }
            Instr::New { callee, argc } => {
                let constructor_val = self.get_value(callee)?;
                let arg_count = immd(&argc, "New argc")? as usize;
                // **这里不再切 `rbp`**（§22 记录的那处"中途换参照系"就此消失）：
                //
                // 以前切换放在最前面，于是下面 `set_value(callee, func_obj)` 那次写
                // 落在**被调方**的参照系里 —— 它写的是调用方自己的操作数槽（`[rbp+3]`），
                // 却写到了被调方窗口的同一个偏移上（一个尚未分配、被 `ensure` 硬撑出来的槽）。
                // 那是"读在切换前、写在切换后"的时序巧合，从来不是契约。
                //
                // 现在切换只在真正开帧之前做（见下方 `enter_frame`），`New` 走原生 /
                // 代理分支时**完全不切** —— 那些路径不开帧，切换出来的基址不属于任何帧。

                // `new.target` inside the constructor is this constructor. A bare
                // `Value::Function` is boxed first so the identity is the same
                // object the callee would see through `F`.
                let new_target_value = match &constructor_val {
                    Value::Function(id) => self.materialize_function(*id),
                    other => other.clone(),
                };

                // 1. Determine the function ID and prototype
                let (func_id, prototype) = match constructor_val {
                    // 生成器不是构造器 —— 判定与别处走同一条路径（`callee_kind`）。
                    Value::Function(id)
                        if self.callee_kind(&constructor_val, module)
                            == CalleeKind::Generator =>
                    {
                        return Err(RuntimeError::TypeError(format!(
                            "{} is not a constructor",
                            self.code(id)
                                .map(|block| block.name.as_str())
                                .unwrap_or("Generator")
                        )));
                    }
                    Value::Function(id) => {
                        // Box the bare function reference into its (memoized) object
                        // so `F.prototype` identity is stable across `new` calls.
                        let func_obj = self.materialize_function(id);
                        if let Value::Object(func_ref) = &func_obj {
                            let proto = func_ref
                                .borrow()
                                .property_get(&PropertyKey::well_known("prototype").expect("well-known name"));
                            // Update the constructor to point to the FunctionObject for future accesses
                            self.set_value(callee, func_obj.clone())?;
                            (id, proto.map(|d| d.value))
                        } else {
                            (id, None)
                        }
                    }

                    Value::Object(obj_ref) => {
                        let borrowed = obj_ref.borrow();
                        if borrowed.is_proxy() {
                            // `new P(...)` on a proxy: the `construct` trap (or,
                            // without one, `[[Construct]]` on the target). Both
                            // can run JavaScript, so neither can happen here.
                            drop(borrowed);
                            let ctor = Value::Object(obj_ref);
                            let args = self.collect_call_args(arg_count)?;
                            let rv = self.construct(&ctor, &args, module)?;
                            self.state.set_register(Register::Rv, rv)?;
                            self.state.jump_offset(1);
                            return Ok(true);
                        }
                        if borrowed.kind() == ObjectKind::Function {
                            if let Some(func_obj) =
                                borrowed.as_function()
                            {
                                let id = func_obj.func_id;
                                let proto =
                                    borrowed.property_get(&PropertyKey::well_known("prototype").expect("well-known name"));
                                drop(borrowed);
                                (id, proto.map(|d| d.value))
                            } else {
                                return Err(RuntimeError::TypeError(
                                    "not a constructor".to_string(),
                                ));
                            }
                        } else if borrowed.kind() == ObjectKind::NativeFunction {
                            // Built-in constructor (`new Array(…)`, `new Object()`,
                            // `new Error(…)`, `new (f.bind(…))(…)`, …).
                            let name = borrowed.as_native_function()
                                .map(|f| f.name.clone())
                                .unwrap_or_default();
                            drop(borrowed);

                            let ctor = Value::Object(obj_ref);
                            let args = self.collect_call_args(arg_count)?;
                            let rv = self.native_construct(&name, &ctor, &args, None, module)?;
                            self.state.set_register(Register::Rv, rv)?;
                            self.state.jump_offset(1);
                            return Ok(true);
                        } else {
                            return Err(RuntimeError::TypeError("not a constructor".to_string()));
                        }
                    }
                    _ => {
                        return Err(RuntimeError::TypeError("not a constructor".to_string()));
                    }
                };
                if self
                    .code(func_id)
                    .is_some_and(|block| block.flags.method)
                {
                    return Err(RuntimeError::TypeError(
                        "Method cannot be invoked as a constructor".to_string(),
                    ));
                }
                if self
                    .code(func_id)
                    .is_some_and(|block| block.flags.generator)
                {
                    return Err(RuntimeError::TypeError(
                        "Generator function is not a constructor".to_string(),
                    ));
                }

                // 2. Create new ordinary object
                let new_obj_val = Value::Object(self.heap.alloc(Object::Ordinary(
                    crate::vm::object::OrdinaryObject::new(),
                )));

                // 3. Set prototype
                if let Some(Value::Object(proto_obj)) = prototype {
                    if let Value::Object(obj_ref) = &new_obj_val {
                        obj_ref
                            .borrow_mut()
                            .set_prototype(Some(proto_obj));
                    }
                } else {
                    // Default prototype: Object.prototype
                    if let Value::Object(obj_ref) = &new_obj_val {
                        obj_ref
                            .borrow_mut()
                            .set_prototype(Some(self.builtins.object_prototype));
                    }
                }

                // The running function inside the constructor is the constructor.
                let callee_func = new_target_value.clone();

                // 5. Save closure depth, SEH depth and return PC, then jump to constructor
                match module.entry_pc(func_id) {
                    Some(location) => {
                        // 帧的窗口基址：**开帧**是唯一的写入时机（与 `open_frame` 一致）。
                        // 只有走到这里才真的要开帧 —— 原生构造器 / 代理分支在上面就返回了。
                        self.state.rbp = self.state.rsp;
                        self.state.enter_frame()?;
                        // 派生构造器的 `this` 出生即"未绑定"（ES 9.2.2 / 12.3.5.1）。
                        // 以前这是 `enter_frame` 之后一次单独的 `mark_this_uninitialized`；
                        // 现在它是帧的**出生参数** —— 不必先建一个半成品再去改它。
                        let initial_this_state = if module.is_derived_ctor(func_id) {
                            THIS_DERIVED_UNBOUND
                        } else {
                            THIS_NONE
                        };
                        // 下面 `jump(location)` 用的是 `CodeBlock::start`（= 原来的 `symtab` 入口 pc）
                        // Reset Rv before invoking the constructor so that a constructor
                        // with no explicit `return` (Rv stays undefined) yields `this`
                        // via the [[Construct]] logic in `Ret`. This also avoids leaking a
                        // stale Rv value from a previous call.
                        self.state.set_register(Register::Rv, Value::Undefined)?;
                        let closure_depth = self.state.closure_var_stack.len();
                        let seh_depth = self.state.seh_stack.len();
                        // 调用点自己把**调用方**的 pc 推进一步（以前由 `Ret` 的 jump(return_pc) 做）。
                        self.state.jump_offset(1);
                                                                        self.state.note_frame(FrameBirth {
                            pc: location,
                            func: callee_func,
                            this: new_obj_val,
                            this_state: initial_this_state,
                            argc: arg_count,
                            construct: true,
                            new_target: new_target_value.clone(),
                            closure_depth,
                            seh_depth,
                        });
                        return Ok(true);
                    }
                    None => {
                        return Err(RuntimeError::ReferenceError(format!(
                            "undefined function: {func_id}"
                        )));
                    }
                }
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `LoadThis`/`LoadNewTarget`/`LoadCurrentFunction`/`MakeFuncObj`/`MakeArrowFuncObj`/`ClosureVar`/`CallNative`
    pub(crate) fn run_function(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            Instr::LoadThis { dst } => {
                if self.state.frames.last().map(|f| f.this_state) == Some(THIS_DERIVED_UNBOUND) {
                    return Err(self.this_not_initialized());
                }
                let value = self.current_this();
                self.set_value(dst, value)?;
            }
            Instr::LoadNewTarget { dst } => {
                // `new.target` is per frame: the constructor for a `[[Construct]]`
                // frame, otherwise undefined (an arrow frame carries the value
                // captured when the arrow object was created).
                let value = self.current_new_target();
                self.set_value(dst, value)?;
            }
            Instr::LoadCurrentFunction { dst } => {
                let value = self.current_func();
                self.set_value(dst, value)?;
            }
            Instr::MakeFuncObj { dst, func } => {
                let func_id = match func {
                    Operand::Symbol(sym) => sym,
                    Operand::Immd(val) => val as u32,
                    _ => {
                        return Err(RuntimeError::TypeError(
                            "invalid MakeFuncObj operand".to_string(),
                        ));
                    }
                };
                // A `function` expression captures its enclosing scope exactly
                // like an arrow does (the lowering pushes one `ClosureVar` per
                // free variable). Without this the inner function's reads fell
                // through to the environment and answered `undefined`, which is
                // what made every `counter()`-style closure test report `1,1,1`.
                let captured_vars = self.take_pending_captured_vars();
                let obj_val = if captured_vars.is_empty() {
                    self.materialize_function(func_id)
                } else {
                    // Its *own* object: `materialize_function` memoizes by
                    // `func_id`, so two evaluations of one expression inside a
                    // loop would otherwise share (and overwrite) one capture set.
                    self.make_capturing_function_object(func_id, captured_vars)
                };
                self.set_value(dst, obj_val)?;
            }
            Instr::MakeArrowFuncObj { dst, func, captured_this } => {
                let func_id = match func {
                    Operand::Symbol(sym) => sym,
                    Operand::Immd(val) => val as u32,
                    _ => {
                        return Err(RuntimeError::TypeError(
                            "invalid MakeArrowFuncObj func_id operand".to_string(),
                        ));
                    }
                };
                let captured_this = match self.get_value(captured_this)? {
                    // Lowering leaves the operand empty (see `lower_arrow_function`);
                    // the arrow captures whatever the frame's `this` is.
                    v if v.is_undefined() => self.current_this(),
                    v => v,
                };
                let captured_vars = self.take_pending_captured_vars();
                // An arrow has no `[[Construct]]`: it inherits `new.target` from
                // the frame that created it, so capture that value here (the
                // same create-time snapshot rule used for `this`).
                let captured_new_target = self.current_new_target();
                // `fn.length` / `fn.name` come from the compiler's per-function
                // metadata, exactly as for ordinary functions.
                let (arrow_name, arrow_arity, arrow_source) = self
                    .code(func_id)
                    .map(|block| (block.name.clone(), block.arity, block.source.clone()))
                    .unwrap_or_default();
                if !arrow_source.is_empty() {
                    self.function_sources
                        .insert(func_id, std::rc::Rc::from(arrow_source));
                }
                let obj_val = crate::vm::object::new_arrow_function_object(
                    &mut self.heap,
                    func_id,
                    &arrow_name,
                    arrow_arity,
                    captured_this,
                    captured_new_target,
                    captured_vars,
                );
                // Arrows inherit `super` (and the home object) from the enclosing
                // method: copy the `super`-related properties recorded on the
                // running function so `super()` / `super.x` work inside an arrow
                // nested in a constructor or method (ES 14.2.16).
                let inherited_super: Vec<(PropertyKey, crate::vm::PropertyDescriptor)> =
                    match &self.current_func() {
                        Value::Object(func_ref) => {
                            let borrowed = func_ref.borrow();
                            ["__super__", "__superProto__"]
                                .iter()
                                .filter_map(|name| {
                                    let key = PropertyKey::intern(&mut self.heap, name);
                                    borrowed
                                        .property_get(&key)
                                        .map(|desc| (key, desc))
                                })
                                .collect()
                        }
                        _ => Vec::new(),
                    };
                if let Value::Object(arrow_ref) = &obj_val {
                    for (key, desc) in inherited_super {
                        let _ = arrow_ref.borrow_mut().define_property(&mut self.heap, key, desc);
                    }
                }
                self.set_value(dst, obj_val)?;
            }
            Instr::MakeCell { name } => {
                let name_index = immd(&name, "MakeCell name")?;
                let name = match constant_at(module, name_index, "MakeCell name")? {
                    Constant::String(s) => s.as_str().to_string(),
                };
                // A captured function-local gets its cell **at frame entry**:
                // the prologue emits one `MakeCell` per name a nested function
                // captures, so the cell exists before any closure can look it
                // up — including a closure created by a hoisted declaration,
                // which runs before the rest of the body.
                //
                // `None` = not yet initialized: a captured `let` has a *dynamic*
                // dead zone (a closure can read it before its declaration has
                // run), so the cell has to carry that state instead of starting
                // out `undefined`. `var`s and parameters are initialized to
                // `undefined` by the hoisting / parameter prologue.
                let cell = crate::vm::new_env_cell(None);
                self.state.push_env_cell(name, cell);
            }
            Instr::PopEnvCell { name } => {
                let name_index = immd(&name, "PopEnvCell name")?;
                let name = match constant_at(module, name_index, "PopEnvCell name")? {
                    Constant::String(s) => s.as_str(),
                };
                self.state.pop_env_cell(name);
            }
            Instr::DeclareGlobalVar { name } => {
                let name_index = immd(&name, "DeclareGlobalVar name")?;
                let name = match constant_at(module, name_index, "DeclareGlobalVar name")? {
                    Constant::String(s) => s.as_str(),
                };
                let key = PropertyKey::intern(&mut self.heap, name);
                // ES `CreateGlobalVarBinding`: 已存在的属性（哪怕是只读的
                // `NaN` / `undefined`）保持原值，不会被 undefined 覆盖。
                let mut globals = self.state.globals.borrow_mut();
                globals.entry(key).or_insert_with(|| {
                    // ES `CreateGlobalVarBinding`：var 声明创建的属性是
                    // **不可配置**的（`delete globalThis.x` 是 no-op）。
                    let mut descriptor = crate::vm::property::PropertyDescriptor::data_descriptor(
                        Value::Undefined,
                    );
                    descriptor.configurable = false;
                    descriptor
                });
            }
            Instr::ClosureVar {
                name,
                value,
                fallback,
            } => {
                let name_index = immd(&name, "ClosureVar name")?;
                let name = match constant_at(module, name_index, "ClosureVar name")? {
                    Constant::String(s) => s.as_str().to_string(),
                };
                let value = self.get_value(value)?;
                let copy_fallback = immd(&fallback, "ClosureVar fallback")? != 0;
                // Capture the **cell**, not the value. The cell is looked up by
                // name in the current frame's environment, so a name captured
                // from an enclosing frame resolves to that very cell (the chain
                // works at any depth) and a name that is this frame's own
                // captured local resolves to its prologue cell.
                if let Some(cell) = self.state.env_cell(&name) {
                    self.state.pending_captured.push((name, cell));
                } else if copy_fallback {
                    // `for (let …)` head bindings keep the per-iteration copy
                    // semantics: no cell is registered here, so the next
                    // iteration's closure gets its own snapshot (P2 §2.5).
                    let cell = crate::vm::new_env_cell(Some(value));
                    self.state.pending_captured.push((name, cell));
                }
                // Otherwise the name is neither a local here nor a cell in
                // scope: it resolves through the global environment at read
                // time, and capturing a snapshot would shadow the global with a
                // frozen `undefined`.
            }
            Instr::CallNative { callee, argc } => {
                let callable = self.get_value(callee)?;
                let arg_count = immd(&argc, "CallNative argc")? as usize;
                // 不再切 `rbp`：实参是 `rsp` 相对读的，而这条路径**永远不开帧**
                // （`CallNative` 只分派内建）—— 切换只会造出一个不属于任何帧的基址。

                if let Some(name) = crate::builtins::native_function_name(&callable) {
                    // Arguments are on the stack below the frame: arg0 at [rbp-1], arg1 at [rbp-2], etc.
                    let mut args = Vec::with_capacity(arg_count);
                    for i in 0..arg_count {
                        let index = self.state.rsp - i - 1;
                        args.push(self.state.raw_stack_value(index));
                    }

                    // `CallNative` 也必须尊重函数对象自带的 entry：否则
                    // `Number(obj)` / `String(obj)` 这类需要 VM ToPrimitive 的
                    // 构造器会被名字分派到纯内建表，用户 valueOf 全部看不到。
                    let has_entry = match &callable {
                        Value::Object(obj_ref) => obj_ref
                            .borrow()
                            .as_native_function()
                            .is_some_and(|f| f.entry().is_some()),
                        _ => false,
                    };
                    let result = if has_entry {
                        self.invoke_native(&callable, Value::Undefined, &args, module)
                    } else if name == "String" && args.len() == 1 {
                        let primitive = self.to_primitive(&args[0], "string", module)?;
                        Ok(Value::string(&primitive.to_js_string()))
                    } else if let Some(value) = self.reflect_static(&name, &args, module)? {
                        Ok(value)
                    } else {
                        crate::builtins::call_native(&name, &args, &mut self.heap)
                    };
                    match result {
                        Ok(result) => {
                            self.state.set_register(Register::Rv, result)?;
                        }
                        Err(e) => {
                            return Err(e);
                        }
                    }
                } else {
                    return Err(RuntimeError::TypeError(
                        "not a built-in function".to_string(),
                    ));
                }
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }

    /// `Halt`/`ResumeExc`
    pub(crate) fn run_halt(&mut self, inst: &Instr, module: &Module) -> Result<bool, RuntimeError> {
        match *inst {
            Instr::Halt {  }
              | Instr::Ret {  } => {
                // These are handled in run(), not here
                unreachable!("Halt/Ret should be handled in run()")
            }
            Instr::ResumeExc { region } => {
                // finally 末尾的收尾。四种出口（重抛 / 延迟跳转 / 延迟返回 / 正常
                // 完成）都按**区域身份**认领 `seh_stack` 上的记录 —— `Try` 指令自身
                // 的 pc 就是身份（全局坐标，跨函数唯一）。为什么不能看"栈顶"：
                // 递归调用下同一条 `try` 同时有多条记录；而正常完成路径上本 finally
                // 的记录**一定**还在栈上（`EndTry` 保留它），所以身份是唯一可靠的
                // 判据。找不到记录 ⇒ 这是一次普通控制流的延续，安静落到下一条。
                let region = pc_immd(region.try_immd(), "ResumeExc region")?.max(0) as usize;
                let outcome = self
                    .state
                    .seh_stack
                    .iter()
                    .rposition(|rec| rec.region == region)
                    .and_then(|idx| {
                        let rec = &self.state.seh_stack[idx];
                        if !rec.in_finally {
                            return None;
                        }
                        if rec.pending_exception.is_some() {
                            Some((idx, FinallyOutcome::Rethrow))
                        } else if rec.delayed_jump_target.is_some() {
                            Some((idx, FinallyOutcome::DelayedJump))
                        } else if rec.delayed_return {
                            Some((idx, FinallyOutcome::DelayedReturn))
                        } else {
                            Some((idx, FinallyOutcome::Normal))
                        }
                    });
                if let Some((idx, outcome)) = outcome {
                    match outcome {
                        FinallyOutcome::Rethrow => {
                            // catch 已关闭或没有真 catch：异常继续向外传播。
                            // （旧实现在这里还有一条"分派进 catch"的分支 ——
                            // `handle_throw` 改成 catch 优先后它不可达。）
                            let exc = self.state.seh_stack[idx]
                                .pending_exception
                                .take()
                                .expect("Rethrow 出口必有 pending_exception");
                            self.state.seh_stack.remove(idx);
                            return self.handle_throw(exc).map(|_| true);
                        }
                        FinallyOutcome::DelayedJump => {
                            // break/continue 的延迟跳转。`target_pc` 是绝对地址
                            // （见 codegen 对 DelayedJump 的回填）。
                            let target = self.state.seh_stack[idx]
                                .delayed_jump_target
                                .take()
                                .expect("DelayedJump 出口必有目标");
                            self.state.seh_stack.remove(idx);
                            self.state.jump(target.max(0) as usize);
                            return Ok(true);
                        }
                        FinallyOutcome::DelayedReturn => {
                            // return 的延迟返回：恢复被 finally 体的调用覆写掉的
                            // 返回值，再落到本函数的尾 `Ret`。不能落到下一条指令
                            // —— 那是正常完成的延续，会把 return 跳过的语句又跑
                            // 一遍（`return_in_try_finally`）。
                            let value = self.state.seh_stack[idx]
                                .delayed_return_value
                                .take()
                                .expect("DelayedReturn 出口必有寄存的返回值");
                            self.state.seh_stack.remove(idx);
                            self.state.set_register(Register::Rv, value)?;
                            if let Some(pc) = self
                                .current_function_id()
                                .and_then(|id| module.func_exit_pc(id))
                            {
                                self.state.jump(pc);
                            }
                            return Ok(true);
                        }
                        FinallyOutcome::Normal => {
                            // 正常完成：finally 只是普通控制流的延续，记录在这里收尾。
                            self.state.seh_stack.remove(idx);
                        }
                    }
                }
            }
            _ => return Ok(false),
        }
        self.state.jump_offset(1);
        Ok(true)
    }
}
