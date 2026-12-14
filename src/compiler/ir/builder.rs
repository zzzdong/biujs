use crate::bytecode::Constant;
use crate::bytecode::FunctionId;
use crate::bytecode::Opcode;
use crate::compiler::ir::IrFunction;
use crate::compiler::ir::IrUnit;

use super::cfg::ControlFlowGraph;
use super::instruction::*;

pub trait InstBuilder {
    fn module(&self) -> &IrUnit;

    fn module_mut(&mut self) -> &mut IrUnit;

    fn control_flow_graph(&self) -> &ControlFlowGraph;

    fn control_flow_graph_mut(&mut self) -> &mut ControlFlowGraph;

    fn set_entry(&mut self, entry: BlockId) {
        self.control_flow_graph_mut().set_entry(entry);
    }

    fn emit(&mut self, inst: Instruction) {
        self.control_flow_graph_mut().emit(inst);
    }

    fn make_halt(&mut self) {
        self.emit(Instruction::Halt { value: None });
        self.seal_block(self.current_block());
    }

    fn make_halt_with_value(&mut self, value: Value) {
        self.emit(Instruction::Halt { value: Some(value) });
        self.seal_block(self.current_block());
    }

    fn alloc(&mut self) -> Value {
        self.control_flow_graph_mut().create_variable()
    }

    fn make_constant(&mut self, value: Constant) -> Value {
        let const_id = self.module_mut().make_constant(value);
        Value::Constant(const_id)
    }

    fn load_constant(&mut self, value: Constant) -> Value {
        let const_id = self.module_mut().make_constant(value);
        let dst = self.alloc();
        self.emit(Instruction::LoadConst {
            dst,
            const_id: Value::Constant(const_id),
        });
        dst
    }

    fn load_arg(&mut self, index: usize) -> Value {
        let addr = self.alloc();
        self.emit(Instruction::LoadArg { dst: addr, index });
        addr
    }

    fn create_block(&mut self, label: Name) -> BlockId {
        self.control_flow_graph_mut().create_block(label)
    }

    fn current_block(&self) -> BlockId {
        self.control_flow_graph()
            .current_block()
            .expect("no current block")
    }

    fn try_current_block(&self) -> Option<BlockId> {
        self.control_flow_graph().current_block()
    }

    fn switch_to_block(&mut self, block: BlockId) {
        self.control_flow_graph_mut().switch_to_block(block);
    }

    fn seal_block(&mut self, block: BlockId) {
        self.control_flow_graph_mut().seal_block(block);
    }

    fn unaryop(&mut self, op: Opcode, src: Value) -> Value {
        let result = self.alloc();

        self.emit(Instruction::UnaryOp {
            op,
            dst: result,
            src,
        });

        result
    }

    fn binop(&mut self, op: Opcode, lhs: Value, rhs: Value) -> Value {
        let result = self.alloc();

        self.emit(Instruction::BinaryOp {
            op,
            dst: result,
            lhs,
            rhs,
        });

        result
    }

    fn assign(&mut self, dst: Value, src: Value) {
        self.emit(Instruction::Move { dst, src })
    }

    fn get_property(&mut self, object: Value, property: &str) -> Value {
        let result = self.alloc();

        let property = self.make_constant(property.into());

        self.emit(Instruction::PropertyGet {
            dst: result,
            object,
            property,
        });

        result
    }

    fn set_property(&mut self, object: Value, property: &str, value: Value) {
        let property = self.make_constant(property.into());

        self.emit(Instruction::PropertySet {
            object,
            property,
            value,
        });
    }

    /// `object[property] = value` where the property name is only known at run
    /// time (a computed key).
    fn set_property_dynamic(&mut self, object: Value, property: Value, value: Value) {
        self.emit(Instruction::PropertySet {
            object,
            property,
            value,
        });
    }

    fn call_property(&mut self, object: Value, property: &str, args: Vec<Value>) -> Value {
        let dst = self.alloc();

        let property = self.make_constant(property.into());

        self.emit(Instruction::PropertyCall {
            object,
            property,
            args,
            result: dst,
        });

        dst
    }

    fn call_property_dynamic(&mut self, object: Value, property: Value, args: Vec<Value>) -> Value {
        let dst = self.alloc();

        self.emit(Instruction::PropertyCall {
            object,
            property,
            args,
            result: dst,
        });

        dst
    }

    /// Build a `RegExp` object from a literal (see `Instruction::MakeRegExp`).
    fn make_regexp(&mut self, dst: Value, source: Value, flags: Value) {
        self.emit(Instruction::MakeRegExp { dst, source, flags });
    }

    /// Register a script-scope lexical binding (see `Instruction::DeclareLexical`).
    fn declare_lexical(&mut self, binding: u32) {
        self.emit(Instruction::DeclareLexical { binding });
    }

    /// Initialize a script-scope lexical binding (see `Instruction::InitLexical`).
    fn init_lexical(&mut self, binding: u32, value: Value) {
        self.emit(Instruction::InitLexical { binding, value });
    }

    /// Give a function/class object its name (see `Instruction::SetFunctionName`).
    /// `name` is used as-is, so it has to be a string already.
    fn set_function_name(&mut self, func: Value, name: Value) {
        self.emit(Instruction::SetFunctionName {
            func,
            name,
            prefix: None,
        });
    }

    fn set_function_name_prefixed(&mut self, func: Value, name: Value, prefix: &str) {
        let prefix = self.make_constant(crate::bytecode::Constant::String(
            std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(prefix)),
        ));
        self.emit(Instruction::SetFunctionName {
            func,
            name,
            prefix: Some(prefix),
        });
    }

    fn load_external_variable(&mut self, binding: u32) -> Value {
        let result = self.alloc();
        self.emit(Instruction::LoadEnv {
            dst: result,
            binding,
        });
        result
    }

    fn call_function(&mut self, func: FunctionId, args: Vec<Value>) -> Value {
        let result = self.alloc();

        self.emit(Instruction::Call {
            func: Value::FuncRef(func),
            args,
            result,
        });

        result
    }

    fn make_call(&mut self, func: Value, args: Vec<Value>) -> Value {
        let result = self.alloc();

        self.emit(Instruction::CallEx {
            callable: func,
            args,
            result,
        });

        result
    }

    fn make_call_native(&mut self, func: Value, args: Vec<Value>) -> Value {
        let result = self.alloc();

        self.emit(Instruction::CallNative { func, args, result });

        result
    }

    fn jump(&mut self, dst_blk: BlockId) {
        self.emit(Instruction::Jump { dst: Value::Block(dst_blk) });
    }

    fn br_if(&mut self, condition: Value, true_blk: BlockId, false_blk: BlockId) {
        self.emit(Instruction::BrIf {
            condition,
            true_blk: Value::Block(true_blk),
            false_blk: Value::Block(false_blk),
        });
    }

    fn return_(&mut self, value: Option<Value>) {
        self.emit(Instruction::Return { value });
    }

    /// ES `RequireObjectCoercible(src)` — throws at run time for a nullish
    /// value. Emitted as the prologue of an object destructuring pattern.
    fn require_object_coercible(&mut self, src: Value) {
        self.emit(Instruction::RequireObjectCoercible { src });
    }

    /// ES `ToPropertyKey`: Symbols pass through, everything else becomes a
    /// string after `ToPrimitive("string")`.
    fn to_property_key(&mut self, src: Value) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::ToPropertyKey { dst, src });
        dst
    }

    fn make_iterator(&mut self, iter: Value) -> Value {
        let result = self.alloc();

        self.emit(Instruction::MakeIterator {
            src: iter,
            dst: result,
        });

        result
    }

    /// Call `callee` with `this` and a dynamic argument list (`args` array).
    fn call_spread(&mut self, callee: Value, this: Value, args: Value) -> Value {
        let result = self.alloc();
        self.emit(Instruction::CallSpread {
            result,
            callee,
            this,
            args,
        });
        result
    }

    /// `super(...args)`: like `call_spread`, but the callee frame inherits the
    /// caller's `new.target` (ES `SuperCall`).
    fn call_super(&mut self, callee: Value, this: Value, args: Value) -> Value {
        let result = self.alloc();
        self.emit(Instruction::CallSuper {
            result,
            callee,
            this,
            args,
        });
        result
    }

    /// `new ctor(...args)` with a dynamic argument list.
    fn new_spread(&mut self, constructor: Value, args: Value) -> Value {        let dst = self.alloc();
        self.emit(Instruction::NewSpread {
            dst,
            constructor,
            args,
        });
        dst
    }

    /// Rest parameter: bind `dst` to `arguments[from..]` as a fresh array.
    fn make_rest(&mut self, from: usize) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::MakeRest { dst, from });
        dst
    }

    /// ES ToString conversion (objects via ToPrimitive with a "string" hint).
    fn to_string(&mut self, src: Value) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::ToString { dst, src });
        dst
    }

    /// Mark the end of a generator's parameter prologue (see
    /// `Instruction::PrologueEnd`).
    fn prologue_end(&mut self) {
        self.emit(Instruction::PrologueEnd);
    }

    /// Signal early exit to a protocol iterator (`IteratorClose`).
    /// `yield*`: the iterator is now pending on this frame.
    fn delegate_open(&mut self, iter: Value) {
        self.emit(Instruction::DelegateOpen { iter });
    }

    /// `yield*`: the iterator is done.
    fn delegate_close(&mut self, iter: Value) {
        self.emit(Instruction::DelegateClose { iter });
    }

    fn iterator_close(&mut self, iter: Value) {
        self.emit(Instruction::IteratorClose {
            iter,
            mode: IterCloseMode::Normal,
        });
    }

    /// `IteratorClose` for a completion that is already a `return` / `throw`:
    /// `iterator.return()` runs, but a new exception must not replace the
    /// original abrupt completion (ES 7.4.6 step 5.c).
    fn iterator_close_abrupt(&mut self, iter: Value) {
        self.emit(Instruction::IteratorClose {
            iter,
            mode: IterCloseMode::Abrupt,
        });
    }

    /// 登记/撤销一个数组解构迭代器，供 VM 在骤然完成时关闭。
    fn dstr_iter_open(&mut self, iter: Value) {
        self.emit(Instruction::IteratorClose {
            iter,
            mode: IterCloseMode::DstrOpen,
        });
    }

    fn dstr_iter_close(&mut self, iter: Value) {
        self.emit(Instruction::IteratorClose {
            iter,
            mode: IterCloseMode::DstrClose,
        });
    }

    /// `yield expr` inside a generator: `src` is what `next()` reports, `dst`
    /// is what the *resuming* `next(v)` supplies.
    fn yield_(&mut self, src: Option<Value>) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::Yield { dst, src });
        dst
    }

    /// The inner `yield` of `yield*`: report an iterator result object as-is.
    fn yield_delegate(&mut self, src: Value, resume: Value, result: Value, sent: Value) {
        self.emit(Instruction::YieldDelegate {
            result,
            src,
            sent,
            resume,
        });
    }

    /// `await expr` inside an `async` function: waits for `src` to settle.
    fn await_(&mut self, src: Option<Value>) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::Await { dst, src });
        dst
    }

    fn iterate_next(&mut self, iter: Value) -> (Value, Value) {
        let next = self.alloc();
        let has_next = self.alloc();
        self.emit(Instruction::IterateNext {
            iter,
            item: next,
            has_next,
        });
        (next, has_next)
    }

    /// `yield*` step: keep the iterator result object intact.
    fn delegate_next(&mut self, iter: Value, sent: Value) -> Value {
        let result = self.alloc();
        self.emit(Instruction::DelegateNext {
            result,
            iter,
            sent,
        });
        result
    }

    fn make_array(&mut self) -> Value {
        let array = self.alloc();
        self.emit(Instruction::MakeArray { dst: array });
        array
    }

    fn array_push(&mut self, array: Value, value: Value) -> Value {
        self.emit(Instruction::ArrayPush { array, value });
        array
    }

    /// Mark the element just appended as a hole (see `Instruction::MarkHole`).
    fn mark_hole(&mut self, array: Value) {
        self.emit(Instruction::MarkHole { array });
    }

    /// Append every element of `src` to `array` (`[...src]`).
    fn array_push_spread(&mut self, array: Value, src: Value) -> Value {
        self.emit(Instruction::ArrayPushSpread { array, src });
        array
    }

    /// The cached template object of `site` (see `IrUnit::declare_template`).
    fn make_template(&mut self, site: u32) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::MakeTemplate { dst, site });
        dst
    }

    fn make_object(&mut self) -> Value {
        let object = self.alloc();
        self.emit(Instruction::MakeObject { dst: object });
        object
    }

    fn index_get(&mut self, object: Value, index: Value) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::IndexGet { dst, object, index });
        dst
    }

    fn index_set(&mut self, object: Value, index: Value, value: Value) {
        self.emit(Instruction::IndexSet {
            object,
            index,
            value,
        });
    }

    /// CreateDataPropertyOrThrow(object, key, value).
    fn define_own(&mut self, object: Value, key: Value, value: Value) {
        self.emit(Instruction::DefineOwn {
            object,
            key,
            value,
        });
    }

    fn delete_property(&mut self, object: Value, property: &str) -> Value {
        let dst = self.alloc();
        let property = self.make_constant(property.into());
        self.emit(Instruction::PropertyDelete {
            dst,
            object,
            property,
        });
        dst
    }

    fn delete_index(&mut self, object: Value, index: Value) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::IndexDelete {
            dst,
            object,
            index,
        });
        dst
    }

    /// Bind `dst` to the current function's `arguments` object.
    fn arguments_object(&mut self) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::Arguments { dst });
        dst
    }

    fn store_external_variable(&mut self, binding: u32, value: Value) {
        self.emit(Instruction::StoreEnv { binding, value });
    }

    /// Initialize a captured binding by name (`InitLexical`).
    ///
    /// The write that fills an uninitialized cell in — `store_env` refuses to,
    /// which is what gives a captured `let` its dead zone.
    fn init_lexical_name(&mut self, binding: u32, value: Value) {
        self.emit(Instruction::InitLexical { binding, value });
    }

    /// Write an environment binding by id (`StoreEnv`).
    fn store_env(&mut self, binding: u32, value: Value) {
        self.emit(Instruction::StoreEnv { binding, value });
    }

    /// Read an environment binding by id (`LoadEnv`).
    fn load_env(&mut self, binding: u32) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::LoadEnv { dst, binding });
        dst
    }

    fn typeof_(&mut self, src: Value) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::TypeOf { dst, src });
        dst
    }

    /// `typeof name` where `name` may be unresolvable (yields "undefined").
    fn typeof_env(&mut self, binding: u32) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::TypeOfEnv { dst, binding });
        dst
    }

    fn new_(&mut self, constructor: Value, args: Vec<Value>) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::New {
            dst,
            constructor,
            args,
        });
        dst
    }

    fn load_this(&mut self) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::LoadThis { dst });
        dst
    }

    /// Bind `dst` to the current frame's `new.target` (`undefined` unless the
    /// frame was entered through `new`).
    fn load_new_target(&mut self) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::LoadNewTarget { dst });
        dst
    }

    /// Bind `dst` to the function object currently executing.
    fn load_current_function(&mut self) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::LoadCurrentFunction { dst });
        dst
    }

    fn make_func_obj(&mut self, func_id: Value) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::MakeFuncObj { dst, func_id });
        dst
    }

    fn make_arrow_func_obj(&mut self, func_id: Value, captured_this: Value) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::MakeArrowFuncObj {
            dst,
            func_id,
            captured_this,
        });
        dst
    }

    /// Capture the **cell** named `binding` for the next `make_func_obj` /
    /// `make_arrow_func_obj` (see `Instruction::ClosureVar`).
    fn closure_var(&mut self, binding: u32, value: Value) {
        self.emit(Instruction::ClosureVar { binding, value });
    }

    /// Bind the shared cell of a captured function-local in this frame's
    /// environment (see `Instruction::MakeCell`).
    fn make_cell(&mut self, binding: u32) {
        self.emit(Instruction::MakeCell { binding });
    }

    /// Retire the innermost cell of `binding` at a block's exit.
    fn pop_env_cell(&mut self, binding: u32) {
        self.emit(Instruction::PopEnvCell { binding });
    }

    /// Create a hoisted `var` global without overwriting an existing property.
    fn declare_global_var(&mut self, binding: u32) {
        self.emit(Instruction::DeclareGlobalVar { binding });
    }

    /// 登记一条受保护区域：`body` 是区域的入口块，也是它的身份（见 `Instruction::PushSeh`）。
    fn push_seh(&mut self, handler: BlockId, finally: Option<BlockId>, body: BlockId) {
        self.emit(Instruction::PushSeh {
            handler,
            finally,
            body,
        });
    }

    /// 正常退出 `region`（指回 `push_seh` 的 `body`）。
    fn pop_seh(&mut self, region: BlockId) {
        self.emit(Instruction::PopSeh { region });
    }

    fn add_exception_edge(&mut self, try_body: BlockId, catch: BlockId) {
        self.control_flow_graph_mut()
            .add_typed_edge(try_body, catch, super::cfg::EdgeKind::Exception);
    }

    fn throw_value(&mut self, value: Value) {
        self.emit(Instruction::Throw { value });
    }

    fn load_exception(&mut self) -> Value {
        let dst = self.alloc();
        self.emit(Instruction::LoadException { dst });
        dst
    }

    fn resume_exception(&mut self, region: BlockId) {
        self.emit(Instruction::ResumeException { region });
    }

    fn delayed_jump(&mut self, target: BlockId, seh_depth: usize) {
        self.emit(Instruction::DelayedJump { target, seh_depth });
    }

    /// 封存当前块并切换到目标块
    fn seal_and_switch_to(&mut self, target: BlockId) {
        let current = self.current_block();
        self.seal_block(current);
        self.switch_to_block(target);
    }
}

#[derive(Debug)]
pub struct IrBuilder<'a> {
    module: &'a mut IrUnit,
}

impl<'a> IrBuilder<'a> {
    pub fn new(module: &'a mut IrUnit) -> Self {
        Self { module }
    }
}

impl InstBuilder for IrBuilder<'_> {
    fn module(&self) -> &IrUnit {
        self.module
    }

    fn module_mut(&mut self) -> &mut IrUnit {
        self.module
    }

    fn control_flow_graph(&self) -> &ControlFlowGraph {
        &self.module.control_flow_graph
    }

    fn control_flow_graph_mut(&mut self) -> &mut ControlFlowGraph {
        &mut self.module.control_flow_graph
    }
}

pub struct FunctionBuilder<'long, 'short: 'long> {
    module: &'long mut IrUnit,
    function: &'short mut IrFunction,
}

impl<'long, 'short: 'long> FunctionBuilder<'long, 'short> {
    pub fn new(module: &'long mut IrUnit, function: &'short mut IrFunction) -> Self {
        Self { module, function }
    }
}

impl<'long, 'short: 'long> InstBuilder for FunctionBuilder<'long, 'short> {
    fn module(&self) -> &IrUnit {
        self.module
    }

    fn module_mut(&mut self) -> &mut IrUnit {
        self.module
    }

    fn control_flow_graph(&self) -> &ControlFlowGraph {
        &self.function.control_flow_graph
    }

    fn control_flow_graph_mut(&mut self) -> &mut ControlFlowGraph {
        &mut self.function.control_flow_graph
    }
}
