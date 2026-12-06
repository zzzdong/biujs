use std::fmt;

use crate::bytecode::{ConstantId, FunctionId, Opcode, Operand, Primitive};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(usize);

impl BlockId {
    pub fn new(id: usize) -> Self {
        Self(id)
    }

    pub fn id(&self) -> usize {
        self.0
    }

    pub fn as_usize(&self) -> usize {
        self.0
    }
}

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "block{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Variable(usize);

impl Variable {
    pub fn new(id: usize) -> Self {
        Self(id)
    }

    pub fn id(&self) -> usize {
        self.0
    }

    pub fn as_usize(&self) -> usize {
        self.0
    }
}

impl fmt::Display for Variable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.0)
    }
}

impl Eq for Primitive {}

impl std::hash::Hash for Primitive {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            Primitive::Null => 0.hash(state),
            Primitive::Undefined => 1.hash(state),
            Primitive::Boolean(b) => b.hash(state),
            Primitive::Integer(i) => i.hash(state),
            Primitive::Float(f) => f.to_bits().hash(state),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Eq, Hash)]
pub enum Value {
    /// A primitive
    Primitive(Primitive),
    /// A variable
    Variable(Variable),
    /// A constant
    Constant(ConstantId),
    /// A function
    Function(FunctionId),
    /// A block
    Block(BlockId),
}

impl Value {
    pub fn new(id: Variable) -> Self {
        Value::Variable(id)
    }

    pub fn as_variable(&self) -> Option<Variable> {
        match self {
            Value::Variable(id) => Some(*id),
            _ => None,
        }
    }

    pub fn to_variable(&self) -> Variable {
        match self {
            Value::Variable(id) => *id,
            _ => panic!("Variable::id() called on non-variable({self:?})"),
        }
    }

    pub fn as_block(&self) -> Option<BlockId> {
        match self {
            Value::Block(id) => Some(*id),
            _ => None,
        }
    }

    pub fn to_block(self) -> BlockId {
        match self {
            Value::Block(id) => id,
            _ => panic!("Value::to_block() called on non-block({self:?})"),
        }
    }

    pub fn as_function(&self) -> Option<FunctionId> {
        match self {
            Value::Function(id) => Some(*id),
            _ => None,
        }
    }

    pub fn as_constant(&self) -> Option<ConstantId> {
        match self {
            Value::Constant(id) => Some(*id),
            _ => None,
        }
    }

    pub fn to_operand(self) -> Operand {
        match self {
            Value::Constant(id) => Operand::new_immd(id.as_isize()),
            Value::Function(id) => Operand::new_immd(id.as_isize()),
            Value::Primitive(prim) => Operand::new_primitive(prim),
            _ => panic!("Value::to_operand() called on non-value({self:?})"),
        }
    }

    pub fn is_var(&self) -> bool {
        matches!(self, Value::Variable(_))
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Variable(id) => write!(f, "v{}", id.as_usize()),
            Value::Function(id) => write!(f, "function{}", id.as_usize()),
            Value::Block(id) => write!(f, "block{}", id.as_usize()),
            Value::Primitive(prim) => write!(f, "{prim}"),
            Value::Constant(id) => write!(f, "const{}", id.as_usize()),
        }
    }
}

impl From<Primitive> for Value {
    fn from(prim: Primitive) -> Self {
        Value::Primitive(prim)
    }
}

impl From<ConstantId> for Value {
    fn from(id: ConstantId) -> Self {
        Value::Constant(id)
    }
}

impl From<Variable> for Value {
    fn from(id: Variable) -> Self {
        Value::Variable(id)
    }
}

impl From<FunctionId> for Value {
    fn from(id: FunctionId) -> Self {
        Value::Function(id)
    }
}

impl From<BlockId> for Value {
    fn from(id: BlockId) -> Self {
        Value::Block(id)
    }
}

#[derive(Debug, Clone)]
pub enum Instruction {
    // Load and Move Instructions
    LoadArg {
        dst: Value,
        index: usize,
    },
    LoadConst {
        dst: Value,
        const_id: Value,
    },
    /// Register a script-scope lexical name (`let` / `const` / `class`) in the
    /// script's declarative record, *uninitialized*.
    ///
    /// A script-level `let` is **not** a property of the global object, so it
    /// cannot live in the global environment: `globalThis.x` has to stay
    /// `undefined` while a nested function still sees the binding. The record is
    /// what nested functions read, and an uninitialized entry is the temporal
    /// dead zone — a `ReferenceError`, where the global lookup used to answer
    /// `undefined` for "no such property".
    /// Build a `RegExp` object from a **literal's** source text and flags.
    ///
    /// A regex literal cannot be lowered to a `new RegExp(...)` call: it would
    /// need a synthesised callee and arguments. The pattern and flags are both
    /// constants, so one instruction is enough.
    MakeRegExp {
        dst: Value,
        source: Value,
        flags: Value,
    },
    DeclareLexical {
        binding: u32,
    },
    /// ES `SetFunctionName`: (re)define the `name` own property of a function or
    /// class object that has just been created.
    ///
    /// **NamedEvaluation** is what makes `var f = function () {}` answer `"f"`
    /// for `f.name`, and what names the default in `[g = function () {}] = []`.
    /// It is an instruction rather than a compile-time rename because the name is
    /// not always known statically: `{ [k]: function () {} }` takes it from the
    /// runtime key (the caller `ToString`s it first).
    SetFunctionName {
        func: Value,
        name: Value,
        prefix: Option<Value>,
    },
    /// Initialize a script-scope lexical binding — the one write the temporal
    /// dead zone permits.
    ///
    /// ES separates `InitializeBinding` (the declaration) from
    /// `SetMutableBinding` (an assignment): the former ends the dead zone, the
    /// latter raises a `ReferenceError` while it is still open. Using `StoreEnv`
    /// for both would make the declaration throw at itself.
    InitLexical {
        binding: u32,
        value: Value,
    },
    LoadEnv {
        dst: Value,
        binding: u32,
    },
    Move {
        dst: Value,
        src: Value,
    },

    // Unary and Binary Operators
    UnaryOp {
        op: Opcode,
        dst: Value,
        src: Value,
    },
    BinaryOp {
        op: Opcode,
        dst: Value,
        lhs: Value,
        rhs: Value,
    },

    // Function Call Instructions
    Call {
        func: Value,
        args: Vec<Value>,
        result: Value,
    },
    CallEx {
        callable: Value,
        args: Vec<Value>,
        result: Value,
    },
    CallNative {
        func: Value,
        args: Vec<Value>,
        result: Value,
    },
    PropertyCall {
        object: Value,
        property: Value,
        args: Vec<Value>,
        result: Value,
    },

    // Property and Index Access
    PropertyGet {
        dst: Value,
        object: Value,
        property: Value,
    },
    PropertySet {
        object: Value,
        property: Value,
        value: Value,
    },
    IndexGet {
        dst: Value,
        object: Value,
        index: Value,
    },
    IndexSet {
        object: Value,
        index: Value,
        value: Value,
    },
    /// CreateDataPropertyOrThrow(object, key, value) — 对象字面量的属性
    /// （ES 12.2.6.8）：永远建**自己的数据属性**，不走 [[Set]]，所以原型链上
    /// 同名的只读/访问器属性不会让 { x: 1 } 失败。
    DefineOwn {
        object: Value,
        key: Value,
        value: Value,
    },
    PropertyDelete {
        dst: Value,
        object: Value,
        property: Value,
    },
    IndexDelete {
        dst: Value,
        object: Value,
        index: Value,
    },
    /// Materialise the `arguments` object of the enclosing function.
    Arguments {
        dst: Value,
    },
    /// Write into the global (environment) binding of `name`.
    StoreEnv {
        binding: u32,
        value: Value,
    },

    // Collection / Structural Operations
    MakeArray {
        dst: Value,
    },
    ArrayPush {
        array: Value,
        value: Value,
    },
    /// Append every element of `src` to `array` (`[...src]`).
    ///
    /// Doing this in one instruction keeps the loop inside the VM. A lowered JS
    /// loop is now *correct* — values live across a block boundary are handed
    /// over through memory (see `codegen::Codegen::store_jump_args`) — but a
    /// single opcode is still cheaper: fewer basic blocks, fewer phi parameters
    /// and fewer block-boundary reloads.
    /// Turn the element just appended into a **hole** (`[1,,2]`).
    ///
    /// A hole is not an element: `flat`, `forEach`, `join` and friends skip it.
    /// Pushing `undefined` instead made `[1,,2].flat()` answer `[1,undefined,2]`
    /// where every host answers `[1,2]`. The hole is always the last index, so
    /// this carries no index — which also keeps it right when a spread before it
    /// shifted the positions.
    MarkHole {
        array: Value,
    },
    ArrayPushSpread {
        array: Value,
        src: Value,
    },
    MakeObject {
        dst: Value,
    },
    /// The cached template object of a tagged-template call site (ES
    /// `GetTemplateObject`): `site` indexes `IrUnit::templates`.
    MakeTemplate {
        dst: Value,
        site: u32,
    },

    // Iteration Instructions
    /// `yield*`: record the delegate so an abrupt completion can close it.
    DelegateOpen {
        iter: Value,
    },
    /// `yield*` finished; drop the record.
    DelegateClose {
        iter: Value,
    },
    MakeIterator {
        dst: Value,
        src: Value,
    },
    IterateNext {
        item: Value,
        has_next: Value,
        iter: Value,
    },
    /// Signal early exit (break) to a protocol iterator: calls
    /// `iterator.return()` if present. No-op for native iterators.
    IteratorClose {
        iter: Value,
    },
    /// ES `RequireObjectCoercible(src)`: reject `undefined` / `null` before an
    /// object destructuring pattern reads anything.
    RequireObjectCoercible {
        src: Value,
    },
    /// `yield expr` / `yield`: suspend the enclosing generator.
    ///
    /// `src` is the yielded value (absent means `undefined`). `dst` receives
    /// the value the *next* `next(v)` call sends back in, so the resume path
    /// writes it once the frame has been restored.
    Yield {
        dst: Value,
        src: Option<Value>,
    },
    /// `await expr`: run `expr`, wait for it to settle, and yield its
    /// fulfilment value (or rethrow its reason). Only valid inside an `async`
    /// function.
    ///
    /// The engine has no event loop, so "wait" means draining the microtask
    /// queue until the promise is settled — which always terminates here,
    /// because a promise can only ever be settled by one of those jobs.
    Await {
        dst: Value,
        src: Option<Value>,
    },
    /// ES ToString: primitives directly; objects via ToPrimitive("string").
    ToString {
        dst: Value,
        src: Value,
    },
    /// End of a generator's parameter prologue (ES 9.2.12
    /// `FunctionDeclarationInstantiation`).
    ///
    /// A generator function binds its parameters when it is **called**, not when
    /// it is first resumed: `function* f([[x]]) {}` must throw `TypeError` from
    /// `f([null])` itself, before the caller ever sees the generator object.
    /// The VM therefore builds the frame at call time and stops at this
    /// instruction, parking the frame until the first `next()` continues right
    /// after it. Ordinary functions never carry it.
    PrologueEnd,
    /// Rest parameter: collect arguments[from..] into a fresh array.
    MakeRest {
        dst: Value,
        from: usize,
    },
    /// Call with a dynamic argument list taken from an array value.
    CallSpread {
        result: Value,
        callee: Value,
        this: Value,
        args: Value,
    },
    /// `super(...)`: a call whose callee frame inherits the caller's
    /// `new.target` (ES `SuperCall` → `Construct(func, args, newTarget)`).
    CallSuper {
        result: Value,
        callee: Value,
        this: Value,
        args: Value,
    },
    /// `new` with a dynamic argument list taken from an array value.
    NewSpread {
        dst: Value,
        constructor: Value,
        args: Value,
    },

    // Control Flow Instructions
    Return {
        value: Option<Value>,
    },
    BrIf {
        condition: Value,
        true_blk: Value,
        false_blk: Value,
        true_args: Vec<Value>,
        false_args: Vec<Value>,
    },
    Jump {
        dst: Value,
        args: Vec<Value>,
    },
    Halt {
        value: Option<Value>,
    },

    // Exception Handling Instructions
    PushSeh {
        handler: BlockId,
        finally: Option<BlockId>,
        /// 受保护区域的**入口块**（`try` 体的第一个块）。
        ///
        /// 它同时是这条区域在「区域表」里的**身份**：`PopSeh { region }` 用同一个块 id
        /// 认领它，于是"哪条 `EndTry` 收的是哪条 `Try`"是**结构化**的，不再靠扫指令流 +
        /// 深度计数。后者已被实测证伪（有的 `Try` 根本没有 `EndTry` —— 体以终结指令结束时
        /// `lower_try` 不会发射 `PopSeh`），见 `docs/archive/architecture-redesign.md` §10.3。
        body: BlockId,
    },
    /// 正常退出受保护区域。`region` 指回 `PushSeh.body`：**配对靠身份，不靠嵌套深度**。
    PopSeh {
        region: BlockId,
    },
    Throw {
        value: Value,
        args: Vec<Value>,
    },
    LoadException {
        dst: Value,
    },
    ResumeException {
        args: Vec<Value>,
        /// 这条 finally 属于哪条区域（`PushSeh.body`，即 `try` 体入口块）。
        ///
        /// 运行期 `ResumeExc` 靠它在 `seh_stack` 上**按身份**认领记录：
        /// 递归调用下同一条 `try` 会同时存在多条记录（每条一个栈帧），
        /// 而正常完成路径上这条finally自己的记录还**一定**在栈上（`EndTry`
        /// 保留它），所以"栈顶就是我的"这个推断在嵌套/递归下不成立。
        region: BlockId,
    },
    /// Delayed jump for break/continue inside try-finally.
    /// Pops SEH records and executes finally blocks before jumping to target.
    DelayedJump {
        target: BlockId,
        seh_depth: usize, // Number of SEH records to pop
    },

    // JS-specific Instructions
    TypeOf {
        dst: Value,
        src: Value,
    },
    /// `typeof name` for a name that may not be resolvable at compile time.
    /// Unlike `LoadEnv` it yields `"undefined"` instead of throwing.
    TypeOfEnv {
        dst: Value,
        binding: u32,
    },
    New {
        dst: Value,
        constructor: Value,
        args: Vec<Value>,
    },
    LoadThis {
        dst: Value,
    },
    /// Read the current frame's `new.target` (undefined for a plain call).
    LoadNewTarget {
        dst: Value,
    },
    /// Read the function object whose body is running (the VM's active frame
    /// callee). `super` uses it to find the home object recorded on the class
    /// member at definition time.
    LoadCurrentFunction {
        dst: Value,
    },
    MakeFuncObj {
        dst: Value,
        func_id: Value,
    },
    /// MakeArrowFuncObj - Create a function object for arrow function with captured `this`
    MakeArrowFuncObj {
        dst: Value,
        func_id: Value,
        captured_this: Value,
    },
    /// MakeCell - Bind the shared cell of a captured function-local in the
    /// current frame's environment (see `ClosureVar`).
    MakeCell {
        binding: u32,
    },
    /// PopEnvCell - retire the innermost cell of `binding` when a block exits.
    ///
    /// A block-scoped `let` captured by a closure gets a live cell at the point
    /// the closure is created; the cell must stop shadowing an outer binding of
    /// the same name when the block ends (P2 §2.5).
    PopEnvCell {
        binding: u32,
    },
    /// DeclareGlobalVar - create a global binding for a hoisted `var` without
    /// overwriting an existing property (ES `CreateGlobalVarBinding`, P2 §2.6).
    DeclareGlobalVar {
        binding: u32,
    },
    /// ClosureVar - Capture the cell named `name` for the next Make*FuncObj.
    ///
    /// `fallback` says what to do when no cell of that name is in scope: with
    /// `true` the operand value is copied into a fresh cell (the name is a real
    /// local binding — a block-scoped one, whose per-iteration semantics the
    /// copy preserves); with `false` the name is left alone so it resolves
    /// through the global environment at run time.
    ClosureVar {
        binding: u32,
        value: Value,
        fallback: bool,
    },
}

impl Instruction {
    pub fn is_terminator(&self) -> bool {
        matches!(
            self,
            Instruction::Halt { .. }
                | Instruction::Return { .. }
                | Instruction::Jump { .. }
                | Instruction::BrIf { .. }
                | Instruction::Throw { .. }
                | Instruction::DelayedJump { .. }
        )
    }

    pub fn is_call(&self) -> bool {
        matches!(
            self,
            Instruction::Call { .. }
                | Instruction::CallEx { .. }
                | Instruction::CallNative { .. }
                | Instruction::PropertyCall { .. }
                | Instruction::New { .. }
        )
    }

    pub fn defined_and_used_vars(&self) -> (Vec<Variable>, Vec<Variable>) {
        let (defined, used) = self.defined_and_used();
        (
            defined
                .iter()
                .filter(|v| v.is_var())
                .map(|v| v.to_variable())
                .collect::<Vec<_>>(),
            used.iter()
                .filter(|v| v.is_var())
                .map(|v| v.to_variable())
                .collect::<Vec<_>>(),
        )
    }

    fn defined_and_used(&self) -> (Vec<Value>, Vec<Value>) {
        match self {
            Instruction::LoadArg { dst, .. } => (vec![*dst], vec![]),
            Instruction::LoadConst { dst, .. } => (vec![*dst], vec![]),
            Instruction::MakeRegExp { dst, source, flags } => {
                (vec![*dst], vec![*source, *flags])
            }
            Instruction::DeclareLexical { .. } => (vec![], vec![]),
            Instruction::SetFunctionName { func, name, .. } => (vec![], vec![*func, *name]),
            Instruction::InitLexical { binding: _, value } => (vec![], vec![*value]),
            Instruction::LoadEnv { dst, .. } => (vec![*dst], vec![]),
            Instruction::Move { dst, src } => (vec![*dst], vec![*src]),
            Instruction::UnaryOp { op: _, dst, src } => (vec![*dst], vec![*src]),
            Instruction::BinaryOp {
                op: _,
                dst,
                lhs,
                rhs,
            } => (vec![*dst], vec![*lhs, *rhs]),
            Instruction::Call { func, args, result } => {
                let mut used = vec![*func];
                used.extend(args.iter().cloned());
                (vec![*result], used)
            }
            Instruction::CallEx {
                callable,
                args,
                result,
            } => {
                let mut used = vec![*callable];
                used.extend(args.iter().cloned());
                (vec![*result], used)
            }
            Instruction::CallNative { func, args, result } => {
                let mut used = vec![*func];
                used.extend(args.iter().cloned());
                (vec![*result], used)
            }
            Instruction::PropertyGet {
                dst,
                object,
                property,
            } => (vec![*dst], vec![*object, *property]),
            Instruction::PropertySet {
                object,
                property,
                value,
            } => (vec![], vec![*object, *property, *value]),
            Instruction::PropertyCall {
                object,
                property,
                args,
                result,
            } => {
                let mut used = vec![*object, *property];
                used.extend(args.iter().cloned());
                (vec![*result], used)
            }
            Instruction::Return { value } => (vec![], value.iter().cloned().collect()),
            Instruction::BrIf {
                condition,
                true_blk,
                false_blk,
                true_args,
                false_args,
            } => {
                let mut used = vec![*condition, *true_blk, *false_blk];
                used.extend(true_args.iter().cloned());
                used.extend(false_args.iter().cloned());
                (vec![], used)
            }
            Instruction::Jump { dst, args } => {
                let mut used = vec![*dst];
                used.extend(args.iter().cloned());
                (vec![], used)
            }
            Instruction::MakeIterator {
                src: iter,
                dst: result,
            } => (vec![*result], vec![*iter]),
            Instruction::DelegateOpen { iter } => (vec![], vec![*iter]),
            Instruction::DelegateClose { iter } => (vec![], vec![*iter]),
            Instruction::IterateNext {
                iter,
                item,
                has_next,
            } => (vec![*item, *has_next], vec![*iter]),
            Instruction::IteratorClose { iter } => (vec![], vec![*iter]),
            Instruction::RequireObjectCoercible { src } => (vec![], vec![*src]),
            Instruction::Yield { dst, src } => (vec![*dst], src.iter().copied().collect()),
            Instruction::Await { dst, src } => (vec![*dst], src.iter().copied().collect()),
            Instruction::ToString { dst, src } => (vec![*dst], vec![*src]),
            Instruction::MakeRest { dst, .. } => (vec![*dst], vec![]),
            Instruction::CallSpread {
                result,
                callee,
                this,
                args,
            } => (vec![*result], vec![*callee, *this, *args]),
            Instruction::CallSuper {
                result,
                callee,
                this,
                args,
            } => (vec![*result], vec![*callee, *this, *args]),
            Instruction::NewSpread {
                dst,
                constructor,
                args,
            } => (vec![*dst], vec![*constructor, *args]),
            Instruction::MakeArray { dst } => (vec![*dst], vec![]),
            Instruction::MarkHole { array } => (vec![], vec![*array]),
            Instruction::ArrayPush { array, value } => (vec![], vec![*array, *value]),
            Instruction::ArrayPushSpread { array, src } => (vec![], vec![*array, *src]),
            Instruction::MakeObject { dst } => (vec![*dst], vec![]),
            Instruction::MakeTemplate { dst, .. } => (vec![*dst], vec![]),
            Instruction::IndexGet { dst, object, index } => (vec![*dst], vec![*object, *index]),
            Instruction::IndexSet {
                object,
                index,
                value,
            } => (vec![], vec![*object, *index, *value]),
            Instruction::DefineOwn {
                object,
                key,
                value,
            } => (vec![], vec![*object, *key, *value]),
            Instruction::PropertyDelete {
                dst,
                object,
                property,
            } => (vec![*dst], vec![*object, *property]),
            Instruction::IndexDelete {
                dst,
                object,
                index,
            } => (vec![*dst], vec![*object, *index]),
            Instruction::Arguments { dst } => (vec![*dst], vec![]),
            Instruction::StoreEnv { binding: _, value } => (vec![], vec![*value]),
            Instruction::Halt { value } => (vec![], value.iter().cloned().collect()),
            Instruction::PushSeh { .. } => (vec![], vec![]),
            Instruction::PopSeh { .. } => (vec![], vec![]),
            Instruction::PrologueEnd => (vec![], vec![]),
            Instruction::Throw { value, args } => {
                let mut used = vec![*value];
                used.extend(args.iter().cloned());
                (vec![], used)
            }
            Instruction::LoadException { dst } => (vec![*dst], vec![]),
            // `resume_exception` hands its arguments over to the outer handler's
            // phi parameters, exactly like `throw` does; codegen reads those
            // values when emitting the moves, so they must count as uses.
            Instruction::ResumeException { args, .. } => {
                (vec![], args.iter().cloned().collect())
            }
            Instruction::DelayedJump { .. } => (vec![], vec![]),
            Instruction::TypeOf { dst, src } => (vec![*dst], vec![*src]),
            Instruction::TypeOfEnv { dst, .. } => (vec![*dst], vec![]),
            Instruction::New {
                dst,
                constructor,
                args,
            } => {
                let mut used = vec![*constructor];
                used.extend(args.iter().cloned());
                (vec![*dst], used)
            }
            Instruction::LoadThis { dst } => (vec![*dst], vec![]),
            Instruction::LoadNewTarget { dst } => (vec![*dst], vec![]),
            Instruction::LoadCurrentFunction { dst } => (vec![*dst], vec![]),
            Instruction::MakeFuncObj { dst, func_id } => (vec![*dst], vec![*func_id]),
            Instruction::MakeArrowFuncObj {
                dst,
                func_id,
                captured_this,
            } => (vec![*dst], vec![*func_id, *captured_this]),
            Instruction::ClosureVar {
                binding: _,
                value,
                fallback: _,
            } => (vec![], vec![*value]),
            Instruction::MakeCell { .. } => (vec![], vec![]),
            Instruction::PopEnvCell { .. } => (vec![], vec![]),
            Instruction::DeclareGlobalVar { .. } => (vec![], vec![]),
        }
    }
}

impl std::fmt::Display for Instruction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Instruction::LoadArg { dst, index } => {
                write!(f, "{dst} = load_arg {index}")
            }
            Instruction::LoadConst { dst, const_id: src } => {
                write!(f, "{dst} = load_const {src}")
            }
            Instruction::MakeRegExp { dst, source, flags } => {
                write!(f, "make_regexp {dst}, {source}, {flags}")
            }
            Instruction::DeclareLexical { binding } => write!(f, "declare_lexical #{binding}"),
            Instruction::InitLexical { binding, value } => {
                write!(f, "init_lexical #{binding}, {value}")
            }
            Instruction::SetFunctionName { func, name, prefix } => {
                if let Some(prefix) = prefix {
                    write!(f, "set_function_name {func}, {prefix} + {name}")
                } else {
                    write!(f, "set_function_name {func}, {name}")
                }
            }
            Instruction::LoadEnv { dst, binding } => {
                write!(f, "{dst} = load_env #{binding}")
            }
            Instruction::Move { dst, src } => {
                write!(f, "{dst} = move {src}")
            }
            Instruction::UnaryOp { op, dst, src } => {
                write!(f, "{dst} = {op} {src}")
            }
            Instruction::BinaryOp { op, dst, lhs, rhs } => {
                write!(f, "{dst} = {op} {lhs}, {rhs}")
            }
            Instruction::Call {
                func,
                args,
                result: dst,
            } => {
                write!(f, "{dst} = call {func} ")?;
                for arg in args {
                    write!(f, ", {arg}")?;
                }
                Ok(())
            }
            Instruction::CallEx {
                callable,
                args,
                result: dst,
            } => {
                write!(f, "{dst} = call_ex {callable} ")?;
                for arg in args {
                    write!(f, ", {arg}")?;
                }
                Ok(())
            }
            Instruction::CallNative {
                func,
                args,
                result: dst,
            } => {
                write!(f, "{dst} = call_native {func}")?;
                for arg in args {
                    write!(f, ", {arg}")?;
                }
                Ok(())
            }
            Instruction::PropertyGet {
                dst,
                object,
                property,
            } => {
                write!(f, "{dst} = prop_get {object}.{property}")
            }
            Instruction::PropertySet {
                object,
                property,
                value,
            } => {
                write!(f, "prop_set {object}.{property} {value}")
            }
            Instruction::PropertyCall {
                object,
                property,
                args,
                result: dst,
            } => {
                write!(f, "{dst} = prop_call {object}.{property}")?;
                for arg in args {
                    write!(f, " ,{arg}")?;
                }
                Ok(())
            }
            Instruction::Return { value } => {
                write!(f, "return")?;
                if let Some(value) = value {
                    write!(f, " {value}")?;
                }
                Ok(())
            }
            Instruction::Jump { dst, args } => {
                write!(f, "jump {dst}")?;
                if !args.is_empty() {
                    write!(f, "(")?;
                    for (i, arg) in args.iter().enumerate() {
                        write!(f, "{arg}")?;
                        if i != args.len() - 1 {
                            write!(f, ", ")?;
                        }
                    }
                    write!(f, ")")?;
                }
                Ok(())
            }
            Instruction::BrIf {
                condition,
                true_blk,
                false_blk,
                true_args,
                false_args,
            } => {
                write!(f, "br_if {condition}, ")?;
                write!(f, "{true_blk}")?;
                if !true_args.is_empty() {
                    write!(f, "(")?;
                    for (i, arg) in true_args.iter().enumerate() {
                        write!(f, "{arg}")?;
                        if i != true_args.len() - 1 {
                            write!(f, ", ")?;
                        }
                    }
                    write!(f, ")")?;
                }
                write!(f, ", ")?;
                write!(f, "{false_blk}")?;
                if !false_args.is_empty() {
                    write!(f, "(")?;
                    for (i, arg) in false_args.iter().enumerate() {
                        write!(f, "{arg}")?;
                        if i != false_args.len() - 1 {
                            write!(f, ", ")?;
                        }
                    }
                    write!(f, ")")?;
                }
                Ok(())
            }
            Instruction::MakeIterator { src, dst } => {
                write!(f, "{dst} = make_iterator {src}")
            }
            Instruction::DelegateOpen { iter } => write!(f, "delegate_open {iter}"),
            Instruction::DelegateClose { iter } => write!(f, "delegate_close {iter}"),
            Instruction::IteratorClose { iter } => {
                write!(f, "iterator_close {iter}")
            }
            Instruction::RequireObjectCoercible { src } => {
                write!(f, "require_object_coercible {src}")
            }
            Instruction::Yield { dst, src } => match src {
                Some(src) => write!(f, "{dst} = yield {src}"),
                None => write!(f, "{dst} = yield"),
            },
            Instruction::Await { dst, src } => match src {
                Some(src) => write!(f, "{dst} = await {src}"),
                None => write!(f, "{dst} = await"),
            },
            Instruction::ToString { dst, src } => {
                write!(f, "{dst} = to_string {src}")
            }
            Instruction::MakeRest { dst, from } => {
                write!(f, "{dst} = make_rest {from}")
            }
            Instruction::CallSpread {
                result,
                callee,
                this,
                args,
            } => {
                write!(f, "{result} = call_spread {callee}, {this}, {args}")
            }
            Instruction::CallSuper {
                result,
                callee,
                this,
                args,
            } => {
                write!(f, "{result} = call_super {callee}, {this}, {args}")
            }
            Instruction::NewSpread {
                dst,
                constructor,
                args,
            } => {
                write!(f, "{dst} = new_spread {constructor}, {args}")
            }
            Instruction::IterateNext {
                iter,
                item,
                has_next,
            } => {
                write!(f, "{item}, {has_next} = iterate_next {iter}")
            }
            Instruction::MakeArray { dst: array } => {
                write!(f, "{array} = make_array")
            }
            Instruction::MarkHole { array } => {
                write!(f, "mark_hole {array}")
            }
            Instruction::ArrayPush { array, value } => {
                write!(f, "array_push {array}, {value}")
            }
            Instruction::ArrayPushSpread { array, src } => {
                write!(f, "array_push_spread {array}, {src}")
            }
            Instruction::MakeTemplate { dst, site } => {
                write!(f, "{dst} = make_template {site}")
            }
            Instruction::MakeObject { dst } => {
                write!(f, "{dst} = make_object")
            }
            Instruction::IndexGet { dst, object, index } => {
                write!(f, "{dst} = index_get {object}[{index}]")
            }
            Instruction::IndexSet {
                object,
                index,
                value,
            } => {
                write!(f, "{object}[{index}] = index_set {value}")
            }
            Instruction::DefineOwn {
                object,
                key,
                value,
            } => {
                write!(f, "{object}[{key}] = define_own {value}")
            }
            Instruction::PropertyDelete {
                dst,
                object,
                property,
            } => {
                write!(f, "{dst} = prop_delete {object}.{property}")
            }
            Instruction::IndexDelete {
                dst,
                object,
                index,
            } => {
                write!(f, "{dst} = index_delete {object}[{index}]")
            }
            Instruction::StoreEnv { binding, value } => {
                write!(f, "store_env #{binding}, {value}")
            }
            Instruction::Arguments { dst } => {
                write!(f, "{dst} = arguments")
            }
            Instruction::Halt { value } => match value {
                Some(v) => write!(f, "halt {v}"),
                None => write!(f, "halt"),
            },
            Instruction::PushSeh {
                handler,
                finally,
                body,
            } => {
                write!(f, "push_seh {handler} (body {body})")?;
                if let Some(finally_blk) = finally {
                    write!(f, ", finally {finally_blk}")?;
                }
                Ok(())
            }
            Instruction::PopSeh { region } => write!(f, "pop_seh {region}"),
            Instruction::PrologueEnd => write!(f, "prologue_end"),
            Instruction::Throw { value, args } => {
                write!(f, "throw {value}")?;
                if !args.is_empty() {
                    write!(f, "(")?;
                    for (i, arg) in args.iter().enumerate() {
                        write!(f, "{arg}")?;
                        if i != args.len() - 1 {
                            write!(f, ", ")?;
                        }
                    }
                    write!(f, ")")?;
                }
                Ok(())
            }
            Instruction::LoadException { dst } => {
                write!(f, "{dst} = load_exception")
            }
            Instruction::ResumeException { region, .. } => {
                write!(f, "resume_exception {region}")
            }
            Instruction::DelayedJump { target, seh_depth } => {
                write!(f, "delayed_jump {target} (seh_depth={seh_depth})")
            }
            Instruction::TypeOf { dst, src } => {
                write!(f, "{dst} = typeof {src}")
            }
            Instruction::TypeOfEnv { dst, binding } => {
                write!(f, "{dst} = typeof_env #{binding}")
            }
            Instruction::New {
                dst,
                constructor,
                args,
            } => {
                write!(f, "{dst} = new {constructor}")?;
                if !args.is_empty() {
                    write!(f, "(")?;
                    for (i, arg) in args.iter().enumerate() {
                        write!(f, "{arg}")?;
                        if i != args.len() - 1 {
                            write!(f, ", ")?;
                        }
                    }
                    write!(f, ")")?;
                }
                Ok(())
            }
            Instruction::LoadThis { dst } => {
                write!(f, "{dst} = load_this")
            }
            Instruction::LoadNewTarget { dst } => {
                write!(f, "{dst} = load_new_target")
            }
            Instruction::LoadCurrentFunction { dst } => {
                write!(f, "{dst} = load_current_function")
            }
            Instruction::MakeFuncObj { dst, func_id } => {
                write!(f, "{dst} = make_func_obj {func_id}")
            }
            Instruction::MakeArrowFuncObj {
                dst,
                func_id,
                captured_this,
            } => {
                write!(f, "{dst} = make_arrow_func_obj {func_id} {captured_this}")
            }
            Instruction::ClosureVar {
                binding,
                value,
                fallback,
            } => {
                write!(f, "closure_var #{binding}, {value}")?;
                if !fallback {
                    write!(f, " (no-fallback)")
                } else {
                    Ok(())
                }
            }
            Instruction::MakeCell { binding } => write!(f, "make_cell #{binding}"),
            Instruction::PopEnvCell { binding } => write!(f, "pop_env_cell #{binding}"),
            Instruction::DeclareGlobalVar { binding } => {
                write!(f, "declare_global_var #{binding}")
            }
        }
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct Name(pub(crate) Option<String>);

impl Name {
    pub fn new(name: impl ToString) -> Self {
        Self(Some(name.to_string()))
    }

    pub fn anonymous() -> Self {
        Self(None)
    }

    pub fn is_anonymous(&self) -> bool {
        self.0.is_none()
    }
}

impl From<Option<String>> for Name {
    fn from(value: Option<String>) -> Self {
        Self(value)
    }
}

impl From<String> for Name {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for Name {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl Default for Name {
    fn default() -> Self {
        Self::anonymous()
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.as_deref().unwrap_or("<anonymous>"))
    }
}
