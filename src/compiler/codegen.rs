use std::collections::HashMap;

use log::debug;

use super::ir::{BlockId, ControlFlowGraph, Instruction, Value, Variable};
use crate::bytecode::{AbsPc, EhRegion, Instr, Operand, Register, RelPc};

use super::frame_slots::FrameSlots;

type PatchFn = Box<dyn Fn(&mut Codegen)>;

/// 一条受保护区域的**声明**：块 id 形式，来自 IR 的 `PushSeh` / `PopSeh`。
///
/// 布局完成后用 `block_map` 解析成 pc（见 `Codegen::resolve_eh_regions`）。
/// 之所以先留声明再解析：`PushSeh` 发在**跳进 `try` 体之前的那条指令流位置**上，
/// 而 `try` 体的入口块要等布局才知道落在哪个 pc；`EndTry` 更是在体降级完之后才发射。
#[derive(Debug, Clone, Copy)]
struct EhDecl {
    /// 区域身份 = `try` 体入口块（`PushSeh.body`）。
    body: isize,
    /// `Try` 指令自己的 pc（运行期登记处理点的位置，也是 `start`）。
    try_pc: isize,
    /// 处理器块：有 `catch` 时是 catch 块，否则是 finally 块（与 ChakraCore 同构）。
    handler: isize,
    /// `finally` 块（没有则为 `None`）。
    finally: Option<isize>,
}

pub struct Codegen {
    /// 帧槽分配（内存驻留语义：每个变量一个固定栈槽）。
    slots: FrameSlots,
    codes: Vec<Instr>,
    block_map: HashMap<isize, isize>,
    inst_index: usize,
    throw_to_handlers: HashMap<BlockId, Vec<BlockId>>,
    /// EH 区域声明（顺序即 `Try` 的发射顺序）。
    eh_decls: Vec<EhDecl>,
    /// `(区域身份块 id, 该 `EndTry` 的 pc)`。**一条区域可以有 0/1/2 个**：
    /// `try` 体的正常退出与 `catch` 的正常退出各发射一次 `PopSeh`。
    eh_exits: Vec<(isize, isize)>,
    /// 解析好的区域表（`generate_code` 末尾填好，供 `eh_regions()` 取）。
    eh_regions: Vec<EhRegion>,
}

impl Codegen {
    pub fn new(throw_to_handlers: HashMap<BlockId, Vec<BlockId>>) -> Self {
        Self {
            slots: FrameSlots::new(),
            codes: Vec::new(),
            block_map: HashMap::new(),
            inst_index: 0,
            throw_to_handlers,
            eh_decls: Vec::new(),
            eh_exits: Vec::new(),
            eh_regions: Vec::new(),
        }
    }

    pub fn generate_code(&mut self, cfg: ControlFlowGraph) -> &[Instr] {
        // debug ir
        log::debug!("=== IR CFG ===");
        for block in cfg.blocks() {
            log::debug!("B{} (params: {:?}):", block.id(), block.params());
            for inst in block.instructions() {
                log::debug!("  {}", inst);
            }
        }
        log::debug!("=== end IR ===");
        let block_layout = cfg.loop_root_reverse_postorder_layout2();

        let mut patchs: Vec<PatchFn> = Vec::new();

        // alloc stack frame, need rewrite with actual stack size
        // rsp = rsp + stack_size
        let pos = self.codes.len();
        patchs.push(Box::new(move |this: &mut Self| {
            // 帧大小要等所有变量都拿到槽位才知道，所以先发射占位再回填。
            if let Instr::AddC { value, .. } = &mut this.codes[pos] {
                *value = Operand::new_immd(this.slots.stack_size() as isize);
            }
        }));
        // placeholder
        self.codes.push(Instr::AddC { dst: Operand::Register(Register::Rsp), src: Operand::Register(Register::Rsp), value: Operand::new_immd(0) });

        for block in block_layout.iter(&cfg) {
            self.block_map
                .insert(block.id().as_usize() as isize, self.codes.len() as isize);

            for inst in block.instructions() {
                debug!("inst[{}]: {inst:?}", self.inst_index);

                match inst.clone() {
                    // Function Call Instructions
                    Instruction::Call { func, args, result } => {
                        self.gen_call(func, &args, result);
                    }
                    Instruction::CallEx {
                        callable,
                        args,
                        result,
                    } => {
                        self.gen_call_ex(callable, &args, result);
                    }
                    Instruction::CallNative { func, args, result } => {
                        self.gen_call_native(func, &args, result);
                    }
                    Instruction::PropertyCall {
                        object,
                        property,
                        args,
                        result,
                    } => {
                        self.gen_prop_call(object, property, &args, result);
                    }

                    // Load and Move Instructions
                    Instruction::LoadArg { dst, index } => {
                        let dst = self.gen_operand(dst);
                        let stack = self.slots.load_arg(index);
                        self.codes.push(Instr::Mov { dst: dst, src: Operand::new_stack(stack) });
                    }
                    Instruction::LoadConst { dst, const_id } => {
                        let dst = self.gen_operand(dst);

                        self.codes.push(Instr::LoadConst { dst: dst, index: const_id.to_operand() });
                    }
                    Instruction::MakeRegExp { dst, source, flags } => {
                        let dst = self.gen_operand(dst);
                        let source = self.gen_operand(source);
                        let flags = self.gen_operand(flags);
                        self.codes.push(Instr::MakeRegExp { dst: dst, source: source, flags: flags });
                    }
                    Instruction::DeclareLexical { binding } => {
                        self.codes.push(Instr::DeclareLexical {
                            name: Operand::new_immd(binding as isize),
                        });
                    }
                    Instruction::InitLexical { binding, value } => {
                        let value = self.gen_operand(value);
                        self.codes.push(Instr::InitLexical {
                            name: Operand::new_immd(binding as isize),
                            value,
                        });
                    }
                    Instruction::SetFunctionName {
                        func,
                        name,
                        prefix,
                    } => {
                        let func = self.gen_operand(func);
                        let name = self.gen_operand(name);
                        if let Some(prefix) = prefix {
                            let prefix = self.gen_operand(prefix);
                            self.codes.push(Instr::SetFunctionNamePrefixed {
                                func,
                                name,
                                prefix,
                            });
                        } else {
                            self.codes
                                .push(Instr::SetFunctionName { func, name });
                        }
                    }
                    Instruction::LoadEnv { dst, binding } => {
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::LoadEnv {
                            dst,
                            name: Operand::new_immd(binding as isize),
                        });
                    }
                    Instruction::Move { dst, src } => {
                        let src = self.gen_operand(src);
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::Mov { dst: dst, src: src });
                    }

                    // Unary and Binary Operators
                    Instruction::UnaryOp { op, dst, src } => {
                        let src = self.gen_operand(src);
                        let dst = self.gen_operand(dst);

                        self.codes.push(Instr::unary(op, dst, src));
                    }
                    Instruction::BinaryOp { op, dst, lhs, rhs } => {
                        let src1 = self.gen_operand(lhs);
                        let src2 = self.gen_operand(rhs);
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::binary(op, dst, src1, src2));
                    }

                    // Collection / Structural Operations
                    Instruction::MakeArray { dst } => {
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::MakeArray { dst: dst });
                    }
                    Instruction::ArrayPushSpread { array, src } => {
                        let array = self.gen_operand(array);
                        let src = self.gen_operand(src);
                        self.codes.push(Instr::ArrayPushSpread { array: array, src: src });
                    }
                    Instruction::MarkHole { array } => {
                        let array = self.gen_operand(array);
                        self.codes.push(Instr::MarkHole { array: array });
                    }
                    Instruction::ArrayPush { array, value } => {
                        let array = self.gen_operand(array);
                        let value = self.gen_operand(value);
                        self.codes
                            .push(Instr::ArrayPush { array: array, value: value });
                    }
                    Instruction::MakeTemplate { dst, site } => {
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::MakeTemplate {
                            dst: dst,
                            site: Operand::new_immd(site as isize),
                        });
                    }
                    Instruction::MakeObject { dst } => {
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::MakeObject { dst: dst });
                    }
                    Instruction::IndexSet {
                        object,
                        index: idx,
                        value,
                    } => {
                        let object = self.gen_operand(object);
                        let idx = self.gen_operand(idx);
                        let value = self.gen_operand(value);
                        self.codes
                            .push(Instr::IndexSet { object: object, index: idx, value: value });
                    }
                    Instruction::DefineOwn {
                        object,
                        key,
                        value,
                    } => {
                        let object = self.gen_operand(object);
                        let key = self.gen_operand(key);
                        let value = self.gen_operand(value);
                        self.codes
                            .push(Instr::DefineOwn { object: object, key: key, value: value });
                    }
                    Instruction::IndexGet {
                        dst,
                        object,
                        index: idx,
                    } => {
                        let dst = self.gen_operand(dst);
                        let object = self.gen_operand(object);
                        let idx = self.gen_operand(idx);
                        self.codes
                            .push(Instr::IndexGet { dst: dst, object: object, index: idx });
                    }
                    Instruction::PropertyGet {
                        dst,
                        object,
                        property,
                    } => {
                        let dst = self.gen_operand(dst);
                        let object = self.gen_operand(object);
                        let property = self.gen_operand(property);
                        self.codes
                            .push(Instr::PropGet { dst: dst, object: object, property: property });
                    }
                    Instruction::PropertyDelete {
                        dst,
                        object,
                        property,
                    } => {
                        let dst = self.gen_operand(dst);
                        let object = self.gen_operand(object);
                        let property = self.gen_operand(property);
                        self.codes.push(Instr::PropDelete { dst: dst, object: object, property: property });
                    }
                    Instruction::IndexDelete {
                        dst,
                        object,
                        index,
                    } => {
                        let dst = self.gen_operand(dst);
                        let object = self.gen_operand(object);
                        let index = self.gen_operand(index);
                        self.codes
                            .push(Instr::IndexDelete { dst: dst, object: object, index: index });
                    }
                    Instruction::StoreEnv { binding, value } => {
                        let value = self.gen_operand(value);
                        self.codes.push(Instr::StoreEnv {
                            name: Operand::new_immd(binding as isize),
                            value,
                        });
                    }
                    Instruction::Arguments { dst } => {
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::Arguments { dst: dst });
                    }
                    Instruction::PropertySet {
                        object,
                        property,
                        value,
                    } => {
                        let object = self.gen_operand(object);
                        let property = self.gen_operand(property);
                        let value = self.gen_operand(value);
                        self.codes
                            .push(Instr::PropSet { object: object, property: property, value: value });
                    }

                    // Iteration Instructions
                    Instruction::DelegateOpen { iter } => {
                        let iter = self.gen_operand(iter);
                        self.codes
                            .push(Instr::DelegateOpen { iter: iter });
                    }
                    Instruction::DelegateClose { iter } => {
                        let iter = self.gen_operand(iter);
                        self.codes
                            .push(Instr::DelegateClose { iter: iter });
                    }
                    Instruction::MakeIterator {
                        src: iter,
                        dst: result,
                    } => {
                        let src = self.gen_operand(iter);
                        let dst = self.gen_operand(result);
                        self.codes
                            .push(Instr::MakeIter { dst: dst, src: src });
                    }
                    Instruction::IteratorClose { iter, mode } => {
                        let iter = self.gen_operand(iter);
                        self.codes.push(Instr::IterClose {
                            iter,
                            mode: Operand::Immd(mode as isize),
                        });
                    }
                    Instruction::RequireObjectCoercible { src } => {
                        let src = self.gen_operand(src);
                        self.codes
                            .push(Instr::RequireObjectCoercible { src: src });
                    }
                    Instruction::Yield { dst, src } => {
                        let dst = self.gen_operand(dst);
                        let src = match src {
                            Some(src) => self.gen_operand(src),
                            None => Operand::new_immd(-1),
                        };
                        self.codes.push(Instr::Yield { dst: dst, value: src });
                    }
                    Instruction::YieldDelegate {
                        result,
                        src,
                        sent,
                        resume,
                    } => {
                        let result = self.gen_operand(result);
                        let src = self.gen_operand(src);
                        let sent = self.gen_operand(sent);
                        let resume = self.gen_operand(resume);
                        let pos = self.codes.len();
                        patchs.push(Box::new(move |this: &mut Self| {
                            let target = match &this.codes[pos] {
                                Instr::YieldDelegate { resume, .. } => resume.as_immd(),
                                other => unreachable!("yield* patch site holds {other}"),
                            };
                            let absolute = this.block_map[&target];
                            // The after block begins with the `store_env` for
                            // the `yield*` expression's result. Its source
                            // register is the SSA version an abrupt
                            // `done:true` result must write, so bind it here
                            // where the layout is finally known.
                            let result_operand = match this.codes.get(absolute as usize) {
                                Some(Instr::StoreEnv { value, .. }) => Some(value.clone()),
                                _ => None,
                            };
                            if let Instr::YieldDelegate { result, resume, .. } =
                                &mut this.codes[pos]
                            {
                                if let Some(operand) = result_operand {
                                    *result = operand;
                                }
                                resume.set(absolute);
                            }
                        }));
                        self.codes.push(Instr::YieldDelegate {
                            result,
                            value: src,
                            sent,
                            resume: AbsPc::new(resume),
                        });
                    }
                    Instruction::PrologueEnd => {
                        self.codes.push(Instr::PrologueEnd {});
                    }
                    Instruction::Await { dst, src } => {
                        let dst = self.gen_operand(dst);
                        let src = match src {
                            Some(src) => self.gen_operand(src),
                            None => Operand::new_immd(-1),
                        };
                        self.codes.push(Instr::Await { dst: dst, src: src });
                    }
                    Instruction::ToString { dst, src } => {
                        let dst = self.gen_operand(dst);
                        let src = self.gen_operand(src);
                        self.codes.push(Instr::ToString { dst: dst, src: src });
                    }
                    Instruction::ToPropertyKey { dst, src } => {
                        let dst = self.gen_operand(dst);
                        let src = self.gen_operand(src);
                        self.codes.push(Instr::ToPropertyKey { dst: dst, src: src });
                    }
                    Instruction::MakeRest { dst, from } => {
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::MakeRest { dst: dst, from: Operand::new_immd(from as isize) });
                    }
                    Instruction::CallSpread {
                        result,
                        callee,
                        this,
                        args,
                    } => {
                        let callee = self.gen_operand(callee);
                        let this = self.gen_operand(this);
                        let args = self.gen_operand(args);
                        // The callee runs in a nested frame and freely reuses
                        // registers, so live values must be saved across it —
                        // same contract as `gen_call`.
                        self.codes
                            .push(Instr::CallSpread { callee: callee, this: this, args: args });
                        // The result travels in Rv (same as CallMethod).
                        let result = self.gen_operand(result);
                        self.codes.push(Instr::Mov { dst: result, src: Operand::new_register(Register::Rv) });
                    }
                    Instruction::CallSuper {
                        result,
                        callee,
                        this,
                        args,
                    } => {
                        let callee = self.gen_operand(callee);
                        let this = self.gen_operand(this);
                        let args = self.gen_operand(args);
                        // Same register contract as `CallSpread`: the callee runs
                        // in a nested frame and reuses registers.
                        self.codes.push(Instr::CallSuperSpread { callee: callee, this: this, args: args });
                        let result = self.gen_operand(result);
                        self.codes.push(Instr::Mov { dst: result, src: Operand::new_register(Register::Rv) });
                    }
                    Instruction::NewSpread {
                        dst,
                        constructor,
                        args,
                    } => {                        let dst = self.gen_operand(dst);
                        let ctor = self.gen_operand(constructor);
                        let args = self.gen_operand(args);
                        self.codes
                            .push(Instr::NewSpread { dst: dst, ctor: ctor, args: args });
                    }
                    Instruction::IterateNext {
                        iter,
                        item,
                        has_next,
                    } => {
                        let src = self.gen_operand(iter);
                        let dst = self.gen_operand(item);
                        let has_next = self.gen_operand(has_next);
                        self.codes
                            .push(Instr::IterNext { dst: dst, has_next: has_next, src: src });
                    }
                    Instruction::DelegateNext { result, iter, sent } => {
                        let dst = self.gen_operand(result);
                        let iter = self.gen_operand(iter);
                        let sent = self.gen_operand(sent);
                        self.codes
                            .push(Instr::DelegateNext { dst, iter, sent });
                    }

                    // JS-specific Instructions
                    Instruction::TypeOf { dst, src } => {
                        let dst = self.gen_operand(dst);
                        let src = self.gen_operand(src);
                        self.codes.push(Instr::TypeOf { dst: dst, src: src });
                    }
                    Instruction::TypeOfEnv { dst, binding } => {
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::TypeOfEnv {
                            dst,
                            name: Operand::new_immd(binding as isize),
                        });
                    }
                    Instruction::New {
                        dst,
                        constructor,
                        args,
                    } => {
                        self.gen_new(constructor, &args, dst);
                    }
                    Instruction::LoadThis { dst } => {
                        let dst = self.gen_operand(dst);
                        self.codes.push(Instr::LoadThis { dst: dst });
                    }
                    Instruction::LoadNewTarget { dst } => {
                        let dst = self.gen_operand(dst);
                        self.codes
                            .push(Instr::LoadNewTarget { dst: dst });
                    }
                    Instruction::LoadCurrentFunction { dst } => {
                        let dst = self.gen_operand(dst);
                        self.codes
                            .push(Instr::LoadCurrentFunction { dst: dst });
                    }
                    Instruction::MakeFuncObj { dst, func_id } => {
                        let dst = self.gen_operand(dst);
                        let func_id = self.gen_operand(func_id);
                        self.codes
                            .push(Instr::MakeFuncObj { dst: dst, func: func_id });
                    }
                    Instruction::MakeArrowFuncObj {
                        dst,
                        func_id,
                        captured_this,
                    } => {
                        let dst = self.gen_operand(dst);
                        let func_id = self.gen_operand(func_id);
                        let captured_this = self.gen_operand(captured_this);
                        self.codes.push(Instr::MakeArrowFuncObj { dst: dst, func: func_id, captured_this: captured_this });
                    }
                    Instruction::ClosureVar { binding, value } => {
                        let value = self.gen_operand(value);
                        self.codes.push(Instr::ClosureVar {
                            name: Operand::new_immd(binding as isize),
                            value,
                        });
                    }
                    Instruction::MakeCell { binding } => {
                        self.codes.push(Instr::MakeCell {
                            name: Operand::new_immd(binding as isize),
                        });
                    }
                    Instruction::PopEnvCell { binding } => {
                        self.codes.push(Instr::PopEnvCell {
                            name: Operand::new_immd(binding as isize),
                        });
                    }
                    Instruction::DeclareGlobalVar { binding } => {
                        self.codes.push(Instr::DeclareGlobalVar {
                            name: Operand::new_immd(binding as isize),
                        });
                    }

                    // Control Flow Instructions
                    Instruction::Return { value } => {
                        if let Some(v) = value {
                            let ret = self.gen_operand(v);
                            self.codes.push(Instr::Mov { dst: Operand::new_register(Register::Rv), src: ret });
                        } else {
                            // A value-less `return` (or falling off the end of a
                            // function) yields `undefined`. Rv still holds the
                            // result of the last call otherwise, which would make
                            // a constructor "return" that leftover object.
                            self.codes.push(Instr::Mov { dst: Operand::new_register(Register::Rv), src: Operand::new_primitive(crate::bytecode::Primitive::Undefined) });
                        }

                        self.codes.push(Instr::Ret {});
                    }
                    Instruction::Jump { dst } => {
                        // Hand each block parameter over through its stack slot
                        // (see `store_jump_args` for why it must not travel in a
                        // register only).
                        let params = cfg
                            .get_block(dst.to_block())
                            .map(|b| b.params())
                            .unwrap_or_default();
                        let edge_args = cfg
                            .edge(block.id(), dst.to_block())
                            .map(|edge| edge.arguments.clone())
                            .unwrap_or_default();
                        self.store_jump_args(params, &edge_args);

                        let dst = self.gen_operand(dst);

                        let pos = self.codes.len();
                        patchs.push(Box::new(move |this: &mut Self| {
                            // 先读目标块，再写偏移：两处都借用 `this`，不能同时持有。
                            let target = match &this.codes[pos] {
                                Instr::Jump { offset } => offset.as_immd(),
                                other => unreachable!("jump patch site holds {other}"),
                            };
                            let absolute = this.block_map[&target] - pos as isize;
                            if let Instr::Jump { offset } = &mut this.codes[pos] {
                                offset.set(absolute);
                            }
                        }));

                        self.codes.push(Instr::Jump { offset: RelPc::new(dst) });
                    }
                    Instruction::BrIf {
                        condition,
                        true_blk,
                        false_blk,
                    } => {
                        // Hand both branches' parameters over through memory.
                        let true_params = cfg
                            .get_block(true_blk.to_block())
                            .map(|b| b.params())
                            .unwrap_or_default();
                        let true_edge_args = cfg
                            .edge(block.id(), true_blk.to_block())
                            .map(|edge| edge.arguments.clone())
                            .unwrap_or_default();
                        self.store_jump_args(true_params, &true_edge_args);

                        let false_params = cfg
                            .get_block(false_blk.to_block())
                            .map(|b| b.params())
                            .unwrap_or_default();
                        let false_edge_args = cfg
                            .edge(block.id(), false_blk.to_block())
                            .map(|edge| edge.arguments.clone())
                            .unwrap_or_default();
                        self.store_jump_args(false_params, &false_edge_args);

                        let condition = self.gen_operand(condition);
                        let true_blk = self.gen_operand(true_blk);
                        let false_blk = self.gen_operand(false_blk);

                        let pos = self.codes.len();
                        patchs.push(Box::new(move |this: &mut Self| {
                            let (true_op, false_op) = match &this.codes[pos] {
                                Instr::BrIf {
                                    true_target,
                                    false_target,
                                    ..
                                } => (true_target.as_immd(), false_target.as_immd()),
                                other => unreachable!("br_if patch site holds {other}"),
                            };
                            let true_off = this.block_map[&true_op] - pos as isize;
                            let false_off = this.block_map[&false_op] - pos as isize;
                            if let Instr::BrIf {
                                true_target,
                                false_target,
                                ..
                            } = &mut this.codes[pos]
                            {
                                true_target.set(true_off);
                                false_target.set(false_off);
                            }
                        }));

                        self.codes.push(Instr::BrIf {
                            condition: condition,
                            true_target: RelPc::new(true_blk),
                            false_target: RelPc::new(false_blk),
                        });
                    }
                    Instruction::Halt { value } => {
                        if let Some(v) = value {
                            let src = self.gen_operand(v);
                            self.codes.push(Instr::Mov { dst: Operand::new_register(Register::Rv), src: src });
                        }
                        self.codes.push(Instr::Halt {});
                    }
                    Instruction::PushSeh {
                        handler,
                        finally,
                        body,
                    } => {
                        let handler_id = handler.as_usize() as isize;
                        let pos = self.codes.len();
                        // 记下这条区域的声明；`end` 与处理器地址都用 `block_map` 解析，
                        // 所以这里不需要等回填（回填仍照旧写进 `Try` 的操作数）。
                        self.eh_decls.push(EhDecl {
                            body: body.as_usize() as isize,
                            try_pc: pos as isize,
                            handler: handler_id,
                            finally: finally.map(|blk| blk.as_usize() as isize),
                        });
                        patchs.push(Box::new(move |this: &mut Self| {
                            // 偏移先算出来，再一次性写回：`Try` 现在只有两个字段，
                            // 旧编码里那个第 3 槽是纯填充。
                            let catch_off = this.block_map[&handler_id] - pos as isize;
                            let finally_off = finally
                                .map(|blk| this.block_map[&(blk.as_usize() as isize)] - pos as isize);
                            if let Instr::Try {
                                catch_offset,
                                finally_offset,
                            } = &mut this.codes[pos]
                            {
                                catch_offset.set(catch_off);
                                if let Some(finally_off) = finally_off {
                                    finally_offset.set(finally_off);
                                }
                            }
                        }));
                        self.codes.push(Instr::Try {
                            catch_offset: RelPc::immediate(0),
                            finally_offset: RelPc::immediate(0),
                        });
                    }
                    Instruction::PopSeh { region } => {
                        // 结构化配对：记下"这条 `EndTry` 关的是哪条区域"。
                        // **不再**靠扫指令流 + 深度计数推断（那条规则被实测证伪）。
                        self.eh_exits
                            .push((region.as_usize() as isize, self.codes.len() as isize));
                        self.codes.push(Instr::EndTry {});
                    }
                    Instruction::Throw { value } => {
                        // 为异常handler的phi参数生成mov指令
                        // 仅处理异常handler后继块，忽略正常跳转目标（死代码）
                        let handlers: Vec<BlockId> = self
                            .throw_to_handlers
                            .get(&block.id())
                            .map(|h| h.clone())
                            .unwrap_or_default();
                        for &succ_id in cfg.get_successors(block.id()) {
                            // 跳过非异常handler的后继块
                            if !handlers.contains(&succ_id) {
                                continue;
                            }
                            if let Some(succ_block) = cfg.get_block(succ_id) {
                                let params = succ_block.params();
                                if params.is_empty() {
                                    continue;
                                }
                                // 这个后继块是catch handler，phi 实参按边取。
                                let edge_args = cfg
                                    .edge(block.id(), succ_id)
                                    .map(|edge| edge.arguments.clone())
                                    .unwrap_or_default();
                                self.store_jump_args(params, &edge_args);
                            }
                        }
                        let val = self.gen_operand(value);
                        self.codes.push(Instr::ThrowExc { value: val });
                    }
                    Instruction::LoadException { dst } => {
                        let reg = self.gen_operand(dst);
                        self.codes
                            .push(Instr::LoadException { dst: reg });
                    }
                    Instruction::ResumeException { region } => {
                        let handlers: Vec<BlockId> = self
                            .throw_to_handlers
                            .get(&block.id())
                            .map(|h| h.clone())
                            .unwrap_or_default();
                        for &succ_id in cfg.get_successors(block.id()) {
                            if !handlers.contains(&succ_id) {
                                continue;
                            }
                            if let Some(succ_block) = cfg.get_block(succ_id) {
                                let params = succ_block.params();
                                if params.is_empty() {
                                    continue;
                                }
                                let edge_args = cfg
                                    .edge(block.id(), succ_id)
                                    .map(|edge| edge.arguments.clone())
                                    .unwrap_or_default();
                                self.store_jump_args(params, &edge_args);
                            }
                        }
                        // 区域身份先写块 id，回填时解析成该区域的 `Try` 指令 pc
                        // （`eh_decls` 按 body 块 id 登记，`try_pc` 即身份）。
                        // 与 DelayedJump 同一手法：操作数里暂存块 id，patch 时换成 pc。
                        let region_blk = region.as_usize() as isize;
                        let pos = self.codes.len();
                        patchs.push(Box::new(move |this: &mut Self| {
                            let blk = match &this.codes[pos] {
                                Instr::ResumeExc { region } => region.as_immd(),
                                other => unreachable!("resume-exc patch site holds {other}"),
                            };
                            let try_pc = this
                                .eh_decls
                                .iter()
                                .find(|d| d.body == blk)
                                .map(|d| d.try_pc)
                                .unwrap_or_else(|| {
                                    panic!("ResumeExc 的区域 {blk} 没有对应的 Try 声明")
                                });
                            if let Instr::ResumeExc { region } = &mut this.codes[pos] {
                                region.set(try_pc);
                            }
                        }));
                        self.codes.push(Instr::ResumeExc {
                            region: AbsPc::immediate(region_blk),
                        });
                    }
                    Instruction::DelayedJump { target, seh_depth } => {
                        let target_op = Operand::new_immd(target.as_usize() as isize);
                        let seh_depth_op = Operand::new_immd(seh_depth as isize);

                        let pos = self.codes.len();
                        patchs.push(Box::new(move |this: &mut Self| {
                            let target = match &this.codes[pos] {
                                Instr::DelayedJump { target, .. } => target.as_immd() as usize,
                                other => unreachable!("delayed-jump patch site holds {other}"),
                            };
                            // The target is consumed later by `ResumeExc`, at the
                            // end of the finally block, so it must be an absolute
                            // PC: a pc-relative offset would be applied from the
                            // wrong instruction.
                            let absolute = this.block_map[&(target as isize)];
                            if let Instr::DelayedJump { target, .. } = &mut this.codes[pos] {
                                target.set(absolute);
                            }
                        }));

                        self.codes.push(Instr::DelayedJump {
                            target: AbsPc::new(target_op),
                            seh_depth: seh_depth_op,
                        });
                    }
                }

                self.inst_index += 1;
            }
        }

        for patch in patchs {
            patch(self);
        }

        self.eh_regions = self.resolve_eh_regions();

        &self.codes
    }

    /// EH 区域表：把声明里的块 id 解析成 pc。**这是"哪条 `EndTry` 收哪条 `Try`"的唯一出口。**
    fn resolve_eh_regions(&self) -> Vec<EhRegion> {
        let pc_of = |blk: isize| -> usize {
            *self
                .block_map
                .get(&blk)
                .unwrap_or_else(|| panic!("EH 声明引用了没有布局的块 {blk}")) as usize
        };
        self.eh_decls
            .iter()
            .map(|decl| {
                let mut exits: Vec<usize> = self
                    .eh_exits
                    .iter()
                    .filter(|(body, _)| *body == decl.body)
                    .map(|(_, pc)| *pc as usize)
                    .collect();
                exits.sort_unstable();
                EhRegion {
                    start: decl.try_pc as usize,
                    exits,
                    catch: Some(pc_of(decl.handler)),
                    finally: decl.finally.map(pc_of),
                }
            })
            .collect()
    }

    /// 本次代码生成产出的 EH 区域表（`generate_code` 之后才有内容）。
    pub fn eh_regions(&self) -> &[EhRegion] {
        &self.eh_regions
    }

    fn gen_call(&mut self, func: Value, args: &[Value], result: Value) {
        // 1. Backup used registers

        // 2. Push arguments onto the stack
        self.store_args(args, self.inst_index);


        // 4. Call the function (the argument count travels along so the callee
        //    can materialise `arguments`).
        self.codes.push(Instr::Call { func: func.to_operand(), argc: Operand::new_immd(args.len() as isize) });



        // 7. Clean up arguments from the stack
        self.codes.push(Instr::SubC { dst: Operand::Register(Register::Rsp), src: Operand::Register(Register::Rsp), value: Operand::new_immd(args.len() as isize) });

        // 8. Restore backed-up registers

        // 9. Move return value to destination register
        let result_reg = self.gen_operand(result);
        self.codes.push(Instr::Mov { dst: result_reg, src: Operand::new_register(Register::Rv) });
    }

    fn gen_call_ex(&mut self, func: Value, args: &[Value], result: Value) {
        let callable = self.gen_operand(func);

        // 1. Backup used registers

        // 2. Push arguments onto the stack
        self.store_args(args, self.inst_index);


        // 4. Call the function (CallEx). The argument count travels with the
        //    instruction so the VM can read the pushed arguments when the
        //    callee turns out to be a native built-in.
        self.codes.push(Instr::CallEx { callee: callable, argc: Operand::new_immd(args.len() as isize) });



        // 7. Clean up arguments from the stack
        self.codes.push(Instr::SubC { dst: Operand::Register(Register::Rsp), src: Operand::Register(Register::Rsp), value: Operand::new_immd(args.len() as isize) });

        // 8. Restore backed-up registers

        // 9. Move return value to destination register
        let result_reg = self.gen_operand(result);
        self.codes.push(Instr::Mov { dst: result_reg, src: Operand::new_register(Register::Rv) });
    }

    fn gen_call_native(&mut self, func: Value, args: &[Value], result: Value) {
        let callable = self.gen_operand(func);

        // 1. Push arguments onto the stack
        self.store_args(args, self.inst_index);


        // 3. Call the native function
        self.codes.push(Instr::CallNative { callee: callable, argc: Operand::new_immd(args.len() as isize) });



        // 6. Clean up arguments from the stack
        self.codes.push(Instr::SubC { dst: Operand::Register(Register::Rsp), src: Operand::Register(Register::Rsp), value: Operand::new_immd(args.len() as isize) });

        // 7. Move return value to destination register
        let result_reg = self.gen_operand(result);
        self.codes.push(Instr::Mov { dst: result_reg, src: Operand::new_register(Register::Rv) });
    }

    fn gen_prop_call(&mut self, object: Value, property: Value, args: &[Value], result: Value) {
        let callable = self.gen_operand(object);

        // 1. Backup used registers

        // 2. Push arguments onto the stack
        self.store_args(args, self.inst_index);


        let prop = self.gen_operand(property);
        // 3. Call method on the object
        self.codes.push(Instr::CallMethod { callee: callable, property: prop, argc: Operand::new_immd(args.len() as isize) });



        // 6. Clean up arguments from the stack
        self.codes.push(Instr::SubC { dst: Operand::Register(Register::Rsp), src: Operand::Register(Register::Rsp), value: Operand::new_immd(args.len() as isize) });

        // 7. Restore backed-up registers

        // 8. Move return value to destination register
        let result_reg = self.gen_operand(result);
        self.codes.push(Instr::Mov { dst: result_reg, src: Operand::new_register(Register::Rv) });
    }

    fn gen_new(&mut self, constructor: Value, args: &[Value], result: Value) {
        let callable = self.gen_operand(constructor);

        // 1. Backup used registers

        // 2. Push arguments onto the stack
        self.store_args(args, self.inst_index);


        // 4. Call the constructor with New opcode (passing arg count)
        self.codes.push(Instr::New { callee: callable, argc: Operand::new_immd(args.len() as isize) });



        // 7. Clean up arguments from the stack
        self.codes.push(Instr::SubC { dst: Operand::Register(Register::Rsp), src: Operand::Register(Register::Rsp), value: Operand::new_immd(args.len() as isize) });

        // 8. Restore backed-up registers

        // 9. Move return value to destination register
        let result_reg = self.gen_operand(result);
        self.codes.push(Instr::Mov { dst: result_reg, src: Operand::new_register(Register::Rv) });
    }


    /// Hand a block's parameters over at a jump.
    ///
    /// A block parameter is not produced by an instruction inside its own block:
    /// it is written by every predecessor's terminator. The value therefore
    /// always travels through the parameter's dedicated stack slot, and the
    /// block entry reloads it from there. Delivering only through a register is
    /// unsound here: the predecessor and the target can be generated in either
    /// order, so a register hand-off written by one edge is invisible (or stale)
    /// when the block itself is generated — which is how a loop header ended up
    /// reading a stale stack slot while the back edge updated only the register,
    /// leaving the loop counter frozen.
    fn store_jump_args(&mut self, params: &[Variable], args: &[Value]) {
        for (param, arg) in params.iter().zip(args.iter()) {
            let arg_op = self.gen_operand(*arg);
            let stack = self.slots.ensure_slot(*param);
            self.codes.push(Instr::Mov { dst: Operand::Stack(stack as isize), src: arg_op });
        }
    }

    fn store_args(&mut self, args: &[Value], _index: usize) {
        for arg in args.iter().rev() {
            let op = self.gen_operand(*arg);
            self.codes.push(Instr::Push { src: op });
        }
    }

    fn gen_operand(&mut self, value: Value) -> Operand {
        match value {
            Value::Primitive(v) => Operand::new_primitive(v),
            Value::Constant(id) => Operand::new_immd(id.as_usize() as isize),
            Value::FuncRef(id) => Operand::new_symbol(id.as_usize() as u32),
            Value::Block(id) => Operand::new_immd(id.as_usize() as isize),
            // Memory-resident: every variable lives in a fixed stack slot, so a
            // value can never be lost by register reuse. Registers are only
            // per-instruction temporaries (and `Rv` / `Rsp`, which the VM owns).
            Value::Variable(var) => Operand::Stack(self.slots.ensure_slot(var) as isize),
        }
    }

    #[allow(dead_code)]
    fn emit_code(&mut self, code: Instr) {
        self.codes.push(code);
    }

}
