//! 精确根集：VM 侧根（`docs/GC-DESIGN.md` §6.1）。
//!
//! 本引擎的运行时状态**全部是自己管理的数据结构**（值栈、寄存器数组、调用帧、
//! 闭包变量栈、SEH 栈、全局表……），没有任何东西藏在机器栈里，所以根集可以
//! **100% 精确枚举**，不需要保守栈扫描 —— 这是"给脚本引擎做 GC"比"给任意 Rust
//! 程序做 GC"容易一个数量级的根本原因，也是 NG1 的立足点。
//!
//! ⚠️ **新增任何含 `Gc` / `Value` 的 VM / `State` 字段时，必须同步补进
//! [`impl Trace for VM`] / [`impl Trace for State`]**。漏一个不会编译报错，
//! 只会在某次收集之后读到一个已被回收的槽 —— 即静默 UAF（INV-3）。

use crate::vm::gc::{Trace, Worklist};
use crate::vm::object::PromiseReaction;

use super::{
    BoundFunction, Frame, PromiseAggregation, PromiseCapability, PromiseJob, SehRecord, State, VM,
};

impl Trace for SehRecord {
    fn trace(&self, _out: &mut Worklist) {
        // 完成值已归 `Frame.completion`；SEH 记录只剩 pc / 水位 / 布尔 / 区域身份。
    }
}

impl Trace for Frame {
    fn trace(&self, out: &mut Worklist) {
        // `pc` / `base` / `rsp` / `argc` / `this_state` / 两个水位都不是值。
        self.this.trace(out);
        self.func.trace(out);
        self.new_target.trace(out);
        // P3 §3.4：寄存器窗口跟着帧走，是活跃 JS 值的一等根。
        self.registers.trace(out);
        self.dstr_iterators.trace(out);
        if let Some(completion) = &self.completion {
            match completion {
                crate::vm::object::FrameCompletion::Return(_, value)
                | crate::vm::object::FrameCompletion::Throw(_, value) => value.trace(out),
                crate::vm::object::FrameCompletion::Jump(_, _) => {}
            }
        }
    }
}

impl Trace for PromiseReaction {
    fn trace(&self, out: &mut Worklist) {
        self.on_fulfilled.trace(out);
        self.on_rejected.trace(out);
        self.capability.trace(out);
    }
}

impl Trace for PromiseJob {
    fn trace(&self, out: &mut Worklist) {
        match self {
            PromiseJob::Reaction {
                reaction,
                argument,
                ..
            } => {
                reaction.trace(out);
                argument.trace(out);
            }
            PromiseJob::Thenable {
                promise,
                thenable,
                then,
            } => {
                promise.trace(out);
                thenable.trace(out);
                then.trace(out);
            }
        }
    }
}

impl Trace for PromiseAggregation {
    fn trace(&self, out: &mut Worklist) {
        // capability 里的 `resolve` / `reject` 是宿主函数（对象），`values` 是
        // 元素结果 —— 都是根。
        self.capability.trace(out);
        self.values.trace(out);
    }
}

impl Trace for PromiseCapability {
    fn trace(&self, out: &mut Worklist) {
        self.promise.trace(out);
        self.resolve.trace(out);
        self.reject.trace(out);
    }
}

impl Trace for BoundFunction {
    fn trace(&self, out: &mut Worklist) {
        self.target.trace(out);
        self.this_arg.trace(out);
        self.bound_args.trace(out);
    }
}

impl Trace for State {
    fn trace(&self, out: &mut Worklist) {
        // 只 trace **活跃**的那一段：`rsp` 以上是已经弹出的槽，把它们当根会白白
        // 留住垃圾（`data_stack.len()` 是历史最高水位，不是当前栈顶）。
        let live = self.rsp.min(self.data_stack.len());
        self.data_stack[..live].trace(out);
        // 寄存器已随帧走，由 `self.frames.trace(out)` 覆盖（见 `Trace for Frame`）。
        self.seh_stack.trace(out);
        // `globals` 刻意仍是 `Rc<RefCell<..>>`：它不是堆对象，是全局对象的另一面视图。
        for descriptor in self.globals.borrow().values() {
            descriptor.value.trace(out);
        }
        self.global_object.trace(out);
        self.script_env.trace(out);
        self.promise_jobs.trace(out);
        self.promises.trace(out);
        self.aggregations.trace(out);
        self.capabilities.trace(out);
        self.finally_handlers.trace(out);
        self.closure_var_stack.trace(out);
        // `ClosureVar` pushes cells here for the `Make*FuncObj` that follows.
        // The window is short, but an instruction boundary is a GC safe point,
        // so these are roots too.
        for (_, cell) in &self.pending_captured {
            cell.trace(out);
        }
        self.frames.trace(out);
    }
}

impl Trace for VM {
    fn trace(&self, out: &mut Worklist) {
        self.state.trace(out);
        self.heap.realm().trace(out);
        // Realm 的原型表与 builtins 字段指向同一批对象，但表本身也是可达性
        // 入口（注册期后的唯一按名索引）：漏 trace 会让 GC stress 把原型扫走。
        self.heap.realm().trace(out);
        self.iterator_registry.trace(out);
        // `GetTemplateObject` 的站点缓存：模板对象（及其 `raw`）只能从这里到达，
        // 漏掉这一行，一次收集就会把缓存扫成悬垂句柄（INV-3）。
        self.template_objects.trace(out);
        self.generator_registry.trace(out);
        self.generator_send.trace(out);
        self.generator_yielded.trace(out);
        self.delegate_stack.trace(out);
        self.bound_functions.trace(out);
        self.revocable_proxies.trace(out);
        // 宿主侧入根的 `Value`：原生内建握在 Rust 局部变量里、跨一次"回调进 JS"
        // 仍然要用的那些。**漏了这一行，入根就等于没做** —— 收集时它们照样会被
        // 回收（实测：GC stress 下 realm 的 `Map.prototype` 被扫成占位对象）。
        self.scope.roots().trace(out);
        // `invoke_boundaries` / `current_code` / 三个护栏字段 / 三个计数器都不是值。
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::gc::{Gc, Object};
    use crate::vm::object::OrdinaryObject;
    use crate::vm::value::Value;

    fn traced_contains(vm: &VM, g: &Gc<Object>) -> bool {
        let mut wl = Worklist::new();
        vm.trace(&mut wl);
        wl.iter().any(|r| Gc::ptr_eq(r, g))
    }

    /// 值栈里的对象必须在根集里。
    #[test]
    fn vm_roots_include_the_value_stack() {
        let mut vm = VM::new();
        let g = vm.heap.alloc(Object::Ordinary(OrdinaryObject::new()));
        vm.state.data_stack.push(Value::Object(g));
        // `rsp` 是活跃栈顶，push 必然伴随它前进（`State::trace` 只 trace `..rsp`）。
        vm.state.rsp = vm.state.data_stack.len();
        assert!(traced_contains(&vm, &g));
    }

    /// 寄存器窗口跟着帧走，也必须被枚举 —— 它是**定长数组**，最容易漏。
    #[test]
    fn vm_roots_include_the_register_file() {
        let mut vm = VM::new();
        let g = vm.heap.alloc(Object::Ordinary(OrdinaryObject::new()));
        // 寄存器跟着帧走；测试里显式开一帧再写入。
        vm.state.open_script_frame().expect("open frame");
        vm.state.frames[0].registers[3] = Value::Object(g);
        assert!(traced_contains(&vm, &g));
    }

    /// 全局表里的对象（走 `globals` 那条 `Rc<RefCell<..>>` 路径）。
    #[test]
    fn vm_roots_include_the_globals_map() {
        let mut vm = VM::new();
        let g = vm.heap.alloc(Object::Ordinary(OrdinaryObject::new()));
        vm.state
            .globals
            .borrow_mut()
            .insert(
                crate::vm::property::PropertyKey::well_known("x")
                    .unwrap_or(crate::vm::property::PropertyKey::from_index(0)),
                crate::vm::property::PropertyDescriptor::data_descriptor(Value::Object(g)),
            );
        assert!(traced_contains(&vm, &g));
    }

    /// 带标签模板的站点缓存：模板对象只从这里可达，必须是根。
    #[test]
    fn vm_roots_include_the_template_object_cache() {
        let mut vm = VM::new();
        let g = vm.heap.alloc(Object::Ordinary(OrdinaryObject::new()));
        vm.template_objects.push(Some(Value::Object(g)));
        assert!(traced_contains(&vm, &g));
    }

    /// 帧上的 `this` / `func` / `new_target`。
    #[test]
    fn vm_roots_include_frame_fields() {
        let mut vm = VM::new();
        let g = vm.heap.alloc(Object::Ordinary(OrdinaryObject::new()));
        vm.state.frames.push(Frame {
            completion: None,
            pc: 0,
            func_id: 0,
            base: 0,
            rsp: 0,
            this: Value::Object(g),
            this_state: super::super::THIS_NONE,
            func: Value::Undefined,
            argc: 0,
            construct: false,
            new_target: Value::Undefined,
            closure_depth: 0,
            seh_depth: 0,
            registers: std::array::from_fn(|_| Value::Undefined),
            dstr_iterators: Vec::new(),
        });
        assert!(traced_contains(&vm, &g));
    }

    /// 内建的 prototype 必须由 `heap.realm().trace` 登记为根。
    #[test]
    fn vm_roots_include_the_builtins_prototypes() {
        let vm = VM::new();
        let mut wl = Worklist::new();
        vm.trace(&mut wl);
        assert!(
            wl.iter().any(|g| Gc::ptr_eq(g, &vm.heap.realm().prototype("Map").expect("installed prototype"))),
            "Map.prototype 不在根集里"
        );
        assert!(wl.iter().any(|g| Gc::ptr_eq(g, &vm.heap.realm().prototype("Object").expect("installed prototype"))));
    }

    /// `Map.prototype.set` 必须**经属性表**可达 —— 这是 GC stress 曾经炸出
    /// "Map constructor: 'set' is not callable" 的那个对象。
    #[test]
    fn map_prototype_methods_are_reachable() {
        let vm = VM::new();
        let mut wl = Worklist::new();
        vm.trace(&mut wl);
        // 第一轮：realm 的 prototype
        assert!(wl.iter().any(|g| Gc::ptr_eq(g, &vm.heap.realm().prototype("Map").expect("installed prototype"))));
        // 第二轮：从 map_prototype 传播一层，必须能摸到它的方法
        let mut children = Worklist::new();
        let proto = wl
            .iter()
            .find(|g| Gc::ptr_eq(g, &vm.heap.realm().prototype("Map").expect("installed prototype")))
            .expect("上面已断言过");
        proto.try_borrow().expect("未被借用").trace(&mut children);
        assert!(
            !children.is_empty(),
            "Map.prototype 没有任何子引用 —— 属性表没被 trace"
        );
    }

    /// 反例：只活在 Rust 局部变量里的对象**不在**根集里 —— 这正是 `Root` 存在的理由。
    #[test]
    fn a_bare_local_value_is_not_a_root() {
        let mut vm = VM::new();
        let g = vm.heap.alloc(Object::Ordinary(OrdinaryObject::new()));
        let _local = Value::Object(g);
        assert!(!traced_contains(&vm, &g));
    }
}
