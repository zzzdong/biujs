//! JSASTLower: transforms oxc AST to IR.
use oxc_ast::ast::*;
use oxc_span::GetSpan;

use crate::bytecode::{Opcode, Primitive};
use crate::compiler::ir::{
    BlockId, FuncParam, FuncSignature, FunctionBuilder, InstBuilder, IrFunction, Name, Value,
};
use crate::compiler::symbol::SymbolTable;

/// Wraps a Value so it can be stored in the symbol table.
#[derive(Debug, Clone, Copy)]
pub struct Variable {
    /// The binding's storage location.
    pub slot: Value,
    /// `false` while the binding exists but has not been *initialized*.
    ///
    /// That window is the temporal dead zone: a `let`/`const` (or a class's own
    /// name) is bound when its scope is entered but only initialized when its
    /// declaration is evaluated. Reading or writing it there is a
    /// `ReferenceError`, not `undefined` — the binding is there, it just has no
    /// value yet.
    pub initialized: bool,
    /// `false` for a `const` (and for a `class` binding, whose
    /// `MutableBinding` is also false).
    ///
    /// `SetMutableBinding` on such a binding is a **TypeError** (ES 9.1.1.1.5):
    /// `const c = 1; c = 2` must throw rather than store. Every write site
    /// (`lower_assignment`, `lower_update`, `store_into_identifier`) checks it
    /// *after* the dead-zone check — an uninitialized `const` is a
    /// `ReferenceError` first, exactly like a `let`.
    pub mutable: bool,
}

impl Variable {
    /// A binding that already holds its value (`var`, parameters, …).
    pub fn new(addr: Value) -> Variable {
        Variable {
            slot: addr,
            initialized: true,
            mutable: true,
        }
    }

    /// A binding in its temporal dead zone.
    pub fn uninitialized(addr: Value) -> Variable {
        Variable {
            slot: addr,
            initialized: false,
            mutable: true,
        }
    }

    /// An uninitialized `const` / `class` binding.
    pub fn uninitialized_const(addr: Value) -> Variable {
        Variable {
            slot: addr,
            initialized: false,
            mutable: false,
        }
    }

    /// Mark an existing binding immutable (`const`, `class`).
    pub fn immutable(mut self) -> Variable {
        self.mutable = false;
        self
    }
}

/// 数组解构元素的成员引用：按 ES 13.14.2，object / computed key 必须在
/// `IteratorStep` 之前求值，真正的 `[[Set]]` 则在取到元素之后。
#[derive(Clone)]
enum PreparedAssignRef {
    None,
    Static { object: Value, name: String },
    Computed { object: Value, index: Value },
}

/// State for one open `try` statement, used to model the control-flow edges
/// that a delayed `break`/`continue` creates through its `finally` block.
struct SehFrameInfo {
    /// The `finally` block of this try statement, if it has one.
    finally_blk: Option<BlockId>,
    /// Trampoline blocks that will be entered once this frame's `finally` has
    /// run. Each gets a CFG edge from `finally_blk` so that liveness/SSA see the
    /// real data flow (the finally block is what produces the values the
    /// trampoline observes).
    pending_exits: Vec<BlockId>,
    /// `(emitting block, trampoline)` for every delayed exit out of this frame.
    ///
    /// A `break`/`continue` out of a `try` whose only handler is a `catch` has no
    /// `finally` to run — the trampoline is entered straight from the block that
    /// executed the jump. Recording the *source* is what makes that case
    /// reachable: without an edge, codegen prunes the trampoline as dead and the
    /// branch lands past the last instruction, which silently dropped everything
    /// left in the program (`for (x of y) { try { break; } catch (e) {} }`).
    ///
    /// **源点在登记时决定，不在消费时替换**：出口若发生在**自己的 finally 体里**，
    /// finally 已经在跑了，延迟跳转直接从出口块进 trampoline；否则要等 finally
    /// 跑完，源才是 `finally_blk`。运行期记录在 finally 体期间依然存活
    /// （`EndTry` 保留它，见 `lower_try`），所以 lowering 的作用域记账也必须
    /// 覆盖到 finally 之后 —— 两个簿记说的是同一件事。
    exit_edges: Vec<(BlockId, BlockId)>,
    /// 正在降低本区域的 `finally` 体（出口边因此不再绕道 `finally_blk`）。
    in_finally_body: bool,
    /// 本区域有 `catch` 能就地吞掉异常（只有 `finally` 的 try 不能）。
    /// B2：`throw` 是否关闭外层 for-of 迭代器取决于异常会不会逃出循环体。
    has_catch: bool,
}

/// Context for break/continue inside loops.
struct LoopContext {
    break_point: BlockId,
    continue_point: BlockId,
    /// SEH depth when entering the loop (number of nested try blocks)
    seh_depth: usize,
}

impl LoopContext {
    fn new(break_point: BlockId, continue_point: BlockId, seh_depth: usize) -> Self {
        Self {
            break_point,
            continue_point,
            seh_depth,
        }
    }
}

/// A `label:` binding a name to a jump target, for `break label` / `continue label`.
///
/// A label on an iteration statement shares that loop's break *and* continue
/// targets; a label anywhere else only owns the end of its statement, which is
/// what makes `continue outer` valid where `continue some_block` is an early
/// SyntaxError.
struct LabelContext {
    name: String,
    break_point: BlockId,
    /// `None` for a label that does not precede an iteration statement.
    continue_point: Option<BlockId>,
    /// SEH depth where the label was entered. A labeled jump may cross several
    /// loops, so the number of `finally` blocks to unwind comes from the
    /// *label's* context, not from the innermost loop.
    seh_depth: usize,
    /// `loop_contexts.len()` when this label was registered, so that a label
    /// belonging to a loop can be dropped when that loop's lowering ends.
    loop_depth: usize,
}

/// The name of an object-literal property or class member.
///
/// Non-computed literals stay static strings (cheaper, and the property order
/// is unchanged); a computed key such as `[expr]` becomes a runtime value that
/// `ToPropertyKey` converts when the member is defined.
enum MemberKey {
    Static(String),
    Dynamic(Value),
}

/// Every `let`/`const` declared directly in a statement list.
///
/// Nested blocks are *not* descended into: each block is its own scope and
/// pre-declares its own bindings (via `lower_block_stmt`). Nested functions are
/// skipped for the same reason as in `collect_var_names`.
fn collect_lexical_names(stmts: &[Statement<'_>], out: &mut Vec<(String, bool)>) {
    for stmt in stmts {
        match stmt {
            Statement::VariableDeclaration(decl) => {
                if decl.kind == VariableDeclarationKind::Var {
                    continue;
                }
                // `const` bindings are immutable: `MutableBinding` is false, so
                // every write is a TypeError (ES 13.3.1.1 / 9.1.1.1.5).
                let is_const = decl.kind == VariableDeclarationKind::Const;
                for declarator in &decl.declarations {
                    let mut names = Vec::new();
                    collect_binding_names(&declarator.id, &mut names);
                    for name in names {
                        out.push((name, is_const));
                    }
                }
            }
            // `class` is lexical too: its name is not a property of the global
            // object either. (`function` declarations *are*, so they stay out.)
            // ES 14.6: a class *declaration* is a mutable lexical binding —
            // `class A {}; A = 1` is legal. Only a class *expression*'s internal
            // name is immutable, and that binding is created in `lower_class`.
            Statement::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    out.push((id.name.to_string(), false));
                }
            }
            _ => {}
        }
        // A `for (let …)` head is lowered while the head's own scope is open, so
        // it pre-declares the names itself; the loop body is a block.
    }
}

/// ES `VarDeclaredNames` for a statement list: every name a `var` (or `for (var
/// …)`) declares, at any depth of *statements*.
///
/// Nested functions are deliberately not descended into: their `var`s belong to
/// their own scope. (`var` inside a nested *block* does not, which is the whole
/// point of hoisting this list to the function scope.)
fn collect_var_names(stmts: &[Statement<'_>], out: &mut Vec<String>) {
    for stmt in stmts {
        collect_var_names_from_statement(stmt, out);
    }
}

/// Every name the script **declares anywhere**: `var` / `let` / `const` /
/// `class` / function declarations, at any statement depth.
///
/// `StoreEnv` needs it for the strict rule: writing to a name the script never
/// declares (and that is not already a global property) is an unresolvable
/// reference and must throw (ES 8.1.1.4 / 13.15), while writing to a *declared*
/// binding is an ordinary assignment — even before the declaration statement
/// has run, and even though this engine still keeps block-scoped bindings in
/// the globals map rather than in a real declarative record (§3.5).
/// 脚本**顶层**的不可变绑定（`const` / `class`），给 `Module::const_names` 用。
///
/// 只取顶层：内层块的同名 `const` 与某个外层 `let` 在这个按名字扁平的模型里
/// 无法区分，收进来会把 `let x = 1; { const x = 2 } x = 3` 误判成非法。
/// 内层与函数内的 `const` 由编译期的绑定表在赋值点直接抛（见
/// `JSASTLower::throw_const_assignment`）。
pub(crate) fn collect_script_const_names(
    stmts: &[Statement<'_>],
) -> std::collections::HashSet<String> {
    let mut all: Vec<(String, bool)> = Vec::new();
    collect_binding_kinds(stmts, &mut all);
    let mut immutable = std::collections::HashSet::new();
    let mut mutable = std::collections::HashSet::new();
    for (name, is_const) in all {
        if is_const {
            immutable.insert(name);
        } else {
            mutable.insert(name);
        }
    }
    // 同名既出现过 `const` 又出现过 `let`/`var`/`function` 时**不放行**：
    // 环境是按名字扁平的，分不清是哪一个绑定，宁可漏判也不误伤。
    immutable.retain(|name| !mutable.contains(name));
    immutable
}

/// 深递归收集 `(名字, 是否 const)`：块、循环、switch、try 与**函数体**都要进去。
///
/// 函数体内的 `const` 也要收：被闭包捕获的常量在环境里（`MakeCell`），嵌套函数
/// 写它时只走 `StoreEnv`，名字是唯一能认出它的东西。
fn collect_binding_kinds(stmts: &[Statement<'_>], out: &mut Vec<(String, bool)>) {
    let mut push_decl = |decl: &VariableDeclaration<'_>, out: &mut Vec<(String, bool)>| {
        let is_const = decl.kind == VariableDeclarationKind::Const;
        for declarator in &decl.declarations {
            let mut names = Vec::new();
            collect_binding_names(&declarator.id, &mut names);
            for name in names {
                out.push((name, is_const));
            }
        }
    };
    for stmt in stmts {
        match stmt {
            Statement::VariableDeclaration(decl) => push_decl(decl, out),
            Statement::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    out.push((id.name.to_string(), false));
                }
            }
            Statement::FunctionDeclaration(func) => {
                if let Some(id) = &func.id {
                    out.push((id.name.to_string(), false));
                }
                if let Some(body) = &func.body {
                    collect_binding_kinds(&body.statements, out);
                }
            }
            Statement::BlockStatement(block) => collect_binding_kinds(&block.body, out),
            Statement::IfStatement(if_stmt) => {
                collect_binding_kinds(std::slice::from_ref(&if_stmt.consequent), out);
                if let Some(alternate) = &if_stmt.alternate {
                    collect_binding_kinds(std::slice::from_ref(&*alternate), out);
                }
            }
            Statement::WhileStatement(while_stmt) => {
                collect_binding_kinds(std::slice::from_ref(&while_stmt.body), out)
            }
            Statement::DoWhileStatement(do_stmt) => {
                collect_binding_kinds(std::slice::from_ref(&do_stmt.body), out)
            }
            Statement::ForStatement(for_stmt) => {
                if let Some(ForStatementInit::VariableDeclaration(decl)) = &for_stmt.init {
                    push_decl(decl, out);
                }
                collect_binding_kinds(std::slice::from_ref(&for_stmt.body), out);
            }
            Statement::ForInStatement(for_in) => {
                if let ForStatementLeft::VariableDeclaration(decl) = &for_in.left {
                    push_decl(decl, out);
                }
                collect_binding_kinds(std::slice::from_ref(&for_in.body), out);
            }
            Statement::ForOfStatement(for_of) => {
                if let ForStatementLeft::VariableDeclaration(decl) = &for_of.left {
                    push_decl(decl, out);
                }
                collect_binding_kinds(std::slice::from_ref(&for_of.body), out);
            }
            Statement::SwitchStatement(switch) => {
                for case in &switch.cases {
                    collect_binding_kinds(&case.consequent, out);
                }
            }
            Statement::TryStatement(try_stmt) => {
                collect_binding_kinds(&try_stmt.block.body, out);
                if let Some(handler) = &try_stmt.handler {
                    // catch 参数是可写的块级绑定，不是 const。
                    if let Some(param) = &handler.param {
                        let mut names = Vec::new();
                        collect_binding_names(&param.pattern, &mut names);
                        for name in names {
                            out.push((name, false));
                        }
                    }
                    collect_binding_kinds(&handler.body.body, out);
                }
                if let Some(finalizer) = &try_stmt.finalizer {
                    collect_binding_kinds(&finalizer.body, out);
                }
            }
            Statement::LabeledStatement(labeled) => {
                collect_binding_kinds(std::slice::from_ref(&labeled.body), out)
            }
            _ => {}
        }
    }
}

pub(crate) fn collect_declared_names(stmts: &[Statement<'_>]) -> Vec<String> {
    let mut out = Vec::new();
    collect_declared_names_in(stmts, &mut out);
    out
}

fn collect_declared_names_in(stmts: &[Statement<'_>], out: &mut Vec<String>) {
    for stmt in stmts {
        match stmt {
            Statement::VariableDeclaration(decl) => {
                for declarator in &decl.declarations {
                    collect_binding_names(&declarator.id, out);
                }
            }
            Statement::FunctionDeclaration(func) => {
                if let Some(id) = &func.id {
                    out.push(id.name.to_string());
                }
            }
            Statement::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    out.push(id.name.to_string());
                }
            }
            Statement::BlockStatement(block) => collect_declared_names_in(&block.body, out),
            Statement::IfStatement(if_stmt) => {
                collect_declared_names_in(std::slice::from_ref(&if_stmt.consequent), out);
                if let Some(alternate) = &if_stmt.alternate {
                    collect_declared_names_in(std::slice::from_ref(&*alternate), out);
                }
            }
            Statement::WhileStatement(while_stmt) => {
                collect_declared_names_in(std::slice::from_ref(&while_stmt.body), out)
            }
            Statement::DoWhileStatement(do_stmt) => {
                collect_declared_names_in(std::slice::from_ref(&do_stmt.body), out)
            }
            Statement::ForStatement(for_stmt) => {
                if let Some(ForStatementInit::VariableDeclaration(decl)) = &for_stmt.init {
                    for declarator in &decl.declarations {
                        collect_binding_names(&declarator.id, out);
                    }
                }
                collect_declared_names_in(std::slice::from_ref(&for_stmt.body), out);
            }
            Statement::ForInStatement(for_in) => {
                if let ForStatementLeft::VariableDeclaration(decl) = &for_in.left {
                    for declarator in &decl.declarations {
                        collect_binding_names(&declarator.id, out);
                    }
                }
                collect_declared_names_in(std::slice::from_ref(&for_in.body), out);
            }
            Statement::ForOfStatement(for_of) => {
                if let ForStatementLeft::VariableDeclaration(decl) = &for_of.left {
                    for declarator in &decl.declarations {
                        collect_binding_names(&declarator.id, out);
                    }
                }
                collect_declared_names_in(std::slice::from_ref(&for_of.body), out);
            }
            Statement::SwitchStatement(switch) => {
                for case in &switch.cases {
                    collect_declared_names_in(&case.consequent, out);
                }
            }
            Statement::TryStatement(try_stmt) => {
                collect_declared_names_in(&try_stmt.block.body, out);
                if let Some(handler) = &try_stmt.handler {
                    collect_declared_names_in(&handler.body.body, out);
                }
                if let Some(finalizer) = &try_stmt.finalizer {
                    collect_declared_names_in(&finalizer.body, out);
                }
            }
            Statement::LabeledStatement(labeled) => {
                collect_declared_names_in(std::slice::from_ref(&labeled.body), out)
            }
            _ => {}
        }
    }
}

fn collect_var_names_from_declaration(decl: &VariableDeclaration<'_>, out: &mut Vec<String>) {
    if decl.kind != VariableDeclarationKind::Var {
        return;
    }
    for declarator in &decl.declarations {
        collect_binding_names(&declarator.id, out);
    }
}

fn collect_var_names_from_statement(stmt: &Statement<'_>, out: &mut Vec<String>) {
    match stmt {
        Statement::VariableDeclaration(decl) => collect_var_names_from_declaration(decl, out),
        Statement::BlockStatement(block) => collect_var_names(&block.body, out),
        Statement::IfStatement(if_stmt) => {
            collect_var_names_from_statement(&if_stmt.consequent, out);
            if let Some(alternate) = &if_stmt.alternate {
                collect_var_names_from_statement(alternate, out);
            }
        }
        Statement::WhileStatement(while_stmt) => {
            collect_var_names_from_statement(&while_stmt.body, out)
        }
        Statement::DoWhileStatement(do_while) => {
            collect_var_names_from_statement(&do_while.body, out)
        }
        Statement::ForStatement(for_stmt) => {
            if let Some(ForStatementInit::VariableDeclaration(decl)) = &for_stmt.init {
                collect_var_names_from_declaration(decl, out);
            }
            collect_var_names_from_statement(&for_stmt.body, out);
        }
        Statement::ForOfStatement(for_of) => {
            if let ForStatementLeft::VariableDeclaration(decl) = &for_of.left {
                collect_var_names_from_declaration(decl, out);
            }
            collect_var_names_from_statement(&for_of.body, out);
        }
        Statement::ForInStatement(for_in) => {
            if let ForStatementLeft::VariableDeclaration(decl) = &for_in.left {
                collect_var_names_from_declaration(decl, out);
            }
            collect_var_names_from_statement(&for_in.body, out);
        }
        Statement::SwitchStatement(switch) => {
            for case in &switch.cases {
                collect_var_names(&case.consequent, out);
            }
        }
        Statement::TryStatement(try_stmt) => {
            collect_var_names(&try_stmt.block.body, out);
            if let Some(handler) = &try_stmt.handler {
                collect_var_names(&handler.body.body, out);
            }
            if let Some(finalizer) = &try_stmt.finalizer {
                collect_var_names(&finalizer.body, out);
            }
        }
        Statement::LabeledStatement(labeled) => {
            collect_var_names_from_statement(&labeled.body, out)
        }
        // Function/class declarations are their own scope, and expression
        // statements cannot declare a `var`.
        _ => {}
    }
}

    /// Every lexical (`let`/`const`/`class`) name declared in a statement list at
/// any statement depth. Nested function bodies are not descended into — their
/// bindings belong to their own function. Used by capture analysis so a block
/// `let` referenced by a nested closure gets a cell (P2 §2.5).
fn collect_lexical_names_deep(stmts: &[Statement<'_>], out: &mut Vec<String>) {
    fn from_decl(decl: &VariableDeclaration<'_>, out: &mut Vec<String>) {
        if decl.kind == VariableDeclarationKind::Var {
            return;
        }
        for d in &decl.declarations {
            collect_binding_names(&d.id, out);
        }
    }
    fn from_stmt(stmt: &Statement<'_>, out: &mut Vec<String>) {
        match stmt {
            Statement::VariableDeclaration(decl) => from_decl(decl, out),
            Statement::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    out.push(id.name.to_string());
                }
            }
            Statement::BlockStatement(block) => collect_lexical_names_deep(&block.body, out),
            Statement::IfStatement(i) => {
                from_stmt(&i.consequent, out);
                if let Some(alt) = &i.alternate {
                    from_stmt(alt, out);
                }
            }
            Statement::WhileStatement(w) => from_stmt(&w.body, out),
            Statement::DoWhileStatement(d) => from_stmt(&d.body, out),
            // A `for (let i …)` head keeps the existing per-iteration *copy*
            // semantics — it is already correct for closures. Only lexical
            // declarations **inside** a block get a shared cell (P2 §2.5).
            Statement::ForStatement(f) => {
                if let Some(ForStatementInit::VariableDeclaration(decl)) = &f.init {
                    from_decl(decl, out);
                }
                from_stmt(&f.body, out);
            }
            Statement::ForOfStatement(f) => {
                if let ForStatementLeft::VariableDeclaration(decl) = &f.left {
                    from_decl(decl, out);
                }
                from_stmt(&f.body, out);
            }
            Statement::ForInStatement(f) => {
                if let ForStatementLeft::VariableDeclaration(decl) = &f.left {
                    from_decl(decl, out);
                }
                from_stmt(&f.body, out);
            }
            Statement::SwitchStatement(s) => {
                for case in &s.cases {
                    collect_lexical_names_deep(&case.consequent, out);
                }
            }
            Statement::TryStatement(t) => {
                collect_lexical_names_deep(&t.block.body, out);
                if let Some(h) = &t.handler {
                    // B5: catch 参数也是块级绑定；闭包捕获它时必须进 cell 名单。
                    if let Some(param) = &h.param {
                        collect_binding_names(&param.pattern, out);
                    }
                    collect_lexical_names_deep(&h.body.body, out);
                }
                if let Some(f) = &t.finalizer {
                    collect_lexical_names_deep(&f.body, out);
                }
            }
            Statement::LabeledStatement(l) => from_stmt(&l.body, out),
            // Function / class expressions and declarations own their scope.
            _ => {}
        }
    }
    for stmt in stmts {
        from_stmt(stmt, out);
    }
}

/// Every identifier a binding pattern declares (`var [a, {b: c}] = …`).
fn collect_binding_names(pattern: &BindingPattern<'_>, out: &mut Vec<String>) {
    match pattern {
        BindingPattern::BindingIdentifier(id) => out.push(id.name.to_string()),
        BindingPattern::AssignmentPattern(ap) => collect_binding_names(&ap.left, out),
        BindingPattern::ObjectPattern(op) => {
            for prop in &op.properties {
                collect_binding_names(&prop.value, out);
            }
            if let Some(rest) = &op.rest {
                collect_binding_names(&rest.argument, out);
            }
        }
        BindingPattern::ArrayPattern(ap) => {
            for element in ap.elements.iter().flatten() {
                collect_binding_names(element, out);
            }
            if let Some(rest) = &ap.rest {
                collect_binding_names(&rest.argument, out);
            }
        }
    }
}

/// Whether `stmt` is an iteration statement, i.e. the only kind of body a label
/// can attach a `continue` target to (ES `IsLabelledFunction` / the early error
/// for `continue`).
fn is_iteration_statement(stmt: &Statement<'_>) -> bool {
    matches!(
        stmt,
        Statement::WhileStatement(_)
            | Statement::DoWhileStatement(_)
            | Statement::ForStatement(_)
            | Statement::ForOfStatement(_)
            | Statement::ForInStatement(_)
    )
}

/// Whether `expr` is one of the forms ES **NamedEvaluation** renames: an
/// anonymous function, an arrow, or an anonymous class.
///
/// A *named* function expression keeps its own name (`var f = function g() {}`
/// is `g`), and an already-computed value has nothing to rename — so everything
/// else is left alone.
fn is_anonymous_function_expression(expr: &Expression<'_>) -> bool {
    match expr {
        // Parentheses are transparent for `IsAnonymousFunctionDefinition`:
        // `[f = (function () {})] = []` still names the function `f`. The parser
        // keeps them in the AST (`preserve_parens`), so unwrap first — without
        // this the function kept the empty name it was created with.
        Expression::ParenthesizedExpression(paren) => {
            is_anonymous_function_expression(&paren.expression)
        }
        Expression::FunctionExpression(func) => func.id.is_none(),
        Expression::ArrowFunctionExpression(_) => true,
        Expression::ClassExpression(class) => class.id.is_none(),
        _ => false,
    }
}

/// The name a *binding* target lends to an anonymous function in its default:
/// `[f = function () {}] = []` names it `f`. `None` for a nested pattern.
fn pattern_hint_name(pattern: &BindingPattern<'_>) -> Option<String> {
    match pattern {
        BindingPattern::BindingIdentifier(id) => Some(id.name.to_string()),
        _ => None,
    }
}

/// Same for an *assignment* target (`[f = function () {}] = []` in statement
/// position). `None` for a member target, which has no name to lend.
fn target_hint_name(target: &AssignmentTarget<'_>) -> Option<String> {
    match target {
        AssignmentTarget::AssignmentTargetIdentifier(id) => Some(id.name.to_string()),
        _ => None,
    }
}

/// Whether `stmt` is (or directly contains) a `super(...)` call.
///
/// A derived constructor's instance fields become initializable the moment
/// `super()` returns, so the emission point is the statement that called it.
/// `super();` is the shape that matters, with `{ super(); }` and `if (c) super();`
/// worth covering; a `super()` buried inside a larger expression keeps the old
/// (approximate) behaviour rather than silently skipping the fields.
fn statement_calls_super(stmt: &Statement<'_>) -> bool {
    match stmt {
        Statement::ExpressionStatement(expr_stmt) => {
            matches!(
                &expr_stmt.expression,
                Expression::CallExpression(call) if matches!(&call.callee, Expression::Super(_))
            )
        }
        Statement::BlockStatement(block) => block.body.iter().any(statement_calls_super),
        Statement::IfStatement(if_stmt) => {
            statement_calls_super(&if_stmt.consequent)
                || if_stmt
                    .alternate
                    .as_ref()
                    .is_some_and(|alt| statement_calls_super(alt))
        }
        _ => false,
    }
}

/// Debug name for a class member function (`C.m`, `C.[computed]`).
/// The `name` a class member's function is created with (ES 19.2.4.2
/// `SetFunctionName`): the property key, with `get ` / `set ` in front of an
/// accessor.
///
/// The qualified `Class.member` form used to be passed here as a debug label and
/// leaked into `Function.prototype.name`; spec name is the bare key.
/// `None` means the key is only known at run time (computed), so the caller has
/// to emit `SetFunctionName` with the evaluated key instead.
fn static_member_name(key: &MemberKey, accessor: Option<bool>) -> Option<String> {
    match key {
        MemberKey::Static(name) => {
            let prefix = match accessor {
                Some(true) => "get ",
                Some(false) => "set ",
                None => "",
            };
            Some(format!("{prefix}{name}"))
        }
        MemberKey::Dynamic(_) => None,
    }
}

/// Lowers oxc AST nodes into IR instructions.
pub struct JSASTLower<'a> {
    builder: &'a mut dyn InstBuilder,
    symbols: SymbolTable<Variable>,
    /// Shared across all lowerers of one compilation: a binding keeps one id
    /// even when a nested function's environment is a different frame.
    bindings: std::rc::Rc<std::cell::RefCell<crate::compiler::binding::BindingTable>>,
    loop_contexts: Vec<LoopContext>,
    /// Protocol iterators whose `for-of` body is currently being lowered.
    /// A `return` / `throw` inside the body owes each of them an
    /// `IteratorClose` (ES 15.5.5.9 / 13.14.2), innermost first.
    active_iterators: Vec<(Value, usize)>,
    /// Open `label:` targets, innermost last.
    labels: Vec<LabelContext>,
    /// Labels that have been seen but not yet bound to a jump target.
    ///
    /// `outer: for (…)` lowers the label *before* the loop knows its own blocks,
    /// so the label waits here and `enter_loop_context` claims it — that is how
    /// `a: b: for (…)` gives both names the same targets.
    pending_labels: Vec<String>,
    /// Current SEH depth (number of nested try blocks)
    seh_depth: usize,
    /// Arrow function this capture: if Some, contains the variable holding captured `this`
    arrow_this_var: Option<Value>,
    /// True only for the lowerer of the script's top-level `main` function.
    ///
    /// Script-level bindings are also published into the *global environment*
    /// (`StoreEnv`) so that nested functions — which get their own frame and
    /// cannot read the caller's registers — can still resolve them via
    /// `LoadEnv`. This is what makes closures over script scope work.
    is_script: bool,
    /// Nesting depth of block/catch scopes; 0 means "directly in script scope".
    scope_depth: usize,
    /// Scope level `var` bindings belong to: the enclosing *function* (or the
    /// script), never the block the declaration appears in.
    var_scope: usize,
    /// Set while a `var` declarator's pattern is being bound, so its names land in
    /// `var_scope` rather than in the current block scope.
    var_binding: bool,
    /// One entry per open `try` statement (parallel to `seh_depth`).
    seh_frames: Vec<SehFrameInfo>,
    /// Names published into the global environment by this (script) lowerer.
    global_names: std::collections::HashSet<String>,
    /// Names registered in the script's **declarative record** (`let`/`const`/
    /// `class` at script scope). Publishing one of these initializes that
    /// record's entry — it is not a property of the global object, so
    /// `globalThis.x` stays `undefined`.
    script_lexical: std::collections::HashSet<String>,
    /// 本脚本里出现过 const / class 声明的名字（深递归，见
    /// collect_script_const_names）。define_global 用它决定一次声明写入是
    /// InitLexical（合法）而不是 StoreEnv（运行期会按常量赋值拒绝）。
    script_consts: std::collections::HashSet<String>,
    /// 当前函数是否严格代码。脚本 lowerer 从顶层 directive 设置，嵌套函数
    /// 从自身 directive 或本字段继承（strict 是可继承的，P2 §2.1）。
    strict: bool,
    /// This function's own bindings that a **nested** function captures.
    ///
    /// They stop living in registers and start living in shared cells
    /// (`Opcode::MakeCell` in the prologue, `LoadEnv`/`StoreEnv` at every use),
    /// so a closure sees the binding itself instead of a snapshot of its value
    /// at closure-creation time. Everything else keeps register storage:
    /// block-scoped bindings (loop heads included) deliberately keep the
    /// *copy* semantics, which is what gives `for (let i …) fns.push(() => i)`
    /// its per-iteration values.
    ///
    /// The script's own scope is exempt: its bindings are already shared
    /// (script record / global object), so the script lowerer never allocates
    /// cells.
    captured_locals: std::collections::HashSet<String>,
    /// Subset of `captured_locals` bound in a *block* rather than the function
    /// scope: their cells are created at the declaration (not the prologue)
    /// and retired when the block exits (P2 §2.5).
    block_cells: std::collections::HashSet<String>,
    /// True while a parameter's default value is being lowered.
    ///
    /// ES 9.2.10 step 27: when a function has parameter expressions, its body's
    /// `var`s live in a *separate* environment, so a closure created in the
    /// parameter list must not see them (`function f(_ = () => x) { var x = 1 }`
    /// answers the outer `x`). Those names are not bound yet at this point,
    /// which is how they are told apart from the parameters — a parameter *is*
    /// visible to the defaults that follow it.
    in_param_default: bool,
    /// 下一个被 lowering 的函数是方法/访问器时的完整定义 span。
    /// 在 `lower_function_inner` 里消费，避免函数被 `MakeFuncObj` 装箱后
    /// 再也拿不到 func id。
    pending_function_source: Option<(oxc_span::Span, bool)>,
    /// 完整脚本文本；函数 span 从这里切片得到 `Function.prototype.toString` 的源码。
    source: &'a str,
}

impl<'a> JSASTLower<'a> {
    pub fn new(
        builder: &'a mut dyn InstBuilder,
        symbols: SymbolTable<Variable>,
        bindings: std::rc::Rc<std::cell::RefCell<crate::compiler::binding::BindingTable>>,
        source: &'a str,
    ) -> Self {
        // The innermost scope of the incoming table is where this function's
        // parameters and `var`s live (a nested function gets a *clone* of the
        // outer table, with the captured names removed).
        let var_scope = symbols.scope_count().saturating_sub(1);
        Self {
            builder,
            symbols,
            bindings,
            loop_contexts: Vec::new(),
            active_iterators: Vec::new(),
            labels: Vec::new(),
            pending_labels: Vec::new(),
            seh_depth: 0,
            arrow_this_var: None,
            is_script: false,
            scope_depth: 0,
            var_scope,
            var_binding: false,
            seh_frames: Vec::new(),
            global_names: std::collections::HashSet::new(),
            script_lexical: std::collections::HashSet::new(),
            script_consts: std::collections::HashSet::new(),
            captured_locals: std::collections::HashSet::new(),
            block_cells: std::collections::HashSet::new(),
            in_param_default: false,
            strict: false,
            pending_function_source: None,
            source,
        }
    }

    /// Create the lowerer for the script's top level.
    pub fn new_script(
        builder: &'a mut dyn InstBuilder,
        symbols: SymbolTable<Variable>,
        bindings: std::rc::Rc<std::cell::RefCell<crate::compiler::binding::BindingTable>>,
        source: &'a str,
    ) -> Self {
        let mut lower = Self::new(builder, symbols, bindings, source);
        lower.is_script = true;
        lower
    }

    /// 从完整脚本文本里切出 AST span 对应的源码（`Function.prototype.toString`）。
    fn source_slice(&self, start: u32, end: u32) -> String {
        let (start, end) = (start as usize, end as usize);
        self.source.get(start..end).unwrap_or("").to_string()
    }

    /// 把对象字面量 / 类成员定义的完整源码挂到刚创建的函数上。
    /// `Function.prototype.toString` 要返回 `get f() {}` / `f() {}` 这样的
    /// 完整语法，而 Function 表达式自身的 span 只覆盖参数与函数体。
    fn set_function_source(&mut self, value: &Value, span: oxc_span::Span) {
        let Value::FuncRef(id) = value else {
            return;
        };
        let raw = self.source_slice(span.start, span.end);
        let owned = raw.trim_start();
        let trimmed = if let Some(rest) = owned.strip_prefix("static") {
            // `static /* comment */ m() {}` 的源码要去掉 `static` 与它后面的
            // 注释，从方法名/访问器关键字开始。
            let mut rest = rest.trim_start();
            loop {
                if let Some(after) = rest.strip_prefix("/*") {
                    if let Some(end) = after.find("*/") {
                        rest = after[end + 2..].trim_start();
                        continue;
                    }
                }
                if let Some(after) = rest.strip_prefix("//") {
                    if let Some(end) = after.find('\n') {
                        rest = after[end + 1..].trim_start();
                        continue;
                    }
                }
                break;
            }
            rest
        } else {
            owned
        };
        if let Some(func) = self.builder.module_mut().functions.get_mut(id.as_usize()) {
            func.signature.source = Some(trimmed.to_string());
            func.signature.is_method = true;
        }
    }

    /// Whether a binding declared right here becomes a script-level global.
    fn at_script_scope(&self) -> bool {
        self.is_script && self.scope_depth == 0
    }

    /// Whether a `var` binding belongs to the script's own scope (so it must also
    /// be published into the global environment). A `var` inside a *block* at
    /// script level still creates a global: `{ var a = 1; } a` is 1.
    fn at_script_var_scope(&self) -> bool {
        self.is_script && self.var_scope == 0
    }

    /// Index of the innermost open scope.
    fn current_scope(&self) -> usize {
        self.symbols.scope_count().saturating_sub(1)
    }

    /// Whether a binding right here is published into the global environment.
    ///
    /// A script-scope `var` counts even when it sits inside a block or a loop
    /// head (a loop opens a scope, which would otherwise switch the publish off
    /// while the *read* still went through `LoadEnv` — that is how
    /// `for (var [c = 23] = [undefined]; …)` ended up reading `undefined`).
    fn publishes_as_global(&self) -> bool {
        if self.var_binding {
            self.at_script_var_scope()
        } else {
            self.at_script_scope()
        }
    }

    /// Throw the `ReferenceError` the temporal dead zone raises, and return an
    /// `undefined` value so the expression that read the binding still has one.
    fn throw_tdz(&mut self, name: &str) -> Value {
        let message = self.builder.load_constant(crate::bytecode::Constant::String(
            std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(&format!("Cannot access '{name}' before initialization"))),
        ));
        let ctor = self
            .builder
            .load_external_variable(self.binding_id("ReferenceError"));
        let error = self.builder.new_(ctor, vec![message]);
        self.builder.throw_value(error);
        Value::Primitive(Primitive::Undefined)
    }

    /// `delete super.x` raises a ReferenceError (ES 13.5.1).
    fn throw_delete_super(&mut self) -> Value {
        let message = self.builder.load_constant(crate::bytecode::Constant::String(
            std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str("Delete of a super property is not allowed")),
        ));
        let ctor = self
            .builder
            .load_external_variable(self.binding_id("ReferenceError"));
        let error = self.builder.new_(ctor, vec![message]);
        self.builder.throw_value(error);
        Value::Primitive(Primitive::Undefined)
    }

    /// The `TypeError` an assignment to an immutable binding raises
    /// (`const c = 1; c = 2`, and the same for a `class` name).
    ///
    /// Emitted **at the assignment site** rather than deferred to the store:
    /// `SetMutableBinding` on an immutable binding fails unconditionally, so the
    /// throw does not depend on control flow. Callers evaluate the right-hand
    /// side first — the spec evaluates the RHS before `PutValue`, so
    /// `const c = 1; c = f()` still calls `f`.
    ///
    /// The value returned keeps the expression well-formed (an assignment is an
    /// expression); it is never observed because the block ends in a throw.
    fn throw_const_assignment(&mut self, name: &str) -> Value {
        let message = self.builder.load_constant(crate::bytecode::Constant::String(
            std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(&format!("Assignment to constant variable '{name}'"))),
        ));
        let ctor = self
            .builder
            .load_external_variable(self.binding_id("TypeError"));
        let error = self.builder.new_(ctor, vec![message]);
        self.builder.throw_value(error);
        Value::Primitive(Primitive::Undefined)
    }

    /// Flip already-created bindings to immutable (`const` / `class`).
    ///
    /// A destructuring declaration binds its leaves inside `bind_pattern`, after
    /// which this runs to apply the declaration's kind. Names that do not
    /// resolve (an exotic pattern) are ignored — the write paths then fall back
    /// to the environment, which has its own const set for script scope.
    fn mark_bindings_immutable(&mut self, names: &[String]) {
        for name in names {
            if let Some(variable) = self.symbols.lookup_mut(name) {
                variable.mutable = false;
            }
        }
    }

    /// Record a binding, honouring `var`'s function scope.
    fn insert_binding(&mut self, name: &str, variable: Variable) {
        if self.var_binding {
            self.symbols
                .insert_at(self.var_scope, name.to_string(), variable);
        } else {
            self.symbols.insert(name.to_string(), variable);
        }
    }

    // --------------------------- captured locals ---------------------------
    //
    // A binding a nested function captures stops being a register and becomes a
    // shared cell (see `captured_locals`). The three helpers below are the only
    // places that decide which storage a name uses; every read and write of a
    // *binding* goes through them.

    /// Fill in `captured_locals` for the function about to be lowered.
    ///
    /// Runs before anything is emitted: the prologue has to know the names
    /// before the parameter binding (a captured parameter's value must land in
    /// its cell) and before any hoisted declaration creates a closure that
    /// looks the cell up.
    fn prepare_captured_locals(
        &mut self,
        params: &FormalParameters<'_>,
        body: &FunctionBody<'_>,
        name: Option<&str>,
    ) {
        self.captured_locals.clear();
        self.block_cells.clear();
        let mut nested_refs = std::collections::HashSet::new();
        let mut scratch = std::collections::HashSet::new();
        self.collect_free_idents_from_body(body, &mut nested_refs, &mut scratch, true);
        // Script-level `var` / `let` are already shared (global object / script
        // record), so they never need cells. Block-level `let` inside a script
        // *does*: a closure in that block must see later writes (R2).
        let mut fn_names = if self.is_script {
            std::collections::HashSet::new()
        } else {
            self.function_scope_names(params, body)
        };
        // 具名函数表达式的名字绑定在函数自己的环境里；内层闭包引用它时
        // 必须有 cell（copy_fallback 已删除，P2 §2.5）。
        if let Some(name) = name {
            fn_names.insert(name.to_string());
        }
        let mut deep_lexical = Vec::new();
        collect_lexical_names_deep(&body.statements, &mut deep_lexical);
        let mut all_names = fn_names.clone();
        all_names.extend(deep_lexical);
        if self.is_script {
            let mut top = Vec::new();
            collect_lexical_names(&body.statements, &mut top);
            for (name, _) in top {
                all_names.remove(&name);
            }
        }
        for name in nested_refs {
            let name = name.to_string();
            if !all_names.contains(&name)
                || self.global_names.contains(&name)
                || self.script_lexical.contains(&name)
            {
                continue;
            }
            if !fn_names.contains(&name) {
                self.block_cells.insert(name.clone());
            }
            self.captured_locals.insert(name);
        }
    }

    /// 脚本下 `lower_program` 专用的捕获分析：脚本顶层绑定已由 global object /
    /// script declarative record 共享，只有**块内** `let` 被闭包引用时才建 cell。
    fn prepare_script_cell_captures(&mut self, stmts: &[Statement<'_>]) {
        self.captured_locals.clear();
        self.block_cells.clear();
        let mut nested_refs = std::collections::HashSet::new();
        let mut scratch = std::collections::HashSet::new();
        for stmt in stmts {
            self.collect_free_idents_from_statement(stmt, &mut nested_refs, &mut scratch, true);
        }
        let mut deep = Vec::new();
        collect_lexical_names_deep(stmts, &mut deep);
        let mut top = Vec::new();
        collect_lexical_names(stmts, &mut top);
        let top_names: std::collections::HashSet<String> =
            top.into_iter().map(|(name, _)| name).collect();
        // 顶层 class 声明的名字进入 script declarative record，由所有帧共享；
        // 不能给它建 cell，否则 constructor 体内读到的 C 与外部的 C 不同一。
        let mut declared_classes: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for stmt in stmts {
            if let Statement::ClassDeclaration(class) = stmt
                && let Some(id) = &class.id
            {
                declared_classes.insert(id.name.to_string());
            }
        }
        for name in nested_refs {
            let name = name.to_string();
            if !deep.contains(&name)
                || top_names.contains(&name)
                || declared_classes.contains(&name)
                || self.global_names.contains(&name)
                || self.script_lexical.contains(&name)
            {
                continue;
            }
            self.block_cells.insert(name.clone());
            self.captured_locals.insert(name);
        }
    }

    /// Every name bound in **this function's own scope**: parameters, `var`s
    /// (hoisted out of every block), the top-level `function` declarations, the
    /// top-level `let`/`const`/`class`, and `arguments`.
    ///
    /// Deliberately *not* the block-scoped bindings: those keep the copy
    /// semantics (a `for (let …)` head hands each iteration its own value).
    fn function_scope_names(
        &self,
        params: &FormalParameters<'_>,
        body: &FunctionBody<'_>,
    ) -> std::collections::HashSet<String> {
        let mut names = std::collections::HashSet::new();
        let mut scratch = Vec::new();
        for p in &params.items {
            scratch.clear();
            collect_binding_names(&p.pattern, &mut scratch);
            names.extend(scratch.drain(..));
        }
        if let Some(rest) = params.rest.as_deref() {
            scratch.clear();
            collect_binding_names(&rest.rest.argument, &mut scratch);
            names.extend(scratch.drain(..));
        }
        let mut vars = Vec::new();
        collect_var_names(&body.statements, &mut vars);
        names.extend(vars);
        let mut lexicals = Vec::new();
        collect_lexical_names(&body.statements, &mut lexicals);
        names.extend(lexicals.into_iter().map(|(name, _is_const)| name));
        for stmt in &body.statements {
            if let Statement::FunctionDeclaration(func) = stmt
                && let Some(id) = &func.id
            {
                names.insert(id.name.to_string());
            }
        }
        names.insert("arguments".to_string());
        names
    }

    /// Whether `name` is one of this function's captured locals — i.e. whether
    /// reads and writes must go through its cell.
    ///
    /// The depth check is what keeps a *block-scoped* shadow out: `lookup_depth`
    /// answers with the scope the innermost binding lives in, and only the
    /// function's own scope (`var_scope`) is cell-backed.
    fn is_env_backed(&self, name: &str) -> bool {
        // 函数作用域与块级被捕获绑定都走 cell：后者在声明点建 cell、块退出时回收
        // （P2 §2.5）。这里的名字一定已被 `prepare_captured_locals` 过滤为本函数
        // 绑定的名字，不会误捕获外层同名绑定。
        if !self.is_captured_local(name) {
            return false;
        }
        // B5: 脚本顶层 var/let 与 catch 参数同名时，外部读写必须走全局环境，
        // 不能误写进 catch 参数的 cell。
        if (self.global_names.contains(name) || self.script_lexical.contains(name))
            && !self.block_cells.contains(name)
        {
            return false;
        }
        true
    }

    /// Whether `name` is a captured local, ignoring the symbol table.
    ///
    /// The declaration sites (parameters, hoisted functions, `arguments`) run
    /// *before* the binding is recorded, so `is_env_backed`'s depth check would
    /// answer `false` there. Parameters always live in this function's scope, so
    /// the name alone is enough.
    fn is_captured_local(&self, name: &str) -> bool {
        // Script-level bindings are filtered out of `captured_locals` by
        // `prepare_captured_locals`; only genuine block cells remain here.
        self.captured_locals.contains(name)
    }

    /// Read a binding: through its cell when it is captured, from its register
    /// otherwise.
    fn load_binding(&mut self, name: &str) -> Value {
        if self.is_env_backed(name) {
            let id = self.binding_id(name);
            return self.builder.load_env(id);
        }
        match self.symbols.lookup(name) {
            Some(var) => var.slot,
            None => {
                let id = self.binding_id(name);
                self.builder.load_external_variable(id)
            }
        }
    }

    /// Write a binding: through its cell when it is captured, into its register
    /// otherwise. A name with no binding at all is a global assignment.
    fn store_binding(&mut self, name: &str, value: Value) {
        if self.is_env_backed(name) {
            let id = self.binding_id(name);
            self.builder.store_env(id, value);
            return;
        }
        if let Some(var) = self.symbols.lookup(name) {
            self.builder.assign(var.slot, value);
        }
    }

    /// Initialize a captured binding: the one write that may fill an
    /// uninitialized cell in (`InitLexical`), or the binding's own register.
    ///
    /// Declaration sites use this; ordinary assignments use `store_binding`,
    /// which refuses to write a cell that is still in its dead zone.
    fn init_binding(&mut self, name: &str, value: Value) {
        if self.is_captured_local(name) {
            let id = self.binding_id(name);
            self.builder.init_lexical(id, value);
            return;
        }
        if let Some(var) = self.symbols.lookup(name) {
            self.builder.assign(var.slot, value);
        }
    }

    /// Emit one `MakeCell` per captured local, in the function prologue.
    fn emit_captured_cells(&mut self) {
        if self.captured_locals.is_empty() {
            return;
        }
        // Sorted for determinism: the set's iteration order is arbitrary, and
        // the emitted instruction stream should not be.
        let mut names: Vec<String> = self
            .captured_locals
            .iter()
            .filter(|name| !self.block_cells.contains(*name))
            .cloned()
            .collect();
        names.sort();
        for name in names {
            let id = self.binding_id(&name);
            self.builder.make_cell(id);
        }
    }

    /// Publish `name -> value` into the environment (script scope only).
    ///
    /// For a `var` (or a `function` declaration) that is the global *object* —
    /// `globalThis.x` becomes the value. For a script-scope `let`/`const`/`class`
    /// it initializes the script's declarative record instead: the name is
    /// visible to nested functions and to later reads, but it is deliberately
    /// **not** a property of the global object.
    fn define_global(&mut self, name: &str, value: Value) {
        // 声明写入：脚本作用域的 let/const/class（在 script_lexical 里），
        // 以及**没有**被提升进脚本记录、但确实是 const 声明的名字（switch
        // 分支里的 case 1: const x = 1）。后者如果走 StoreEnv，会被运行期的
        // 常量赋值检查当成非法写入 —— 而它正是初始化。
        if self.script_lexical.contains(name) || self.script_consts.contains(name) {
            let id = self.binding_id(name);
            self.builder.init_lexical(id, value);
        } else {
            let id = self.binding_id(name);
            self.builder.store_external_variable(id, value);
        }
        self.global_names.insert(name.to_string());
    }

    /// Re-publish a global after it has been reassigned.
    fn sync_global(&mut self, name: &str, value: Value) {
        if self.global_names.contains(name) {
            self.store_global_name(name, value);
        }
    }

    fn store_global_name(&mut self, name: &str, value: Value) {
        let id = self.binding_id(name);
        self.builder.store_external_variable(id, value);
    }

    fn load_global_name(&mut self, name: &str) -> Value {
        let id = self.binding_id(name);
        self.builder.load_external_variable(id)
    }

    /// Lower a complete JS program (top-level).
    pub fn lower_program(&mut self, program: &Program<'_>) {
        // Strictness is lexical and inherited: hoisted function declarations
        // below are lowered before the statement list, so the script's own
        // directive must be known first (otherwise `"use strict";
        // function f(){}` would compile `f` as non-strict).
        self.strict = program
            .directives
            .iter()
            .any(|d| d.expression.value.as_str() == "use strict");
        // First pass: collect function declarations for hoisting
        // We can't alloc/assign yet because there's no current block
        let mut hoisted_funcs: Vec<(String, Value)> = Vec::new();
        for stmt in &program.body {
            if let Statement::FunctionDeclaration(func) = stmt {
                if let Some((name, val)) = self.collect_function_declaration(func) {
                    hoisted_funcs.push((name, val));
                }
            }
        }

        let entry = self.create_block("main");
        self.builder.switch_to_block(entry);
        self.builder.set_entry(entry);

        // 脚本里所有 `const` / `class` 名字（深递归）。`define_global` 与运行期的
        // `StoreEnv` 检查都用它，见 `collect_script_const_names`。
        self.script_consts = collect_script_const_names(&program.body);
        self.prepare_script_cell_captures(&program.body);

        // `var` names exist from the start of the script, even when their
        // declaration sits in a block that has not run yet.
        self.hoist_var_bindings(&program.body);
        // The same for the script scope's own `let`/`const`/`class` — in their
        // dead zone until their declaration runs, and registered in the script's
        // declarative record so nested functions can see them at all.
        self.hoist_lexical_bindings(&program.body, true);

        // Now assign hoisted functions (we have a current block).
        // A declaration keeps the memoized `Value::FuncRef` identity: both the
        // register and the global binding carry the same bare reference, which
        // the VM resolves to one stable FunctionObject. Function *expressions*
        // still go through `MakeFuncObj` and get a fresh object per evaluation
        // (P3 §3.3 / R1).
        for (name, func_val) in hoisted_funcs {
            let dst = self.builder.alloc();
            // P3：函数引用先物化成对象，运行期不再出现裸函数 id。
            let func_obj = self.builder.make_func_obj(func_val);
            self.builder.assign(dst, func_obj);
            if self.at_script_scope() {
                self.define_global(&name, func_obj);
            }
            self.symbols.insert(name, Variable::new(dst));
        }

        // Lower directives (e.g. "use strict", or standalone string literals like "hello";)
        // oxc parses standalone string expression statements as Directive Prologues.
        let mut last_expr: Option<Value> = None;
        for directive in &program.directives {
            let decoded = crate::compiler::source_text::decode_oxc_string(&directive.expression.value, directive.expression.lone_surrogates);
            let val = self.builder.load_constant(crate::bytecode::Constant::String(std::sync::Arc::new(decoded)));
            last_expr = Some(val);
        }

        // Second pass: lower statements
        for stmt in &program.body {
            match stmt {
                // Function declarations are already hoisted, skip them
                Statement::FunctionDeclaration(_) => {}
                _ => {
                    last_expr = self.lower_statement_with_result(stmt);
                }
            }
        }

        // Ensure entry block has a terminator, passing last expression as return value
        match last_expr {
            Some(val) => self.builder.make_halt_with_value(val),
            None => self.builder.make_halt(),
        }
    }

    // ──────────────────────── Statement Lowering ────────────────────────

    /// Lower a statement, returning the result value if it's an expression statement.
    fn lower_statement_with_result(&mut self, stmt: &Statement<'_>) -> Option<Value> {
        match stmt {
            Statement::ExpressionStatement(expr_stmt) => {
                Some(self.lower_expression(&expr_stmt.expression))
            }
            Statement::TryStatement(try_stmt) => self.lower_try(try_stmt),
            _ => {
                self.lower_statement(stmt);
                None
            }
        }
    }

    fn lower_statement(&mut self, stmt: &Statement<'_>) {
        match stmt {
            Statement::VariableDeclaration(decl) => self.lower_variable_declaration(decl),
            Statement::ExpressionStatement(expr_stmt) => {
                self.lower_expression(&expr_stmt.expression);
            }
            Statement::ReturnStatement(ret) => self.lower_return(ret),
            Statement::IfStatement(if_stmt) => self.lower_if(if_stmt),
            Statement::WhileStatement(while_stmt) => self.lower_while(while_stmt),
            Statement::DoWhileStatement(do_while) => self.lower_do_while(do_while),
            Statement::ForStatement(for_stmt) => self.lower_for(for_stmt),
            Statement::ForOfStatement(for_of) => self.lower_for_of(for_of),
            Statement::ForInStatement(for_in) => self.lower_for_in(for_in),
            Statement::SwitchStatement(switch) => self.lower_switch(switch),
            Statement::BlockStatement(block) => self.lower_block_stmt(block),
            Statement::LabeledStatement(labeled) => self.lower_labeled(labeled),
            Statement::BreakStatement(break_stmt) => self.lower_break(&break_stmt.label),
            Statement::ContinueStatement(continue_stmt) => {
                self.lower_continue(&continue_stmt.label)
            }
            Statement::ThrowStatement(throw) => self.lower_throw(throw),
            Statement::TryStatement(try_stmt) => {
                self.lower_try(try_stmt);
            }
            Statement::FunctionDeclaration(_) => {} // already hoisted
            Statement::ClassDeclaration(class) => self.lower_class_declaration(class),
            Statement::EmptyStatement(_) => {}
            _ => {
                log::warn!("unimplemented statement: {:?}", stmt);
            }
        }
    }

    fn lower_class_declaration(&mut self, class: &Class<'_>) {
        let class_val = self.lower_class(class);
        if let Some(id) = &class.id {
            // `lower_class` already bound this name (uninitialized, so the
            // heritage could not read it): write into that same slot instead of
            // allocating a second one for the same binding.
            let existing = self.symbols.lookup(id.name.as_str()).copied();
            let dst = match existing {
                Some(var) => var.slot,
                None => self.builder.alloc(),
            };
            self.builder.assign(dst, class_val);
            // Publish the *slot*, not `class_val`: the class body lowers into its
            // own blocks, and a value defined in one of them would reach
            // `init_lexical` through a block parameter nothing ever feeds — the
            // same trap that made the hoisted `var` slot necessary in B18.
            if self.at_script_scope() {
                self.define_global(&id.name.to_string(), dst);
            }
            self.symbols.mark_initialized(id.name.as_str());
            if existing.is_none() {
                self.symbols.insert(id.name.to_string(), Variable::new(dst));
            }
        }
    }

    /// Lower a class definition (both declarations and expressions).
    /// Returns a FunctionObject-wrapped constructor with prototype methods.
    fn lower_class(&mut self, class: &Class<'_>) -> Value {
        let class_name = class
            .id
            .as_ref()
            .map(|id| id.name.to_string())
            .unwrap_or_else(|| "<class>".to_string());

        /// One member of a class body.
        enum Member<'a> {
            Constructor(&'a Function<'a>),
            Method {
                key: MemberKey,
                func: &'a Function<'a>,
                def_span: oxc_span::Span,
            },
            Accessor {
                key: MemberKey,
                is_get: bool,
                func: &'a Function<'a>,
                def_span: oxc_span::Span,
            },
            StaticMethod {
                key: MemberKey,
                func: &'a Function<'a>,
                def_span: oxc_span::Span,
            },
            StaticAccessor {
                key: MemberKey,
                is_get: bool,
                func: &'a Function<'a>,
                def_span: oxc_span::Span,
            },
            StaticField {
                key: MemberKey,
                field: &'a PropertyDefinition<'a>,
            },
        }

        // 1. Walk the body in source order. Computed keys are evaluated right
        //    here — once, in order — exactly as ClassDefinitionEvaluation does.
        let mut members: Vec<Member<'_>> = Vec::new();
        let mut instance_fields: Vec<&PropertyDefinition<'_>> = Vec::new();

        for element in &class.body.body {
            match element {
                ClassElement::PropertyDefinition(property_def) => {
                    if property_def.r#static {
                        let key =
                            self.lower_member_key(&property_def.key, property_def.computed);
                        members.push(Member::StaticField {
                            key,
                            field: property_def,
                        });
                    } else {
                        // Instance fields are installed by the constructor, which
                        // evaluates their keys itself.
                        instance_fields.push(property_def);
                    }
                }
                ClassElement::MethodDefinition(method_def) => {
                    if method_def.kind == MethodDefinitionKind::Constructor {
                        members.push(Member::Constructor(method_def.value.as_ref()));
                        continue;
                    }
                    let is_accessor = matches!(
                        method_def.kind,
                        MethodDefinitionKind::Get | MethodDefinitionKind::Set
                    );
                    let is_get = method_def.kind == MethodDefinitionKind::Get;
                    let key = self.lower_member_key(&method_def.key, method_def.computed);
                    let func = method_def.value.as_ref();
                    let def_span = method_def.span;
                    members.push(if method_def.r#static {
                        if is_accessor {
                            Member::StaticAccessor { key, is_get, func, def_span }
                        } else {
                            Member::StaticMethod { key, func, def_span }
                        }
                    } else if is_accessor {
                        Member::Accessor { key, is_get, func, def_span }
                    } else {
                        Member::Method { key, func, def_span }
                    });
                }
                _ => {}
            }
        }

        // 2. Create the prototype object.
        //
        // With `extends P`, the prototype must inherit from `P.prototype`;
        // without it, a fresh object is enough.
        let mut super_ctor: Option<Value> = None;
        // A constructor of a class with `extends` is "derived": `this` starts
        // uninitialized and only `super()` binds it (ES 9.2.2).
        let has_heritage = class.super_class.is_some();
        // ES 15.7.14 `ClassDefinitionEvaluation` steps 2–3: the class's own name
        // is bound *before* the heritage expression is evaluated, and it starts
        // uninitialized. That is why `class x extends x {}` raises a
        // `ReferenceError` (the binding is in its temporal dead zone) rather than
        // reading whatever the enclosing scope happens to have — which is exactly
        // what `assert.throws(ReferenceError, …)` checks.
        // The name goes in a scope of its own: it has to *shadow* an outer binding
        // of the same name (`var q = class q extends q {}` must not read the outer
        // `q`), and that scope stays open for the rest of the definition so the
        // body can see the name too.
        let has_own_name = class.id.is_some();
        // A class declared at a function's top level has a *function-scoped*
        // name, and a nested method that reads it captures it — so the name has
        // to live in the same shared cell every other captured local uses. That
        // only works if the binding sits in this function's own scope, so the
        // extra shadowing scope is skipped in that one case; everywhere else
        // (a block-level class, a class expression) the name belongs to its own
        // scope and is captured as a value.
        let name_at_function_scope = self.symbols.scope_count() == self.var_scope + 1;
        let name_cell_backed =
            has_own_name && name_at_function_scope && self.captured_locals.contains(&class_name);
        let name_own_scope = has_own_name && !name_cell_backed;
        if name_own_scope {
            self.symbols.enter_scope();
            let dst = self.builder.alloc();
            self.builder
                .assign(dst, Value::Primitive(Primitive::Undefined));
            self.symbols
                .insert(class_name.clone(), Variable::uninitialized(dst));
        } else if has_own_name {
            let dst = self.builder.alloc();
            self.symbols
                .insert(class_name.clone(), Variable::uninitialized(dst));
        }
        let proto = match &class.super_class {
            Some(super_expr) => {
                let parent = self.lower_expression(super_expr);
                super_ctor = Some(parent);
                // ES 14.6.14: `extends null` 是合法的 —— 跳过 Get(parent,
                // "prototype")（对 null 会抛 TypeError），改用 null 作为
                // Object.create 的原型参数，使 C.prototype 的 [[Prototype]] 为 null。
                let object_fn = self.builder.load_external_variable(self.binding_id("Object"));
                let is_null = self.builder.binop(
                    crate::bytecode::Opcode::StrictEqual,
                    parent,
                    Value::Primitive(Primitive::Null),
                );
                let null_blk = self.create_block("class_proto_null");
                let parent_blk = self.create_block("class_proto_parent");
                let merge_blk = self.create_block("class_proto_merge");
                let result = self.builder.alloc();
                self.builder.br_if(is_null, null_blk, parent_blk);

                self.builder.switch_to_block(null_blk);
                let null_proto = self
                    .builder
                    .call_property(object_fn, "create", vec![Value::Primitive(Primitive::Null)]);
                self.builder.assign(result, null_proto);
                self.builder.jump(merge_blk);

                self.builder.switch_to_block(parent_blk);
                let parent_proto = self.builder.get_property(parent, "prototype");
                let parent_created =
                    self.builder
                        .call_property(object_fn, "create", vec![parent_proto]);
                self.builder.assign(result, parent_created);
                self.builder.jump(merge_blk);

                self.builder.switch_to_block(merge_blk);
                result
            }
            None => self.builder.make_object(),
        };

        // 3. Build the constructor function (only a non-computed `constructor`
        //    member counts as one; `['constructor']() {}` is an ordinary
        //    prototype method).
        //
        // An anonymous class expression is unnamed — ES creates its constructor
        // with `""` — while a named class takes the binding name. NamedEvaluation
        // may replace it later; that is how `var C = class {}` answers `"C"`.
        let ctor_name = class.id.as_ref().map(|_| class_name.clone());
        let mut constructor_id = None;
        for member in &members {
            if let Member::Constructor(func) = member {
                // `C.name` is the class name (ES 14.5.14 ClassDefinitionEvaluation
                // sets the constructor's name to the binding identifier).
                // The instance-field initialisers run in the constructor's scope,
                // so their references are the constructor's captures too.
                let captured = self.free_idents_of_class_member(
                    &func.params,
                    func.body.as_deref(),
                    &instance_fields,
                );
                constructor_id = Some(self.lower_function_inner(
                    ctor_name.clone(),
                    &func.params,
                    func.body.as_ref().unwrap(),
                    None,
                    false,
                    &captured,
                    false,
                    &instance_fields,
                    false,
                    false,
                    has_heritage,
                    Some(self.source_slice(class.span.start, class.span.end)),
                ));
                self.emit_closure_vars(&captured);
            }
        }

        // 4. If no constructor, create a default one
        let constructor_id = constructor_id.unwrap_or_else(|| {
            let func_sig = FuncSignature::new(ctor_name.clone().unwrap_or_default(), vec![]);
            let func_sig = FuncSignature {
                source: Some(self.source_slice(class.span.start, class.span.end)),
                ..func_sig
            };
            // The default constructor of a derived class forwards every
            // argument: `constructor(...args) { super(...args); }` (ES 14.5.15).
            let func_sig = if has_heritage {
                func_sig.as_derived_ctor()
            } else {
                func_sig
            };
            let func_id = self.builder.module_mut().declare_function(func_sig.clone());
            let mut func = IrFunction::new(func_id, func_sig);
            // Same scope rules as any other nested function: a script-level `var`
            // read here must go through the environment. Cloning the raw table
            // made a field's computed key (`class K { [key] = 1 }`) read the
            // *outer frame's register* — the key came out as some unrelated
            // object and the property landed under "[object Object]".
            let symbols = self.nested_function_symbols(&[]);
            let mut func_builder = FunctionBuilder::new(self.builder.module_mut(), &mut func);
            let mut func_lower = JSASTLower::new(&mut func_builder, symbols, std::rc::Rc::clone(&self.bindings), self.source);
            let entry = func_lower.create_block("default_ctor");
            func_lower.builder.set_entry(entry);
            func_lower.builder.switch_to_block(entry);
            if has_heritage {
                let parent = func_lower.lower_super_ctor();
                let argv = func_lower.builder.make_rest(0);
                func_lower
                    .builder
                    .call_super(parent, Value::Primitive(Primitive::Undefined), argv);
                // A derived default constructor is `constructor(...args) {
                // super(...args); }`, so the fields land after the implicit
                // super call — before it, `this` is still uninitialized.
                func_lower.emit_instance_field_inits(&instance_fields);
            } else {
                // Base class: no `super()`, so the fields go first.
                func_lower.emit_instance_field_inits(&instance_fields);
            }
            func_lower.builder.return_(None);
            func_lower
                .builder
                .seal_block(func_lower.builder.current_block());
            self.builder.module_mut().define_function(func_id, func);
            Value::FuncRef(func_id)
        });

        // 5. Wrap the constructor in a FunctionObject and run MakeConstructor.
        //    `prototype` (and the `constructor` back-reference it installs on
        //    the prototype) exist *before* the body members, which is why a
        //    computed `['constructor']` member can overwrite the back-reference
        //    and why `prototype` comes first in property order.
        let func_obj = self.builder.make_func_obj(constructor_id);
        // The class value exists now, so its own name has left the dead zone;
        // the scope that held it ends with the definition. The name is written
        // *before* the members are installed: a method that captures it (by
        // cell, or by value for a block-scoped class) has to see the class, not
        // the pre-definition placeholder.
        if has_own_name {
            self.symbols.mark_initialized(&class_name);
            // An initialization: the cell starts uninitialized, and a plain
            // `StoreEnv` would hit the dead-zone check.
            self.init_binding(&class_name, func_obj);
            if name_own_scope {
                self.symbols.leave_scope();
            }
        }
        // ES 14.6.14 MakeConstructor(F, false, proto): class 的 `prototype`
        // 是 `{W: false, E: false, C: false}`；普通函数才是 writable。
        let proto_desc = self.data_descriptor(proto, false, false, false);
        self.define_property_named(func_obj, "prototype", proto_desc);
        let ctor_desc = self.data_descriptor(func_obj, true, false, true);
        self.define_property_named(proto, "constructor", ctor_desc);

        // Marks a class constructor: calling one without `new` is a TypeError.
        let flag_desc = self.data_descriptor(
            Value::Primitive(Primitive::Boolean(true)),
            false,
            false,
            false,
        );
        self.define_property_named(func_obj, crate::builtins::CLASS_CTOR_FLAG, flag_desc);

        // 5b. Inheritance wiring. The parent constructor is published as
        //     `__super__` on the child constructor: methods are compiled as
        //     separate functions and cannot reference the enclosing frame's
        //     registers, so `super(...)` resolves the parent at run time from
        //     `Object.getPrototypeOf(this).constructor.__super__`.
        if let Some(parent) = super_ctor {
            let super_desc = self.data_descriptor(parent, true, false, true);
            self.define_property_named(func_obj, "__super__", super_desc);
            // Static inheritance: `Object.setPrototypeOf(child, parent)`.
            let object_fn = self.builder.load_external_variable(self.binding_id("Object"));
            self.builder
                .call_property(object_fn, "setPrototypeOf", vec![func_obj, parent]);
        }

        // 5c. `[[HomeObject]]` wiring for `super.prop` / `super.m()`:
        //     instance members look on `getPrototypeOf(C.prototype)`, static
        //     members on `getPrototypeOf(C)`. Both are fixed here, at class
        //     definition time.
        let instance_super_proto = self.get_prototype_of(proto);
        let static_super_proto = self.get_prototype_of(func_obj);
        let func_obj = self.attach_super_proto(func_obj, instance_super_proto.clone());

        // 6. Install the body members in source order: prototype members on the
        //    prototype object, static members on the constructor itself.
        for member in &members {
            match member {
                Member::Constructor(_) => {}
                Member::Method { key, func, def_span } => {
                    let name = static_member_name(key, None);
                    let captured = self.free_idents_of_function(&func.params, func.body.as_ref().unwrap());
                    let func_val = self.lower_function_inner(
                        name,
                        &func.params,
                        func.body.as_ref().unwrap(),
                        None,
                        false,
                        &captured,
                        false,
                        &[],
                        func.generator,
                func.r#async,
                false,
                None,
            );
                self.set_function_source(&func_val, *def_span);
                    self.emit_closure_vars(&captured);
                    let func_val = self.builder.make_func_obj(func_val);
                    let func_val = self.attach_super_proto(func_val, instance_super_proto.clone());
                    self.rename_member_function(func_val.clone(), key, None);
                    let desc = self.method_descriptor(func_val);
                    self.define_member(proto, key, desc);
                }
                Member::StaticMethod { key, func, def_span } => {
                    let name = static_member_name(key, None);
                    let captured = self.free_idents_of_function(&func.params, func.body.as_ref().unwrap());
                    let func_val = self.lower_function_inner(
                        name,
                        &func.params,
                        func.body.as_ref().unwrap(),
                        None,
                        false,
                        &captured,
                        false,
                        &[],
                        func.generator,
                func.r#async,
                false,
                None,
            );
                self.set_function_source(&func_val, *def_span);
                    self.emit_closure_vars(&captured);
                    let func_val = self.builder.make_func_obj(func_val);
                    let func_val = self.attach_super_proto(func_val, static_super_proto.clone());
                    self.rename_member_function(func_val.clone(), key, None);
                    let desc = self.method_descriptor(func_val);
                    self.define_member(func_obj, key, desc);
                }
                Member::Accessor { key, is_get, func, def_span } => {
                    let name = static_member_name(key, Some(*is_get));
                    let captured = self.free_idents_of_function(&func.params, func.body.as_ref().unwrap());
                    let func_val = self.lower_function_inner(
                        name,
                        &func.params,
                        func.body.as_ref().unwrap(),
                        None,
                        false,
                        &captured,
                        false,
                        &[],
                        func.generator,
                func.r#async,
                false,
                None,
            );
                self.set_function_source(&func_val, *def_span);
                    self.emit_closure_vars(&captured);
                    let func_val = self.builder.make_func_obj(func_val);
                    let func_val = self.attach_super_proto(func_val, instance_super_proto.clone());
                    self.rename_member_function(func_val.clone(), key, Some(*is_get));
                    let (getter, setter) = if *is_get {
                        (Some(func_val), None)
                    } else {
                        (None, Some(func_val))
                    };
                    let desc = self.accessor_descriptor(getter, setter, false);
                    self.define_member(proto, key, desc);
                }
                Member::StaticAccessor { key, is_get, func, def_span } => {
                    let name = static_member_name(key, Some(*is_get));
                    let captured = self.free_idents_of_function(&func.params, func.body.as_ref().unwrap());
                    let func_val = self.lower_function_inner(
                        name,
                        &func.params,
                        func.body.as_ref().unwrap(),
                        None,
                        false,
                        &captured,
                        false,
                        &[],
                        func.generator,
                func.r#async,
                false,
                None,
            );
                self.set_function_source(&func_val, *def_span);
                    self.emit_closure_vars(&captured);
                    let func_val = self.builder.make_func_obj(func_val);
                    let func_val = self.attach_super_proto(func_val, static_super_proto.clone());
                    self.rename_member_function(func_val.clone(), key, Some(*is_get));
                    let (getter, setter) = if *is_get {
                        (Some(func_val), None)
                    } else {
                        (None, Some(func_val))
                    };
                    let desc = self.accessor_descriptor(getter, setter, false);
                    self.define_member(func_obj, key, desc);
                }
                // Static fields are ordinary data properties, evaluated once.
                Member::StaticField { key, field } => {
                    let value = match &field.value {
                        Some(init) => self.lower_expression(init),
                        None => Value::Primitive(Primitive::Undefined),
                    };
                    self.set_member(func_obj, key, value);
                }
            }
        }

        func_obj
    }

    /// `[[Value]]` descriptor with explicit attributes.
    fn data_descriptor(
        &mut self,
        value: Value,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> Value {
        let desc = self.builder.make_object();
        self.builder.set_property(desc, "value", value);
        self.builder.set_property(
            desc,
            "writable",
            Value::Primitive(Primitive::Boolean(writable)),
        );
        self.builder.set_property(
            desc,
            "enumerable",
            Value::Primitive(Primitive::Boolean(enumerable)),
        );
        self.builder.set_property(
            desc,
            "configurable",
            Value::Primitive(Primitive::Boolean(configurable)),
        );
        desc
    }

    /// `Object.defineProperty(target, name, desc)` for a static name.
    fn define_property_named(&mut self, target: Value, name: &str, desc: Value) {
        let key = MemberKey::Static(name.to_string());
        self.define_member(target, &key, desc);
    }

    /// Record the prototype of a member's `[[HomeObject]]` on its function.
    ///
    /// `super.x` looks the property up on `getPrototypeOf(homeObject)`, and the
    /// home object is fixed when the class (or object literal) is defined. The
    /// value travels on the function object so that `super` stays correct at any
    /// inheritance depth — and so arrow functions can inherit it at creation
    /// time instead of re-deriving it from the receiver.
    fn attach_super_proto(&mut self, func_val: Value, super_proto: Value) -> Value {
        let boxed = match func_val {
            Value::FuncRef(_) => self.builder.make_func_obj(func_val),
            other => other,
        };
        let desc = self.data_descriptor(super_proto, true, false, true);
        self.define_property_named(boxed, "__superProto__", desc);
        boxed
    }

    /// `Object.getPrototypeOf(value)` as an IR value.
    fn get_prototype_of(&mut self, value: Value) -> Value {
        let object_fn = self.builder.load_external_variable(self.binding_id("Object"));
        self.builder
            .call_property(object_fn, "getPrototypeOf", vec![value])
    }

    fn lower_variable_declaration(&mut self, decl: &VariableDeclaration<'_>) {
        // `var` is function-scoped: its names must reach the enclosing function's
        // scope even when the declaration sits inside a block, and they are
        // *hoisted* (see `hoist_var_bindings`), so this statement only assigns.
        let is_var = decl.kind == VariableDeclarationKind::Var;
        let previous = self.var_binding;
        self.var_binding = is_var;
        for declarator in &decl.declarations {
            let name = self.binding_pattern_name(&declarator.id);
            // A block-scoped binding captured by a closure gets its cell at
            // the declaration — not the function prologue — so each loop
            // iteration gets a fresh one (P2 §2.5).
            if self.block_cells.contains(&name) {
                let id = self.binding_id(&name);
                self.builder.make_cell(id);
            }

            // ES `NamedEvaluation`: `var f = function () {}` names the function
            // `f` — for a *simple* binding only, and only for the anonymous forms.
            let hint = self.name_hint(pattern_hint_name(&declarator.id));
            let value = match &declarator.init {
                Some(init) => Some(self.lower_expression_named(init, hint)),
                None => None,
            };

            if let BindingPattern::BindingIdentifier(_) = &declarator.id {
                // A hoisted `var` already owns a slot: assign into it instead of
                // allocating a second value for the same name. Two independent
                // definitions of one variable is exactly what made the read after
                // a block resolve through a phi that the branch never fed —
                // `{ var a = 1; } a` returned `undefined`.
                let hoisted = if is_var {
                    self.symbols.lookup_at(self.var_scope, &name).copied()
                } else {
                    // Only a binding of *this* block: reusing the outer one would
                    // turn a shadowing declaration into a write to the outer
                    // variable (and leave the block-local name unbound).
                    self.symbols.lookup_at(self.current_scope(), &name).copied()
                };
                let dst = match hoisted {
                    Some(var) => var.slot,
                    None => self.builder.alloc(),
                };
                // A captured local: the write goes to the cell, never to the
                // placeholder register.
                let cell_backed = self.is_env_backed(&name);
                if let Some(value) = value {
                    if cell_backed {
                        // A `let`/`const` declaration *ends* the dead zone; a
                        // `var` assignment is an ordinary write.
                        if is_var {
                            self.store_binding(&name, value);
                        } else {
                            self.init_binding(&name, value);
                        }
                    } else {
                        self.builder.assign(dst, value);
                    }
                    if is_var && self.at_script_var_scope() {
                        // `var x = value` 的初始化仍是赋值；但 hoisted 声明已由
                        // `DeclareGlobalVar` 建好，这里不会覆盖只读全局。
                        self.define_global(&name, value);
                    } else if !is_var && self.at_script_scope() {
                        self.define_global(&name, value);
                    }
                } else if is_var && self.at_script_var_scope() {
                    // `var x;` 的声明已由 hoist 指令完成，不必再写一次 undefined。
                } else if !is_var && self.at_script_scope() {
                    self.define_global(&name, Value::Primitive(Primitive::Undefined));
                } else if cell_backed && !is_var {
                    // `let x;` with no initializer still ends the dead zone.
                    self.init_binding(&name, Value::Primitive(Primitive::Undefined));
                }
                // else: dst stays as default (undefined)
                match hoisted {
                    Some(_) => self.symbols.mark_initialized(&name),
                    None => self.insert_binding(&name, Variable::new(dst)),
                }
            } else if let Some(value) = value {
                // Destructuring declaration: `[a, b] = value` / `{x} = value`.
                self.bind_pattern(&declarator.id, value, true);
            } else {
                log::warn!("destructuring declaration without initializer");
            }
            // `const` (and `class`) bind their leaves just like `let`, but the
            // binding is immutable: every later write is a TypeError. The flag
            // is set here because a destructuring declaration creates its
            // `Variable`s inside `bind_pattern`, which knows nothing about the
            // declaration kind (`const [a] = [1]; a = 2` → TypeError).
            if decl.kind == VariableDeclarationKind::Const {
                let mut names = Vec::new();
                collect_binding_names(&declarator.id, &mut names);
                self.mark_bindings_immutable(&names);
            }
        }
        self.var_binding = previous;
    }

    /// Bind every `let`/`const` declared directly in `stmts` as an
    /// *uninitialized* binding of the **current** scope.
    ///
    /// This is what makes the temporal dead zone observable: the name resolves
    /// (so an outer or global binding of the same name is shadowed) but reading or
    /// writing it before its declaration is evaluated raises a `ReferenceError`
    /// instead of quietly yielding `undefined`.
    fn hoist_lexical_bindings(&mut self, stmts: &[Statement<'_>], declare_in_script_record: bool) {
        let mut names = Vec::new();
        collect_lexical_names(stmts, &mut names);
        for (name, is_const) in names {
            // The *current* scope only: a block-level `let` must shadow an outer
            // binding of the same name, so the outer one must not count as "this
            // name is already declared here".
            if self.symbols.lookup_at(self.current_scope(), &name).is_none() {
                let dst = self.builder.alloc();
                // A captured `let` lives in its cell (created by the prologue's
                // `MakeCell`), so the placeholder register is never written —
                // reading it would only ever produce `undefined` anyway.
                if !self.is_env_backed(&name) {
                    self.builder
                        .assign(dst, Value::Primitive(Primitive::Undefined));
                }
                let binding = if is_const {
                    Variable::uninitialized_const(dst)
                } else {
                    Variable::uninitialized(dst)
                };
                self.symbols.insert(name.clone(), binding);
            }
            // The script's own lexical bindings go into the script's declarative
            // record, which is what nested functions read: it is the *only* way
            // they can see these names (`define_global` publishes them there, not
            // onto the global object), and an entry created here is the temporal
            // dead zone for any function called before the declaration runs.
            if declare_in_script_record {
                let id = self.binding_id(&name);
                self.builder.declare_lexical(id);
                self.script_lexical.insert(name.clone());
            }
        }
    }

    /// Binding id for `name` (P2 §2.4). All environment instructions carry this
    /// integer directly; the name survives only in `Module::bindings` for the
    /// global-object path and diagnostics.
    fn binding_id(&self, name: &str) -> u32 {
        self.bindings.borrow_mut().intern(name).index() as u32
    }

    /// Cell id for a binding: normally its bare-name id, but a block binding
    /// shadowing a script-level name uses the private id assigned at its
    /// declaration (B5). All cell operations must go through this.

    /// A plain string constant (regex source/flags, function names, …). Not a
    /// binding: environment instructions use [`Self::binding_id`] instead.
    fn make_name_constant(&mut self, name: &str) -> Value {
        self.builder.make_constant(crate::bytecode::Constant::String(
            std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(name)),
        ))
    }

    /// Declare every `var` of `stmts` — *recursively, but never inside a nested
    /// function* — as an `undefined` binding of the current function scope.
    ///
    /// ES `VarDeclaredNames`/`VarScopedDeclarations`: a `var` exists from the
    /// moment its function starts, so `typeof x` before `var x = 1` is
    /// `"undefined"` rather than a `ReferenceError`, and a declaration nested in
    /// a block is visible after that block.
    fn hoist_var_bindings(&mut self, stmts: &[Statement<'_>]) {
        let mut names = Vec::new();
        collect_var_names(stmts, &mut names);

        for name in names {
            if self.symbols.lookup(&name).is_none() {
                let dst = self.builder.alloc();
                if self.is_captured_local(&name) {
                    // A captured `var` is *hoisted*: its cell exists from frame
                    // entry and starts holding `undefined`. That first write
                    // initializes the cell, so it goes through `InitLexical`
                    // (a plain `StoreEnv` would hit the dead-zone check).
                    let id = self.binding_id(&name);
                    self.builder
                        .init_lexical_name(id, Value::Primitive(Primitive::Undefined));
                } else {
                    self.builder
                        .assign(dst, Value::Primitive(Primitive::Undefined));
                }
                self.insert_binding(&name, Variable::new(dst));
                if self.at_script_var_scope() {
                    // 声明与赋值分开：提升的 `var` 用专门的指令创建全局属性，
                    //不再伪装成一次 `StoreEnv undefined`（P2 §2.6）。
                    let id = self.binding_id(&name);
                    self.builder.declare_global_var(id);
                    self.global_names.insert(name.clone());
                }
            }
        }
    }

    /// The symbol table a nested function starts from.
    ///
    /// Bindings that live in the *environment* are removed so the name falls
    /// through to `LoadEnv`: the register that carries them belongs to the outer
    /// frame, and reading it here would read a foreign value (or, after SSA
    /// renaming, an arbitrary one). That covers captured names, script-scope
    /// `var`s (the global object), and script-scope `let`/`const`/`class`
    /// (the script's declarative record — whose pre-bound register is an
    /// `uninitialized` marker that must never leak into a method, or every class
    /// method reading its own class name would look like a dead-zone read).
    fn nested_function_symbols(&self, captured_names: &[String]) -> SymbolTable<Variable> {
        let mut symbols = self.symbols.clone();
        for name in captured_names {
            symbols.remove(name);
        }
        for name in &self.global_names {
            symbols.remove(name);
        }
        for name in &self.script_lexical {
            symbols.remove(name);
        }
        symbols
    }

    /// Install the class's instance fields on `this`, in source order.
    ///
    /// Called from the constructor (base classes: before the body; derived
    /// classes: right after `super()`), and — for a class without an explicit
    /// constructor — from the default one that `lower_class` builds. That last
    /// call is what used to be missing entirely: `class K { f = 1 }` never ran
    /// any field code, so `new K().f` was `undefined`.
    fn emit_instance_field_inits(&mut self, fields: &[&PropertyDefinition<'_>]) {
        for field in fields {
            let this = self.builder.load_this();
            // Static and computed keys both go through `lower_member_key`: a
            // computed key is a runtime value (`class K { [k] = 1 }` used to be
            // filed under the *source text* of the key, so `k.kk` was undefined
            // while `k.key` was 1).
            let key = self.lower_member_key(&field.key, field.computed);
            // ES `NamedEvaluation`: `f = function () {}` names the function after
            // the field, exactly like an object literal property.
            let hint = match &key {
                MemberKey::Static(name) => self.name_hint(Some(name.clone())),
                MemberKey::Dynamic(value) => Some(value.clone()),
            };
            let value = match &field.value {
                Some(init) => self.lower_expression_named(init, hint),
                None => Value::Primitive(Primitive::Undefined),
            };
            self.set_member(this, &key, value);
        }
    }

    fn lower_return(&mut self, ret: &ReturnStatement<'_>) {
        let value = ret
            .argument
            .as_ref()
            .map(|expr| self.lower_expression(expr));
        // A `return` out of a for-of body is an abrupt completion: close every
        // live protocol iterator innermost first (ES 15.5.5.9). `over_abrupt`
        // keeps a fresh exception from `return()` from replacing the return.
        let live: Vec<Value> = self
            .active_iterators
            .iter()
            .rev()
            .map(|(iter, _)| *iter)
            .collect();
        for iter in live {
            self.builder.iterator_close_abrupt(iter);
        }
        self.builder.return_(value);
    }

    fn lower_if(&mut self, if_stmt: &IfStatement<'_>) {
        let merge_blk = self.create_block("if_merge");
        let then_blk = self.create_block("if_then");

        let cond = self.lower_expression(&if_stmt.test);
        let else_blk = if if_stmt.alternate.is_some() {
            self.create_block("if_else")
        } else {
            merge_blk
        };

        self.builder.br_if(cond, then_blk, else_blk);

        // Then branch
        self.builder.switch_to_block(then_blk);
        self.lower_statement(&if_stmt.consequent);
        if !self.current_block_is_terminated() {
            self.builder.jump(merge_blk);
        }

        // Else branch
        if let Some(alt) = &if_stmt.alternate {
            self.builder.switch_to_block(else_blk);
            self.lower_statement(alt);
            if !self.current_block_is_terminated() {
                self.builder.jump(merge_blk);
            }
        }

        self.builder.switch_to_block(merge_blk);
    }

    fn lower_while(&mut self, while_stmt: &WhileStatement<'_>) {
        let cond_blk = self.create_block("while_cond");
        let body_blk = self.create_block("while_body");
        let after_blk = self.create_block("while_after");

        self.enter_loop_context(after_blk, cond_blk);

        self.builder.jump(cond_blk);
        self.builder.switch_to_block(cond_blk);

        let cond = self.lower_expression(&while_stmt.test);
        self.builder.br_if(cond, body_blk, after_blk);

        self.builder.switch_to_block(body_blk);
        self.lower_statement(&while_stmt.body);
        if !self.current_block_is_terminated() {
            self.builder.jump(cond_blk);
        }

        self.leave_loop_context();
        self.builder.switch_to_block(after_blk);
    }

    /// `for (lhs of rhs) body` — iterate `rhs` via the iterator protocol.
    ///
    /// CFG (see docs/archive/m1-syntax-plan.md §3.2):
    /// ```text
    /// iter_blk: it = MakeIterator(rhs)          ← rhs evaluated once
    /// cond:     (item, has_next) = IterateNext(it)
    /// body:     bind lhs = item; body; → cond   ← continue target
    /// close:    IteratorClose(it) → after       ← break target
    /// ```
    /// `yield* expr` (ES 14.4.14) desugared to `next()` + `yield`.
    ///
    /// ```text
    /// iter = GetIterator(expr); sent = undefined
    /// cond: r = iter.next(sent)
    ///       if (r.done) → done
    /// body: sent = yield r (the whole result object) → cond
    /// done: result = r.value → after
    /// ```
    ///
    /// The desugaring is what makes the sent value reach the delegate: it is
    /// the value of the `yield` inside the loop, so `next(v)` supplies exactly
    /// the argument the inner iterator's `next` should see. The result object
    /// itself is reported unchanged (`? Yield(innerResult)`), so a delegate
    /// may omit `done` and a `value` getter must not run while still delegating.
    fn lower_yield_delegate(&mut self, expr: &Expression<'_>) -> Value {
        let src = self.lower_expression(expr);
        let iter = self.builder.make_iterator(src);
        // The iterator is pending until the delegation finishes: a `return()`
        // or `throw()` on the generator has to close it.
        self.builder.delegate_open(iter);

        // `sent` feeds the next delegate `next`; `result` is the completed
        // `yield*` value. An abrupt `return`/`throw` result with `done:true`
        // writes `result` and resumes at `after_blk`.
        let sent = self.builder.alloc();
        self.builder
            .assign(sent, Value::Primitive(Primitive::Undefined));
        let result = self.builder.alloc();
        self.builder
            .assign(result, Value::Primitive(Primitive::Undefined));

        let cond_blk = self.create_block("delegate_cond");
        let body_blk = self.create_block("delegate_body");
        let done_blk = self.create_block("delegate_done");
        let after_blk = self.create_block("delegate_after");

        self.builder.jump(cond_blk);
        self.builder.switch_to_block(cond_blk);
        // The `MakeIter` wrapper's `next()` reports a normalized `{value,done}`;
        // `yield*` needs the raw result object, so it goes through the
        // delegation-specific primitive instead (ES 14.4.14 `IteratorNext`).
        let step = self.builder.delegate_next(iter, sent);
        let is_done = self.builder.get_property(step, "done");
        self.builder.br_if(is_done, done_blk, body_blk);

        self.builder.switch_to_block(body_blk);
        self.builder.yield_delegate(
            step,
            Value::Block(after_blk),
            result,
            sent,
        );
        self.builder.jump(cond_blk);

        self.builder.switch_to_block(done_blk);
        // ES 14.4.14 step 5.a.iii.1: normal exhaustion returns
        // `IteratorValue(innerResult)` without calling IteratorClose.
        let returned = self.builder.get_property(step, "value");
        self.builder.assign(result, returned);
        self.builder.delegate_close(iter);
        self.builder.jump(after_blk);

        self.builder.switch_to_block(after_blk);
        result
    }

    fn lower_for_of(&mut self, for_of: &ForOfStatement<'_>) {
        // `for await` 由 semantic 分析在编译期拒绝（ES2018+ 范围外）；这里
        // 不再有"当作 for-of 执行"的静默降级路径（P2 §2.3）。
        debug_assert!(!for_of.r#await, "for-await must be rejected in semantic");

        self.enter_for_head_scope(&for_of.left);
        let src = self.lower_expression(&for_of.right);
        let it = self.builder.make_iterator(src);

        let cond_blk = self.create_block("forof_cond");
        let body_blk = self.create_block("forof_body");
        let close_blk = self.create_block("forof_close");
        let after_blk = self.create_block("forof_after");

        // break must pass through IteratorClose; continue goes to cond.
        self.enter_loop_context(close_blk, cond_blk);
        self.active_iterators.push((it, self.seh_depth));

        self.builder.jump(cond_blk);
        self.builder.switch_to_block(cond_blk);
        let (item, has_next) = self.builder.iterate_next(it);
        // ES 15.5.5.9: 正常耗尽（`done`）不调用 IteratorClose；只有 break /
        // return / throw 这类 abrupt 完成才需要。之前把 done 也接到 close_blk，
        // 导致 `continue` 到自然结束的循环多关一次（iter.js: cont 1 vs Node 0）。
        self.builder.br_if(has_next, body_blk, after_blk);

        self.builder.switch_to_block(body_blk);
        self.bind_for_of_left(&for_of.left, item);
        self.lower_statement(&for_of.body);
        if !self.current_block_is_terminated() {
            self.emit_for_head_cell_retire(&for_of.left);
            self.builder.jump(cond_blk);
        }

        self.active_iterators.pop();
        self.leave_loop_context();
        self.builder.switch_to_block(close_blk);
        self.builder.iterator_close(it);
        self.builder.jump(after_blk);
        self.builder.switch_to_block(after_blk);
        self.scope_depth -= 1;
        self.symbols.leave_scope();
    }

    /// `for (lhs in rhs) body` — desugared to for-of over `Object.keys(rhs)`.
    fn lower_for_in(&mut self, for_in: &ForInStatement<'_>) {
        self.enter_for_head_scope(&for_in.left);
        let obj = self.lower_expression(&for_in.right);
        let object_fn = self.builder.load_external_variable(self.binding_id("Object"));
        let keys = self
            .builder
            .call_property(object_fn, "__forInKeys__", vec![obj]);

        // Reuse the for-of CFG with the key array as the source.
        let it = self.builder.make_iterator(keys);

        let cond_blk = self.create_block("forin_cond");
        let body_blk = self.create_block("forin_body");
        let close_blk = self.create_block("forin_close");
        let after_blk = self.create_block("forin_after");

        self.enter_loop_context(close_blk, cond_blk);

        self.builder.jump(cond_blk);
        self.builder.switch_to_block(cond_blk);
        let (item, has_next) = self.builder.iterate_next(it);
        self.builder.br_if(has_next, body_blk, close_blk);

        self.builder.switch_to_block(body_blk);
        // The head's bindings are scoped to the loop (see `lower_for`).
        self.symbols.enter_scope();
        self.scope_depth += 1;
        self.bind_for_of_left(&for_in.left, item);
        self.lower_statement(&for_in.body);
        if !self.current_block_is_terminated() {
            self.emit_for_head_cell_retire(&for_in.left);
            self.builder.jump(cond_blk);
        }

        self.leave_loop_context();
        self.builder.switch_to_block(close_blk);
        self.builder.iterator_close(it);
        self.builder.jump(after_blk);
        self.builder.switch_to_block(after_blk);
        self.scope_depth -= 1;
        self.symbols.leave_scope();
    }

    /// 为 for-in / for-of 的词法头绑定建立 TDZ 环境：在求值 `right` 之前，
    /// `let`/`const` 名字必须已经存在但未初始化（`for (let x of [x])` 抛
    /// ReferenceError），`var` 头没有这个环境。
    fn enter_for_head_scope(&mut self, left: &ForStatementLeft<'_>) {
        self.symbols.enter_scope();
        self.scope_depth += 1;
        let ForStatementLeft::VariableDeclaration(decl) = left else {
            return;
        };
        if decl.kind == VariableDeclarationKind::Var {
            return;
        }
        let mut names = Vec::new();
        for declarator in &decl.declarations {
            collect_binding_names(&declarator.id, &mut names);
        }
        let is_const = decl.kind == VariableDeclarationKind::Const;
        for name in names {
            if self.symbols.lookup_at(self.current_scope(), &name).is_some() {
                continue;
            }
            let dst = self.builder.alloc();
            self.builder
                .assign(dst.clone(), Value::Primitive(Primitive::Undefined));
            let binding = if is_const {
                Variable::uninitialized_const(dst)
            } else {
                Variable::uninitialized(dst)
            };
            self.symbols.insert(name, binding);
        }
    }

    /// Bind the `left` of a for-of/for-in head to `item`.
    fn bind_for_of_left(&mut self, left: &ForStatementLeft<'_>, item: Value) {
        match left {
            ForStatementLeft::VariableDeclaration(decl) => {
                for declarator in &decl.declarations {
                    // A destructuring head (`for (const [x] of …)`) binds every
                    // leaf through the ordinary pattern machinery. Routing it
                    // through `binding_pattern_name` instead inserted the
                    // placeholder `"<destructured>"` as a symbol name and left
                    // the real bindings undeclared — every leaf read was a
                    // ReferenceError. The simple identifier keeps its direct
                    // slot so the hot path is unchanged.
                    // A `var` head binding outlives the head's own scope (which
                    // `lower_for_of` opens around the loop), so it goes through
                    // the same `var`-scope path as a `var` declaration.
                    let is_var = decl.kind == VariableDeclarationKind::Var;
                    let is_const = decl.kind == VariableDeclarationKind::Const;
                    let previous = self.var_binding;
                    self.var_binding = is_var;
                    if let BindingPattern::BindingIdentifier(id) = &declarator.id {
                        let dst = self.builder.alloc();
                        if self.block_cells.contains(id.name.as_str()) {
                            // Fresh cell per iteration; closures capture the
                            // cell, so the loop gets one binding per turn.
                            let id = self.binding_id(id.name.as_str());
                            self.builder.make_cell(id);
                            self.builder.init_lexical(id, item.clone());
                        } else {
                            self.builder.assign(dst, item.clone());
                        }
                        // `for (const x of …)`: `x` 在每次迭代开始时初始化，
                        // 但**不可写** —— 循环体里的 `x = …` 是 TypeError
                        // （`for-of/dstr/*-put-const`、`head-const-bound-names-*`）。
                        let binding = if is_const {
                            Variable::new(dst).immutable()
                        } else {
                            Variable::new(dst)
                        };
                        self.insert_binding(id.name.as_str(), binding);
                        if is_var && self.publishes_as_global() {
                            self.define_global(id.name.as_str(), item.clone());
                        }
                    } else {
                        self.bind_pattern(&declarator.id, item.clone(), true);
                        if is_const {
                            let mut names = Vec::new();
                            collect_binding_names(&declarator.id, &mut names);
                            self.mark_bindings_immutable(&names);
                        }
                    }
                    self.var_binding = previous;
                }
            }
            ForStatementLeft::AssignmentTargetIdentifier(ident) => {
                match self.symbols.lookup(ident.name.as_str()) {
                    // `for (x of …)` 写的是一个**已有绑定**：常量目标照样抛。
                    Some(var) if !var.initialized => {
                        self.throw_tdz(ident.name.as_str());
                    }
                    Some(var) if !var.mutable => {
                        self.throw_const_assignment(ident.name.as_str());
                    }
                    Some(var) => {
                        self.builder.assign(var.slot, item);
                        self.sync_global(ident.name.as_str(), item);
                    }
                    None => {
                        self.store_global_name(ident.name.as_str(), item);
                    }
                }
            }
            ForStatementLeft::ComputedMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                let index = self.lower_expression(&member.expression);
                self.builder.index_set(object, index, item);
            }
            ForStatementLeft::StaticMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                self.builder
                    .set_property(object, member.property.name.as_str(), item);
            }
            // A *pattern* head (`for ([a, b] of …)`, the `AssignmentPattern`
            // goal) is an assignment, not a binding: it writes to targets that
            // already exist, with the ordinary destructuring rules (defaults,
            // rest, holes) and no declaration. These two arms used to fall into
            // the catch-all and merely log — the loop body then ran with every
            // target still `undefined`, which is what made the whole
            // `language/*/{for-of,dstr}` assignment family fail.
            ForStatementLeft::ArrayAssignmentTarget(target) => {
                self.bind_array_assignment_target(target, item);
            }
            ForStatementLeft::ObjectAssignmentTarget(target) => {
                self.bind_object_assignment_target(target, item);
            }
            _ => {
                log::warn!("unimplemented for-of/for-in assignment target");
            }
        }
    }

    /// `do { body } while (test);` — the body always runs at least once.
    fn lower_do_while(&mut self, do_while: &DoWhileStatement<'_>) {
        let body_blk = self.create_block("dowhile_body");
        let cond_blk = self.create_block("dowhile_cond");
        let after_blk = self.create_block("dowhile_after");

        self.enter_loop_context(after_blk, cond_blk);

        self.builder.jump(body_blk);
        self.builder.switch_to_block(body_blk);
        self.lower_statement(&do_while.body);
        if !self.current_block_is_terminated() {
            self.builder.jump(cond_blk);
        }

        self.builder.switch_to_block(cond_blk);
        let cond = self.lower_expression(&do_while.test);
        self.builder.br_if(cond, body_blk, after_blk);

        self.leave_loop_context();
        self.builder.switch_to_block(after_blk);
    }

    /// `switch (disc) { case a: …; default: …; }`
    ///
    /// Case tests are evaluated in source order using strict equality; clause
    /// bodies fall through to the next clause unless terminated. `break` exits
    /// the switch, `continue` propagates to the enclosing loop.
    fn lower_switch(&mut self, switch: &SwitchStatement<'_>) {
        let disc = self.lower_expression(&switch.discriminant);
        // ES 14.12.11：整个 CaseBlock 共用一个块级词法环境。所有 case 里的
        // `let`/`const`/`class` 从进入 switch 起就在 TDZ，且只在这个环境里。
        self.symbols.enter_scope();
        self.scope_depth += 1;
        for case in &switch.cases {
            self.hoist_lexical_bindings(&case.consequent, false);
        }
        let after_blk = self.create_block("switch_after");

        let n = switch.cases.len();
        let mut test_blks: Vec<Option<BlockId>> = Vec::with_capacity(n);
        let mut body_blks: Vec<BlockId> = Vec::with_capacity(n);
        let mut default_idx: Option<usize> = None;

        for (i, case) in switch.cases.iter().enumerate() {
            if case.test.is_some() {
                test_blks.push(Some(self.create_block(format!("case_test_{i}"))));
            } else {
                test_blks.push(None);
                default_idx = Some(i);
            }
            body_blks.push(self.create_block(format!("case_body_{i}")));
        }

        // `break` leaves the switch; `continue` belongs to the enclosing loop.
        let continue_point = self
            .loop_contexts
            .last()
            .map(|c| c.continue_point)
            .unwrap_or(after_blk);
        self.enter_loop_context(after_blk, continue_point);

        // Entry point of the test chain (or the default clause, or the exit).
        let tests: Vec<(usize, BlockId)> = test_blks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| b.map(|b| (i, b)))
            .collect();

        if let Some((_, first)) = tests.first() {
            self.builder.jump(*first);
        } else if let Some(d) = default_idx {
            self.builder.jump(body_blks[d]);
        } else {
            self.builder.jump(after_blk);
        }

        // Test chain: `disc === test ? body : next-test (or default, or exit)`.
        for (k, (i, test_blk)) in tests.iter().enumerate() {
            self.builder.switch_to_block(*test_blk);
            let case_test = switch.cases[*i].test.as_ref().unwrap();
            let test_val = self.lower_expression(case_test);
            let eq = self.builder.binop(Opcode::StrictEqual, disc, test_val);
            let next = tests
                .get(k + 1)
                .map(|(_, b)| *b)
                .or_else(|| default_idx.map(|d| body_blks[d]))
                .unwrap_or(after_blk);
            self.builder.br_if(eq, body_blks[*i], next);
        }

        // Clause bodies, falling through in source order.
        for i in 0..n {
            self.builder.switch_to_block(body_blks[i]);
            for stmt in &switch.cases[i].consequent {
                self.lower_statement(stmt);
                if self.current_block_is_terminated() {
                    break;
                }
            }
            if !self.current_block_is_terminated() {
                if i + 1 < n {
                    self.builder.jump(body_blks[i + 1]);
                } else {
                    self.builder.jump(after_blk);
                }
            }
        }

        self.leave_loop_context();
        self.builder.switch_to_block(after_blk);
        self.scope_depth -= 1;
        self.symbols.leave_scope();
    }

    fn lower_for(&mut self, for_stmt: &ForStatement<'_>) {
        // ForStatement in oxc: for (init; test; update) body
        //
        // The head's `let`/`const` bindings own a scope that encloses the body
        // but not the loop's exit. A captured head binding gets a fresh cell
        // per iteration (ES `CreatePerIterationEnvironment`): init creates the
        // first cell, the update block copies it into the next, and `after`
        // retires the last one (P2 §2.5).
        self.symbols.enter_scope();
        self.scope_depth += 1;
        if let Some(ForStatementInit::VariableDeclaration(decl)) = &for_stmt.init {
            if decl.kind != VariableDeclarationKind::Var {
                for declarator in &decl.declarations {
                    let mut names = Vec::new();
                    collect_binding_names(&declarator.id, &mut names);
                    for name in names {
                        let dst = self.builder.alloc();
                        self.builder
                            .assign(dst, Value::Primitive(Primitive::Undefined));
                        // `for (const x = …; …)` 的绑定同样不可写。
                        let binding = if decl.kind == VariableDeclarationKind::Const {
                            Variable::uninitialized_const(dst)
                        } else {
                            Variable::uninitialized(dst)
                        };
                        self.symbols.insert(name.clone(), binding);
                    }
                }
            }
        }
        let cond_blk = self.create_block("for_cond");
        let body_blk = self.create_block("for_body");
        let update_blk = self.create_block("for_update");
        let after_blk = self.create_block("for_after");

        self.enter_loop_context(after_blk, update_blk);

        // 收集需要在每轮建 cell 的头绑定（被闭包捕获的 let/const）。
        let mut head_names = Vec::new();
        if let Some(ForStatementInit::VariableDeclaration(decl)) = &for_stmt.init
            && decl.kind != VariableDeclarationKind::Var
        {
            for declarator in &decl.declarations {
                let mut one = Vec::new();
                collect_binding_names(&declarator.id, &mut one);
                head_names.extend(one);
            }
        }
        let head_cells: Vec<String> = head_names
            .into_iter()
            .filter(|name| self.block_cells.contains(name))
            .collect();

        // Init：先为捕获的头绑定建 cell，声明的初始化写入该 cell。
        for name in &head_cells {
            let id = self.binding_id(name);
            self.builder.make_cell(id);
        }
        if let Some(init) = &for_stmt.init {
            match init {
                ForStatementInit::VariableDeclaration(decl) => {
                    self.lower_variable_declaration(decl);
                }
                _ => {
                    if let Some(expr) = init.as_expression() {
                        self.lower_expression(expr);
                    }
                }
            }
        }

        // 第一次 test 之前也要 CreatePerIterationEnvironment：init 里的闭包
        // （`for (let x = 1, f = () => x; …)`）捕获的是 init 环境的 binding，
        // test 里对 x 的写入必须落在**新**环境里（for/scope-body-lex-open）。
        for name in &head_cells {
            let id = self.binding_id(name);
            let current = self.builder.load_env(id);
            self.builder.pop_env_cell(id);
            self.builder.make_cell(id);
            self.builder.init_lexical(id, current);
        }
        self.builder.jump(cond_blk);

        // Condition
        self.builder.switch_to_block(cond_blk);
        if let Some(test) = &for_stmt.test {
            let cond = self.lower_expression(test);
            self.builder.br_if(cond, body_blk, after_blk);
        } else {
            self.builder.jump(body_blk);
        }

        // Body
        self.builder.switch_to_block(body_blk);
        self.lower_statement(&for_stmt.body);
        if !self.current_block_is_terminated() {
            self.builder.jump(update_blk);
        }

        // Update：ES 规范把 increment 放在**新环境**里求值 —— 先把本轮 cell
        // 的值复制进下一轮的新 cell，再在新 cell 上执行 update。这样本轮
        // 闭包捕获的 cell 不会被 increment 改写（snapshot 语义做不到这点）。
        self.builder.switch_to_block(update_blk);
        for name in &head_cells {
            let id = self.binding_id(name);
            let current = self.builder.load_env(id);
            self.builder.pop_env_cell(id);
            self.builder.make_cell(id);
            self.builder.init_lexical(id, current);
        }
        if let Some(update) = &for_stmt.update {
            self.lower_expression(update);
        }
        self.builder.jump(cond_blk);

        self.leave_loop_context();
        self.builder.switch_to_block(after_blk);
        // 最后一轮的 cell（或 break 路径上残留的）在出口回收。
        self.retire_cells(head_cells);
        self.scope_depth -= 1;
        self.symbols.leave_scope();
    }

    /// Retire live cells created for block-scoped bindings captured by a
    /// closure. `PopEnvCell` is a no-op when no closure was created on the
    /// executed path, so emitting it for every lexical name is safe.
    fn emit_block_cell_retire(&mut self, stmts: &[Statement<'_>]) {
        let mut names = Vec::new();
        collect_lexical_names(stmts, &mut names);
        self.retire_cells(names.into_iter().map(|(name, _)| name).collect());
    }

    fn retire_cells(&mut self, mut names: Vec<String>) {
        names.sort();
        names.dedup();
        for name in names {
            let id = self.binding_id(&name);
            self.builder.pop_env_cell(id);
        }
    }

    /// `for (let i …)` 的头部绑定不在 body statements 里，单独回收。
    fn emit_for_head_cell_retire(&mut self, left: &ForStatementLeft<'_>) {
        let ForStatementLeft::VariableDeclaration(decl) = left else {
            return;
        };
        if decl.kind == VariableDeclarationKind::Var {
            return;
        }
        let mut names = Vec::new();
        for declarator in &decl.declarations {
            let mut one = Vec::new();
            collect_binding_names(&declarator.id, &mut one);
            names.extend(one);
        }
        self.retire_cells(names);
    }

    fn lower_block_stmt(&mut self, block: &BlockStatement<'_>) {
        self.symbols.enter_scope();
        self.scope_depth += 1;
        // `let`/`const` of this block are bound (but uninitialized) from the
        // moment the block is entered.
        self.hoist_lexical_bindings(&block.body, false);
        for stmt in &block.body {
            self.lower_statement(stmt);
            if self.current_block_is_terminated() {
                break;
            }
        }
        self.emit_block_cell_retire(&block.body);
        self.scope_depth -= 1;
        self.symbols.leave_scope();
    }

    /// Emit a jump out of a loop, running any intervening `finally` blocks first.
    ///
    /// `DelayedJump` cannot carry block arguments, so it targets a small
    /// trampoline block which then performs an ordinary `Jump`. That way the
    /// SSA builder still inserts (and fills) the phi parameters the real target
    /// block needs — otherwise loop-carried variables would read stale
    /// registers after the finally block ran.
    fn lower_loop_exit(&mut self, target: BlockId, label: &str, ctx_seh_depth: usize) {
        let seh_depth_to_pop = self.seh_depth.saturating_sub(ctx_seh_depth);
        if seh_depth_to_pop > 0 {
            // `DelayedJump` carries no block arguments, so it targets a small
            // trampoline which then performs an ordinary `Jump`. That way the
            // SSA builder inserts (and fills) the phi parameters the real target
            // needs; jumping straight there would leave loop-carried variables
            // holding stale registers.
            let trampoline = self.create_block(format!("{label}_trampoline"));
            // Every `finally` frame being unwound leads here, so register the
            // trampoline on each of them (see `SehFrameInfo::pending_exits`).
            let source = self.builder.current_block();
            let first = self.seh_frames.len().saturating_sub(seh_depth_to_pop);
            for frame in self.seh_frames.iter_mut().skip(first) {
                frame.pending_exits.push(trampoline);
                // 出口在**自己的 finally 体里** ⇒ finally 已在运行，延迟跳转直接
                // 从出口块进 trampoline；否则要等 finally 跑完，源才是 finally 块
                // （无 finally 的 try/catch 则本来就是出口块）。
                let edge_source = if frame.in_finally_body {
                    source
                } else {
                    frame.finally_blk.unwrap_or(source)
                };
                frame.exit_edges.push((edge_source, trampoline));
            }
            self.builder.delayed_jump(trampoline, seh_depth_to_pop);
            self.builder.switch_to_block(trampoline);
            self.builder.jump(target);
        } else {
            self.builder.jump(target);
        }
        self.builder.seal_block(self.builder.current_block());
    }

    fn lower_break(&mut self, label: &Option<LabelIdentifier<'_>>) {
        if let Some(id) = label {
            match self.resolve_label(id.name.as_str()) {
                Some((target, seh_depth)) => self.lower_loop_exit(target, "break", seh_depth),
                // An undefined label is an early SyntaxError; the lowerer has no
                // error channel yet (see the residual note in the plan).
                None => log::warn!("undefined label: {}", id.name),
            }
            return;
        }
        match self.loop_contexts.last() {
            Some(ctx) => {
                let (break_point, seh_depth) = (ctx.break_point, ctx.seh_depth);
                self.lower_loop_exit(break_point, "break", seh_depth);
            }
            None => log::warn!("break outside loop - ignoring"),
        }
    }

    fn lower_continue(&mut self, label: &Option<LabelIdentifier<'_>>) {
        if let Some(id) = label {
            // `continue label` is only legal when the label precedes an iteration
            // statement — which is exactly the case where the label owns a
            // continue target. A labeled *block* has none (the spec makes
            // `continue` to it an early SyntaxError, so such code should never
            // have been compiled).
            let resolved = self
                .labels
                .iter()
                .rev()
                .find(|label| label.name == id.name.as_str())
                .map(|label| (label.continue_point, label.seh_depth));
            match resolved {
                Some((Some(target), seh_depth)) => {
                    self.lower_loop_exit(target, "continue", seh_depth)
                }
                Some((None, _)) => {
                    log::warn!("continue to a non-iteration label: {}", id.name)
                }
                None => log::warn!("undefined label: {}", id.name),
            }
            return;
        }
        match self.loop_contexts.last() {
            Some(ctx) => {
                let (continue_point, seh_depth) = (ctx.continue_point, ctx.seh_depth);
                self.lower_loop_exit(continue_point, "continue", seh_depth);
            }
            None => log::warn!("continue outside loop - ignoring"),
        }
    }

    /// `label:` — bind the name for the statement that follows.
    ///
    /// `break label` / `continue label` need a jump target, and the target only
    /// exists after the body has been lowered, so iteration statements claim the
    /// pending name in `enter_loop_context` (their targets are known there) while
    /// everything else gets a fresh "end of statement" block here.
    fn lower_labeled(&mut self, labeled: &LabeledStatement<'_>) {
        let name = labeled.label.name.to_string();
        if is_iteration_statement(&labeled.body) {
            self.pending_labels.push(name.clone());
            self.lower_statement(&labeled.body);
            // A loop always claims its pending labels; if it somehow did not,
            // drop the name so it cannot leak into a later statement.
            self.pending_labels.retain(|pending| *pending != name);
            return;
        }

        let after_blk = self.create_block("label_after");
        self.labels.push(LabelContext {
            name,
            break_point: after_blk,
            continue_point: None,
            seh_depth: self.seh_depth,
            loop_depth: self.loop_contexts.len(),
        });
        self.lower_statement(&labeled.body);
        if !self.current_block_is_terminated() {
            self.builder.jump(after_blk);
        }
        self.labels.pop();
        self.builder.switch_to_block(after_blk);
    }

    /// The break target and SEH depth of `name`, innermost label first.
    fn resolve_label(&self, name: &str) -> Option<(BlockId, usize)> {
        self.labels
            .iter()
            .rev()
            .find(|label| label.name == name)
            .map(|label| (label.break_point, label.seh_depth))
    }


    fn lower_throw(&mut self, throw: &ThrowStatement<'_>) {
        let val = match &throw.argument {
            Expression::StringLiteral(lit) => {
                self.builder
                    .make_constant(crate::bytecode::Constant::String(std::sync::Arc::new(crate::compiler::source_text::decode_oxc_string(&lit.value, lit.lone_surrogates))))
            }
            Expression::NumericLiteral(lit) => Value::Primitive(Primitive::Float(lit.value)),
            Expression::BooleanLiteral(lit) => Value::Primitive(Primitive::Boolean(lit.value)),
            Expression::NullLiteral(_) => Value::Primitive(Primitive::Null),
            _ => self.lower_expression(&throw.argument),
        };
        // A `throw` closes a for-of iterator iff it escapes that loop body.
        // It escapes unless the innermost try was opened *inside* the loop and
        // has a `catch` to swallow it (`try { throw } catch { continue }` would
        // otherwise kill the iterator before the loop resumes). A `finally`
        // alone does not catch, and a try opened before the loop cannot keep
        // the exception from leaving the loop body.
        let locally_caught = self
            .seh_frames
            .last()
            .is_some_and(|f| f.has_catch && !f.in_finally_body)
            && self
                .active_iterators
                .last()
                .is_some_and(|(_, depth)| self.seh_depth > *depth);
        if !locally_caught {
            let live: Vec<Value> = self
                .active_iterators
                .iter()
                .rev()
                .map(|(iter, _)| *iter)
                .collect();
            for iter in live {
                self.builder.iterator_close_abrupt(iter);
            }
        }
        self.builder.throw_value(val);
        self.builder.seal_block(self.builder.current_block());
    }

    fn lower_try(&mut self, try_stmt: &TryStatement<'_>) -> Option<Value> {
        // Variable that accumulates the result of the try (or catch) block so that
        // the whole try statement can act as an expression and return its final value.
        let result_var = self.builder.alloc();
        self.builder.assign(
            result_var,
            Value::Primitive(crate::bytecode::Primitive::Undefined),
        );

        let try_body = self.create_block("try_body");
        let catch_blk = self.create_block("catch");
        let finally_blk = self.create_block("finally");
        let after_finally = self.create_block("after_finally");

        // Determine catch and finally blocks
        let has_catch = try_stmt.handler.is_some();
        let has_finally = try_stmt.finalizer.is_some();

        // The SEH handler is catch if present, otherwise finally
        let seh_handler = if has_catch { catch_blk } else { finally_blk };
        let seh_finally = if has_finally { Some(finally_blk) } else { None };

        // Increment SEH depth for try body
        self.seh_depth += 1;
        self.seh_frames.push(SehFrameInfo {
            finally_blk: if has_finally { Some(finally_blk) } else { None },
            pending_exits: Vec::new(),
            exit_edges: Vec::new(),
            in_finally_body: false,
            has_catch,
        });

        // `try_body` 既是受保护区域的入口，也是这条区域的身份：它随 `PushSeh` 一起进 IR，
        // 之后 `PopSeh { region: try_body }` 用它认领（结构化配对，取代"扫指令流 + 深度计数"）。
        self.builder.push_seh(seh_handler, seh_finally, try_body);
        self.builder.add_exception_edge(try_body, seh_handler);
        if has_finally {
            self.builder.add_exception_edge(try_body, finally_blk);
            // A `throw` from inside the catch clause also runs this `finally`
            // before propagating outwards — model that as a real CFG edge, or
            // values written in the catch clause look dead to liveness/SSA.
            if has_catch {
                self.builder.add_exception_edge(catch_blk, finally_blk);
            }
        }
        self.builder.jump(try_body);

        // Try body
        self.builder.switch_to_block(try_body);
        if let Some(v) = self.lower_block_like_with_result(&try_stmt.block.body) {
            self.builder.assign(result_var, v);
        }
        if !self.current_block_is_terminated() {
            // Emit into whatever block the body *ended* in. Switching back to
            // `try_body` would append the normal-exit path after the body's
            // terminator (dead code) and leave the real tail block unterminated,
            // so it would silently fall through into the next block.
            self.builder.pop_seh(try_body);
            if has_finally {
                self.builder.jump(finally_blk);
            } else {
                self.builder.jump(after_finally);
            }
        }

        // Catch handler (if present)
        if has_catch {
            self.builder.switch_to_block(catch_blk);
            // Note: SEH record is NOT popped here because catch might throw again
            // and we need the finally block to execute in that case.
            // PopSeh is done in the normal flow before jumping to finally/after.
            let exc_val = self.builder.load_exception();
            if let Some(catch_clause) = &try_stmt.handler {
                self.symbols.enter_scope();
                self.scope_depth += 1;
                // `catch ([a, b])` / `catch ({a})` destructure the thrown
                // value; `catch_clause_param_name` answered the placeholder
                // `"<destructured>"` for those and the leaves were never
                // declared (`catch-ary` / `catch-obj` families).
                if let Some(param) = &catch_clause.param {
                    // B5: 被闭包捕获的 catch 参数要在声明点建 cell（与块内 let
                    // 同一条路径），否则  读到的是外层/全局的名字。
                    let mut names = Vec::new();
                    collect_binding_names(&param.pattern, &mut names);
                    for name in names {
                        if self.block_cells.contains(&name) {
                            let id = self.binding_id(&name);
                            self.builder.make_cell(id);
                        }
                    }
                    self.bind_pattern(&param.pattern, exc_val, false);
                }
                if let Some(v) = self.lower_block_like_with_result(&catch_clause.body.body) {
                    self.builder.assign(result_var, v);
                }
                self.scope_depth -= 1;
                self.symbols.leave_scope();
            }
            if !self.current_block_is_terminated() {
                // Pop SEH before leaving catch normally. 认领的还是同一条区域：
                // catch 也在这条区域的运行时保护之内。
                self.builder.pop_seh(try_body);
                if has_finally {
                    self.builder.jump(finally_blk);
                } else {
                    self.builder.jump(after_finally);
                }
            }
        }

        // Finally handler (if present)
        if has_finally {
            // 运行期：`EndTry`（有 finally 时）**保留** SEH 记录，由 finally 末尾的
            // `ResumeExc` 收尾弹出 —— 记录覆盖 try 体、catch 体**与 finally 体**。
            // lowering 的作用域记账必须说同一件事，否则 finally 体里的
            // break/continue 会少弹一条记录，把它漏在 `seh_stack` 上。
            if let Some(frame) = self.seh_frames.last_mut() {
                frame.in_finally_body = true;
            }
            self.builder.switch_to_block(finally_blk);
            self.lower_block_like(&try_stmt.finalizer.as_ref().unwrap().body);
            if !self.current_block_is_terminated() {
                // After finally, check if there's a pending exception to re-throw
                self.builder.resume_exception(try_body);
                self.builder.jump(after_finally);
            }
        }

        // 区域到此关闭：记账（`seh_depth` / `seh_frames`）覆盖到 finally 之后，
        // 与运行期记录的存活范围一致。出口边在**登记时**就已定好源点
        // （`lower_loop_exit`），这里只补 CFG 边。
        self.seh_depth -= 1;
        if let Some(frame) = self.seh_frames.pop() {
            for (source, target) in frame.exit_edges {
                self.builder
                    .control_flow_graph_mut()
                    .add_edge(source, target);
            }
        }

        self.builder.switch_to_block(after_finally);
        Some(result_var)
    }

    // ──────────────────────── Expression Lowering ────────────────────────

    fn lower_expression(&mut self, expr: &Expression<'_>) -> Value {
        match expr {
            Expression::NumericLiteral(lit) => self.lower_numeric_literal(lit),
            Expression::StringLiteral(lit) => self.lower_string_literal(lit),
            Expression::BooleanLiteral(lit) => self.lower_boolean_literal(lit),
            Expression::NullLiteral(_) => Value::Primitive(Primitive::Null),
            Expression::Identifier(ident) => self.lower_identifier(ident),
            Expression::BinaryExpression(bin) => self.lower_binary(bin),
            Expression::UnaryExpression(unary) => self.lower_unary(unary),
            Expression::UpdateExpression(update) => self.lower_update(update),
            Expression::LogicalExpression(logical) => self.lower_logical(logical),
            Expression::AssignmentExpression(assign) => self.lower_assignment(assign),
            Expression::CallExpression(call) => self.lower_call(call),
            Expression::NewExpression(new) => self.lower_new(new),
            Expression::StaticMemberExpression(_)
            | Expression::ComputedMemberExpression(_)
            | Expression::PrivateFieldExpression(_) => self.lower_member_expr(expr),
            Expression::ConditionalExpression(cond) => self.lower_conditional(cond),
            Expression::ArrayExpression(arr) => self.lower_array(arr),
            Expression::ObjectExpression(obj) => self.lower_object(obj),
            Expression::ArrowFunctionExpression(arrow) => self.lower_arrow_function(arrow),
            Expression::FunctionExpression(func) => self.lower_function_expr(func),
            Expression::SequenceExpression(seq) => self.lower_sequence(seq),
            Expression::TemplateLiteral(tpl) => self.lower_template_literal(tpl),
            Expression::TaggedTemplateExpression(tagged) => self.lower_tagged_template(tagged),
            Expression::RegExpLiteral(lit) => self.lower_regexp_literal(lit),
            Expression::ParenthesizedExpression(paren) => self.lower_expression(&paren.expression),
            Expression::ThisExpression(_) => {
                // If inside an arrow function with captured this, use the captured value
                if let Some(captured_this) = self.arrow_this_var {
                    captured_this
                } else {
                    self.builder.load_this()
                }
            }
            Expression::ClassExpression(class) => self.lower_class(class),
            // `yield` / `yield*` (ES 14.4).
            Expression::YieldExpression(y) if !y.delegate => {
                let src = y
                    .argument
                    .as_ref()
                    .map(|arg| self.lower_expression(arg));
                self.builder.yield_(src)
            }
            Expression::YieldExpression(y) => {
                // `yield*` cannot be a single instruction: the value sent by
                // the next `next(v)` has to reach the delegate's `next`, which
                // is a loop over the iterator result protocol.
                let arg = y
                    .argument
                    .as_ref()
                    .expect("`yield*` always has an argument");
                self.lower_yield_delegate(arg)
            }
            // `await expr` (ES 6.2.3.1 Await). Only meaningful inside an async
            // function; the enclosing call wraps the outcome in a promise (see
            // `Module::asyncs`), so this just suspends on the operand.
            Expression::AwaitExpression(a) => {
                let src = Some(self.lower_expression(&a.argument));
                self.builder.await_(src)
            }
            Expression::MetaProperty(meta) => {
                // `new.target` (ES 14.2.3) reads the current frame's constructor
                // slot: the constructor for a `[[Construct]]` frame, otherwise
                // `undefined`. Inside an arrow it is the value captured when the
                // arrow object was created.
                if meta.meta.name == "new" && meta.property.name == "target" {
                    self.builder.load_new_target()
                } else {
                    // `import.meta` requires a module loader (out of scope).
                    log::warn!(
                        "unsupported meta property: {}.{}",
                        meta.meta.name,
                        meta.property.name
                    );
                    Value::Primitive(Primitive::Undefined)
                }
            }
            _ => {
                log::warn!("unimplemented expression: {:?}", expr);
                Value::Primitive(Primitive::Null)
            }
        }
    }

    fn lower_numeric_literal(&mut self, lit: &NumericLiteral<'_>) -> Value {
        // JS uses f64 for all numbers
        Value::Primitive(Primitive::Float(lit.value))
    }

    fn lower_string_literal(&mut self, lit: &StringLiteral<'_>) -> Value {
        let decoded = crate::compiler::source_text::decode_oxc_string(&lit.value, lit.lone_surrogates);
        self.builder.load_constant(crate::bytecode::Constant::String(std::sync::Arc::new(decoded)))
    }

    fn lower_boolean_literal(&mut self, lit: &BooleanLiteral) -> Value {
        Value::Primitive(Primitive::Boolean(lit.value))
    }

    /// The hint for `x = <anonymous fn>`: only a plain assignment names it, and
    /// only after the identifier target (`x += function () {}` is not a
    /// NamedEvaluation site).
    fn assignment_name_hint(
        &mut self,
        assign: &AssignmentExpression<'_>,
        name: &str,
    ) -> Option<Value> {
        if assign.operator == AssignmentOperator::Assign {
            self.name_hint(Some(name.to_string()))
        } else {
            None
        }
    }

    /// A name hint as a *value* (a loaded constant), ready for the `name`
    /// operand of `SetFunctionName` — that operand is read like any other value,
    /// so a bare `Value::Constant` there would be an immediate at run time.
    fn name_hint(&mut self, name: Option<String>) -> Option<Value> {
        name.map(|name| self.builder.load_constant(name.into()))
    }

    /// Lower `expr`, applying **NamedEvaluation** when the caller knows the
    /// binding or property name it is being assigned to.
    ///
    /// Only the anonymous forms take the hint (see
    /// `is_anonymous_function_expression`); `hint` is `None` when the target
    /// cannot lend a name (a member target, a nested pattern, a compound
    /// assignment).
    fn lower_expression_named(&mut self, expr: &Expression<'_>, hint: Option<Value>) -> Value {
        let value = self.lower_expression(expr);
        if let Some(hint) = hint {
            if is_anonymous_function_expression(expr) {
                self.builder.set_function_name(value.clone(), hint);
            }
        }
        value
    }

    fn lower_identifier(&mut self, ident: &IdentifierReference<'_>) -> Value {
        // Handle special identifiers
        match ident.name.as_str() {
            "undefined" => return Value::Primitive(Primitive::Undefined),
            "NaN" => return Value::Primitive(Primitive::Float(f64::NAN)),
            "Infinity" => return Value::Primitive(Primitive::Float(f64::INFINITY)),
            _ => {}
        }

        if let Some(var) = self.symbols.lookup(ident.name.as_str()) {
            // The binding exists but has not been initialized yet — the temporal
            // dead zone. The name *is* shadowing whatever the outer scope has, so
            // this must not fall through to the environment.
            if !var.initialized {
                return self.throw_tdz(ident.name.as_str());
            }
            // Script-scope globals live in the global environment and can be
            // written by *any* function (or via `window.x` style access), so a
            // cached register copy would go stale. Re-read them with LoadEnv —
            // but only when the binding that resolved *is* the script-scope one:
            // a block declaring `let x` shadows it, and reading through the
            // environment there gave the outer value (`{ let x = 2; }` read 1).
            let is_script_binding = self.symbols.lookup_depth(ident.name.as_str()) == Some(0);
            if is_script_binding && self.global_names.contains(ident.name.as_str()) {
                return self.load_global_name(ident.name.as_str());
            }
            // A captured local lives in its cell: read the cell, or a closure
            // would observe the creation-time value instead of the live one.
            if self.is_env_backed(ident.name.as_str()) {
                return self.load_global_name(ident.name.as_str());
            }
            var.slot
        } else {
            // Try loading as external/global variable
            self.load_global_name(ident.name.as_str())
        }
    }

    fn lower_binary(&mut self, bin: &BinaryExpression<'_>) -> Value {
        let lhs = self.lower_expression(&bin.left);
        let rhs = self.lower_expression(&bin.right);

        match bin.operator {
            BinaryOperator::Addition => self.builder.binop(Opcode::Addx, lhs, rhs),
            BinaryOperator::Subtraction => self.builder.binop(Opcode::Subx, lhs, rhs),
            BinaryOperator::Multiplication => self.builder.binop(Opcode::Mulx, lhs, rhs),
            BinaryOperator::Division => self.builder.binop(Opcode::Divx, lhs, rhs),
            BinaryOperator::Remainder => self.builder.binop(Opcode::Remx, lhs, rhs),
            BinaryOperator::Exponential => self.builder.binop(Opcode::Pow, lhs, rhs),
            BinaryOperator::Equality => self.builder.binop(Opcode::Equal, lhs, rhs),
            BinaryOperator::Inequality => self.builder.binop(Opcode::NotEqual, lhs, rhs),
            BinaryOperator::StrictEquality => self.builder.binop(Opcode::StrictEqual, lhs, rhs),
            BinaryOperator::StrictInequality => {
                self.builder.binop(Opcode::StrictNotEqual, lhs, rhs)
            }
            BinaryOperator::LessThan => self.builder.binop(Opcode::Less, lhs, rhs),
            BinaryOperator::LessEqualThan => self.builder.binop(Opcode::LessEqual, lhs, rhs),
            BinaryOperator::GreaterThan => self.builder.binop(Opcode::Greater, lhs, rhs),
            BinaryOperator::GreaterEqualThan => self.builder.binop(Opcode::GreaterEqual, lhs, rhs),
            BinaryOperator::Instanceof => self.builder.binop(Opcode::InstanceOf, lhs, rhs),
            BinaryOperator::In => self.builder.binop(Opcode::In, lhs, rhs),
            BinaryOperator::BitwiseAnd => self.builder.binop(Opcode::BitAnd, lhs, rhs),
            BinaryOperator::BitwiseOR => self.builder.binop(Opcode::BitOr, lhs, rhs),
            BinaryOperator::BitwiseXOR => self.builder.binop(Opcode::BitXor, lhs, rhs),
            BinaryOperator::ShiftLeft => self.builder.binop(Opcode::Shl, lhs, rhs),
            BinaryOperator::ShiftRight => self.builder.binop(Opcode::Shr, lhs, rhs),
            BinaryOperator::ShiftRightZeroFill => self.builder.binop(Opcode::UShr, lhs, rhs),
            _ => {
                log::warn!("unimplemented binary operator: {:?}", bin.operator);
                Value::Primitive(Primitive::Null)
            }
        }
    }

    fn lower_unary(&mut self, unary: &UnaryExpression<'_>) -> Value {
        // `delete` and `typeof` need the *reference*, not the loaded value, so
        // the operand is lowered lazily per operator.
        if let UnaryOperator::Delete = unary.operator {
            return self.lower_delete(&unary.argument);
        }
        if let UnaryOperator::Typeof = unary.operator {
            return self.lower_typeof(&unary.argument);
        }

        let arg = self.lower_expression(&unary.argument);

        match unary.operator {
            UnaryOperator::UnaryNegation => self.builder.unaryop(Opcode::Neg, arg),
            // `+expr` → ToNumber(expr). It must not go through `Addx`, whose
            // string operand triggers concatenation (`+"5"` was `"05"`).
            UnaryOperator::UnaryPlus => self.builder.unaryop(Opcode::ToNumber, arg),
            UnaryOperator::LogicalNot => self.builder.unaryop(Opcode::Not, arg),
            UnaryOperator::BitwiseNot => {
                // ~expr → bitwise NOT
                self.builder.unaryop(Opcode::BitNot, arg)
            }
            UnaryOperator::Typeof => self.builder.typeof_(arg),
            UnaryOperator::Void => {
                // `void expr`: evaluate for side effects, always yield undefined.
                // `arg` above already emitted the evaluation.
                Value::Primitive(Primitive::Undefined)
            }
            UnaryOperator::Delete => unreachable!("handled above"),
        }
    }

    /// `typeof expr`.
    ///
    /// An unresolvable identifier yields `"undefined"` instead of raising a
    /// `ReferenceError` (ES6 12.5.5.1 — IsUnresolvableReference short-circuit).
    fn lower_typeof(&mut self, expr: &Expression<'_>) -> Value {
        if let Expression::Identifier(ident) = expr.get_inner_expression() {
            let name = ident.name.as_str();
            // Names the compiler cannot resolve might still be globals that are
            // only installed at run time (`Object`, `SyntaxError`, …), so the
            // "undefined" fallback has to happen in the VM.
            if !matches!(name, "undefined" | "NaN" | "Infinity")
                && self.symbols.lookup(name).is_none()
                && !self.global_names.contains(name)
            {
                let id = self.binding_id(name);
                return self.builder.typeof_env(id);
            }
        }
        let arg = self.lower_expression(expr);
        self.builder.typeof_(arg)
    }

    /// `delete target` — removes a property and reports whether it existed.
    fn lower_delete(&mut self, expr: &Expression<'_>) -> Value {
        match expr.get_inner_expression() {
            // ES 13.5.1：Delete of a super property is a ReferenceError。
            // 计算键仍要先求值（ToPropertyKey 可跑用户代码）。
            Expression::StaticMemberExpression(member)
                if matches!(member.object.get_inner_expression(), Expression::Super(_)) =>
            {
                self.throw_delete_super()
            }
            Expression::ComputedMemberExpression(member)
                if matches!(member.object.get_inner_expression(), Expression::Super(_)) =>
            {
                let _ = self.lower_expression(&member.expression);
                self.throw_delete_super()
            }
            Expression::StaticMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                self.builder
                    .delete_property(object, member.property.name.as_str())
            }
            Expression::ComputedMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                let index = self.lower_computed_key_for(&member.expression, object.clone());
                self.builder.delete_index(object, index)
            }
            // `delete someIdentifier` — bindings are not deletable here.
            _ => {
                if let Expression::Identifier(_) = expr.get_inner_expression() {
                    Value::Primitive(Primitive::Boolean(false))
                } else {
                    log::warn!("unsupported delete target");
                    Value::Primitive(Primitive::Boolean(true))
                }
            }
        }
    }

    /// `ToNumber(current) \u{00b1} 1`, returning `(oldNumeric, newValue)`.
    ///
    /// ES 13.4.4/13.4.5 operate on `ToNumeric(GetValue(x))`, and the postfix
    /// form yields that *converted* value: `var s = "5"; s++` yields the number
    /// 5 (and stores 6), not the string `"5"`.
    fn lower_update_step(&mut self, current: Value, op: Opcode) -> (Value, Value) {
        let one = Value::Primitive(Primitive::Float(1.0));
        let numeric = self.builder.unaryop(Opcode::ToNumber, current);
        let new_val = self.builder.binop(op, numeric, one);
        (numeric, new_val)
    }

    fn lower_update(&mut self, update: &UpdateExpression<'_>) -> Value {
        let op = match update.operator {
            UpdateOperator::Increment => Opcode::Addx,
            UpdateOperator::Decrement => Opcode::Subx,
        };

        match &update.argument {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(ident) => {
                // Script-scope globals must round-trip through the global
                // environment: the cached register copy may be stale after a
                // nested function stored to the same global.
                if self.global_names.contains(ident.name.as_str()) {
                    let current = self.load_global_name(ident.name.as_str());
                    let (old_num, new_val) = self.lower_update_step(current, op);
                    self.store_global_name(ident.name.as_str(), new_val);
                    return if update.prefix { new_val } else { old_num };
                }
                match self.symbols.lookup(ident.name.as_str()) {
                    // `x++` reads *and* writes, so a dead-zone binding fails here
                    // as well.
                    Some(var) if !var.initialized => self.throw_tdz(ident.name.as_str()),
                    // `c++` / `--c` on a `const`: `SetMutableBinding` throws
                    // (the read is fine, the write is not).
                    Some(var) if !var.mutable => self.throw_const_assignment(ident.name.as_str()),
                    Some(_) => {
                        // A captured local: read-modify-write through the cell,
                        // exactly like the global path above.
                        let current = self.load_binding(ident.name.as_str());
                        let (old_num, new_val) = self.lower_update_step(current, op);
                        self.store_binding(ident.name.as_str(), new_val);
                        self.sync_global(&ident.name.to_string(), new_val);
                        // prefix returns new value, postfix returns old value
                        if update.prefix { new_val } else { old_num }
                    }
                    None => {
                        // Undeclared target: treat as a global slot.
                        let current = self.load_global_name(ident.name.as_str());
                        let (old_num, new_val) = self.lower_update_step(current, op);
                        self.store_global_name(ident.name.as_str(), new_val);
                        if update.prefix { new_val } else { old_num }
                    }
                }
            }
            SimpleAssignmentTarget::StaticMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                let current = self
                    .builder
                    .get_property(object, member.property.name.as_str());
                let (old_num, new_val) = self.lower_update_step(current, op);
                self.builder
                    .set_property(object, member.property.name.as_str(), new_val);
                if update.prefix { new_val } else { old_num }
            }
            SimpleAssignmentTarget::ComputedMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                let index = self.lower_computed_key_for(&member.expression, object.clone());
                let current = self.builder.index_get(object.clone(), index.clone());
                let (old_num, new_val) = self.lower_update_step(current, op);
                self.builder.index_set(object, index, new_val);
                if update.prefix { new_val } else { old_num }
            }
            _ => {
                log::warn!(
                    "unsupported update expression target: {:?}",
                    update.argument
                );
                Value::Primitive(Primitive::Null)
            }
        }
    }

    fn lower_logical(&mut self, logical: &LogicalExpression<'_>) -> Value {
        let lhs = self.lower_expression(&logical.left);

        match logical.operator {
            LogicalOperator::And => {
                // Short-circuit: if lhs is falsy, return lhs; else evaluate rhs
                let result = self.builder.alloc();
                let rhs_blk = self.create_block("and_rhs");
                let merge_blk = self.create_block("and_merge");

                // Always set result = lhs first. Then:
                //   truthy → rhs_blk (result gets overwritten with rhs)
                //   falsy  → merge_blk (result stays as lhs)
                self.builder.assign(result, lhs);
                self.builder.br_if(lhs, rhs_blk, merge_blk);

                self.builder.switch_to_block(rhs_blk);
                let rhs = self.lower_expression(&logical.right);
                self.builder.assign(result, rhs);
                self.builder.jump(merge_blk);

                self.builder.switch_to_block(merge_blk);
                result
            }
            LogicalOperator::Or => {
                // Short-circuit: if lhs is truthy, return lhs; else evaluate rhs
                let result = self.builder.alloc();
                let rhs_blk = self.create_block("or_rhs");
                let merge_blk = self.create_block("or_merge");

                // Always set result = lhs first. Then:
                //   truthy → merge_blk (result stays as lhs)
                //   falsy  → rhs_blk  (result gets overwritten with rhs)
                self.builder.assign(result, lhs);
                self.builder.br_if(lhs, merge_blk, rhs_blk);

                self.builder.switch_to_block(rhs_blk);
                let rhs = self.lower_expression(&logical.right);
                self.builder.assign(result, rhs);
                self.builder.jump(merge_blk);

                self.builder.switch_to_block(merge_blk);
                result
            }
            LogicalOperator::Coalesce => {
                // `??` short-circuits on null/undefined: the rhs is evaluated
                // only when the lhs is nullish, and the lhs is returned as-is
                // otherwise (so `0 ?? x` is `0`, unlike `0 || x`).
                let result = self.builder.alloc();
                let rhs_blk = self.create_block("coalesce_rhs");
                let merge_blk = self.create_block("coalesce_merge");

                // Loose equality with null is true for exactly null and
                // undefined, which is the trigger condition for `??`.
                let is_nullish = self.builder.binop(
                    Opcode::Equal,
                    lhs.clone(),
                    Value::Primitive(Primitive::Null),
                );

                self.builder.assign(result, lhs);
                self.builder.br_if(is_nullish, rhs_blk, merge_blk);

                self.builder.switch_to_block(rhs_blk);
                let rhs = self.lower_expression(&logical.right);
                self.builder.assign(result, rhs);
                self.builder.jump(merge_blk);

                self.builder.switch_to_block(merge_blk);
                result
            }
        }
    }

    /// Emit `current <op> rhs` for a compound assignment (`+=`, `&=`, …).
    fn compound_binop(
        &mut self,
        op: AssignmentOperator,
        current: Value,
        rhs: Value,
    ) -> Option<Value> {
        let opcode = match op {
            AssignmentOperator::Addition => Opcode::Addx,
            AssignmentOperator::Subtraction => Opcode::Subx,
            AssignmentOperator::Multiplication => Opcode::Mulx,
            AssignmentOperator::Division => Opcode::Divx,
            AssignmentOperator::Remainder => Opcode::Remx,
            AssignmentOperator::Exponential => Opcode::Pow,
            AssignmentOperator::BitwiseAnd => Opcode::BitAnd,
            AssignmentOperator::BitwiseOR => Opcode::BitOr,
            AssignmentOperator::BitwiseXOR => Opcode::BitXor,
            AssignmentOperator::ShiftLeft => Opcode::Shl,
            AssignmentOperator::ShiftRight => Opcode::Shr,
            AssignmentOperator::ShiftRightZeroFill => Opcode::UShr,
            _ => return None,
        };
        Some(self.builder.binop(opcode, current, rhs))
    }

    fn lower_assignment(&mut self, assign: &AssignmentExpression<'_>) -> Value {
        match &assign.left {
            AssignmentTarget::AssignmentTargetIdentifier(ident) => {
                // Script-scope globals: the global environment is authoritative.
                // Writes go through StoreEnv and reads (for compound ops) via a
                // fresh LoadEnv, so nested functions observe the same value.
                if self.global_names.contains(ident.name.as_str()) {
                    let hint = self.assignment_name_hint(assign, ident.name.as_str());
                    let rhs = self.lower_expression_named(&assign.right, hint);
                    let value = if assign.operator == AssignmentOperator::Assign {
                        rhs
                    } else {
                        let current = self.load_global_name(ident.name.as_str());
                        self.compound_binop(assign.operator, current, rhs)
                            .unwrap_or(rhs)
                    };
                    self.store_global_name(ident.name.as_str(), value);
                    return value;
                }
                match self.symbols.lookup(ident.name.as_str()) {
                    // Writing into a binding that is still in its dead zone is a
                    // ReferenceError, not a silent assignment (`store_into_ident
                    // ifier` covers the destructuring target, this the plain one).
                    Some(var) if !var.initialized => self.throw_tdz(ident.name.as_str()),
                    // 不可变绑定（`const` / `class`）：RHS 先求值，再抛 TypeError。
                    // 复合赋值 `c += 1` 的读在规范里更早，但读一个已初始化的
                    // 常量没有副作用，跳过不影响可观察行为。
                    Some(var) if !var.mutable => {
                        let hint = self.assignment_name_hint(assign, ident.name.as_str());
                        let _rhs = self.lower_expression_named(&assign.right, hint);
                        self.throw_const_assignment(ident.name.as_str())
                    }
                    Some(_) => {
                        // A captured local: the compound read and the write both
                        // go through the cell, so a closure sees the new value.
                        let current = self.load_binding(ident.name.as_str());
                        let hint = self.assignment_name_hint(assign, ident.name.as_str());
                        let rhs = self.lower_expression_named(&assign.right, hint);
                        let value = self
                            .compound_binop(assign.operator, current, rhs)
                            .unwrap_or(rhs);
                        self.store_binding(ident.name.as_str(), value);
                        self.sync_global(&ident.name.to_string(), value);
                        value
                    }
                    None => {
                        // Assignment to an undeclared (or environment-backed)
                        // name: read-modify-write through the global environment.
                        let hint = self.assignment_name_hint(assign, ident.name.as_str());
                        let rhs = self.lower_expression_named(&assign.right, hint);
                        let value = if assign.operator == AssignmentOperator::Assign {
                            rhs
                        } else {
                            let current = self.load_global_name(ident.name.as_str());
                            self.compound_binop(assign.operator, current, rhs)
                                .unwrap_or(rhs)
                        };
                        self.store_global_name(ident.name.as_str(), value);
                        value
                    }
                }
            }
            AssignmentTarget::ComputedMemberExpression(member) => {
                // Base and key expression are evaluated before the RHS. For a
                // simple assignment the spec defers RequireObjectCoercible /
                // ToPropertyKey to PutValue (after the RHS); a compound
                // assignment performs GetValue(lref) first, which does both
                // conversions before the RHS is evaluated.
                let object = self.lower_expression(&member.object);
                let raw_index = self.lower_expression(&member.expression);
                if assign.operator == AssignmentOperator::Assign {
                    let rhs = self.lower_expression(&assign.right);
                    self.require_object_coercible_value(object.clone());
                    let index = self.lower_property_key_value(raw_index);
                    self.builder.index_set(object, index, rhs.clone());
                    rhs
                } else {
                    self.require_object_coercible_value(object.clone());
                    let index = self.lower_property_key_value(raw_index);
                    let current = self.builder.index_get(object.clone(), index.clone());
                    let rhs = self.lower_expression(&assign.right);
                    let value = self
                        .compound_binop(assign.operator, current, rhs.clone())
                        .unwrap_or(rhs);
                    self.builder.index_set(object, index, value.clone());
                    value
                }
            }
            AssignmentTarget::StaticMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                if assign.operator == AssignmentOperator::Assign {
                    let rhs = self.lower_expression(&assign.right);
                    self.builder
                        .set_property(object, member.property.name.as_str(), rhs.clone());
                    rhs
                } else {
                    let current = self
                        .builder
                        .get_property(object.clone(), member.property.name.as_str());
                    let rhs = self.lower_expression(&assign.right);
                    let value = self
                        .compound_binop(assign.operator, current, rhs.clone())
                        .unwrap_or(rhs);
                    self.builder
                        .set_property(object, member.property.name.as_str(), value.clone());
                    value
                }
            }
            // Destructuring assignment (`[a, b] = arr`, `({x} = obj)`). A
            // compound operator makes no sense here, so only `=` is honoured;
            // the RHS is evaluated first, per spec order.
            AssignmentTarget::ArrayAssignmentTarget(target) => {
                let rhs = self.lower_expression(&assign.right);
                self.bind_array_assignment_target(target, rhs);
                rhs
            }
            AssignmentTarget::ObjectAssignmentTarget(target) => {
                let rhs = self.lower_expression(&assign.right);
                self.bind_object_assignment_target(target, rhs);
                rhs
            }
            _ => {
                log::warn!("unimplemented assignment target: {:?}", assign.left);
                self.lower_expression(&assign.right)
            }
        }
    }

    // --------------------------- spread ---------------------------

    /// Does this argument list contain a `...` element?
    fn has_spread_arguments(args: &[Argument<'_>]) -> bool {
        args.iter()
            .any(|arg| matches!(arg, Argument::SpreadElement(_)))
    }

    /// Build the array of call arguments for `f(...)` / `new F(...)`,
    /// appending the elements of every `...src` argument.
    fn lower_spread_arguments(&mut self, args: &[Argument<'_>]) -> Value {
        let argv = self.builder.make_array();
        for arg in args {
            match arg {
                Argument::SpreadElement(spread) => {
                    let src = self.lower_expression(&spread.argument);
                    self.emit_iterate_push(argv, src);
                }
                _ => {
                    let value = self.lower_argument_expr(arg);
                    self.builder.array_push(argv, value);
                }
            }
        }
        argv
    }

    /// `array.push(...src)` — one VM instruction instead of a lowered loop.
    fn emit_iterate_push(&mut self, array: Value, src: Value) {
        self.builder.array_push_spread(array, src);
    }

    fn lower_call(&mut self, call: &CallExpression<'_>) -> Value {
        // `super(...)` — call the parent constructor with the current `this`.
        if matches!(&call.callee, Expression::Super(_)) {
            // No `load_this` here on purpose: in a derived constructor `this` is
            // uninitialized until `super()` runs, and reading it would raise.
            // `CallSuperSpread` takes the receiver from the frame instead.
            let this = Value::Primitive(Primitive::Undefined);
            let super_ctor = self.lower_super_ctor();
            // `this` is passed to `call_spread` separately, so it must not
            // appear in the argument array as well.
            let argv = self.builder.make_array();
            for arg in &call.arguments {
                match arg {
                    Argument::SpreadElement(spread) => {
                        let src = self.lower_expression(&spread.argument);
                        self.emit_iterate_push(argv, src);
                    }
                    _ => {
                        let value = self.lower_argument_expr(arg);
                        self.builder.array_push(argv, value);
                    }
                }
            }
            return self.builder.call_super(super_ctor, this, argv);
        }

        let has_spread = Self::has_spread_arguments(&call.arguments);
        let args: Vec<Value> = call
            .arguments
            .iter()
            .map(|arg| match arg {
                // A spread element is folded into the argv array above; the
                // per-argument slot stays a placeholder in that case.
                Argument::SpreadElement(_) => Value::Primitive(Primitive::Null),
                _ => self.lower_argument_expr(arg),
            })
            .collect();

        // `...` in the argument list: build an argv array and let the VM do the
        // call with an explicit `this`.
        if has_spread {
            let argv = self.lower_spread_arguments(&call.arguments);
            let (callee, this) = match &call.callee {
                Expression::StaticMemberExpression(static_member) => {
                    let object = self.lower_expression(&static_member.object);
                    let prop_name = static_member.property.name.as_str();
                    let method = self.builder.get_property(object, prop_name);
                    (method, object)
                }
                Expression::ComputedMemberExpression(computed_member) => {
                    let object = self.lower_expression(&computed_member.object);
                    let prop = self.lower_computed_key_for(&computed_member.expression, object.clone());
                    let method = self.builder.index_get(object.clone(), prop);
                    (method, object)
                }
                _ => {
                    let callee = self.lower_expression(&call.callee);
                    (callee, Value::Primitive(Primitive::Undefined))
                }
            };
            return self.builder.call_spread(callee, this, argv);
        }

        // Check if callee is a member expression (method call)
        match &call.callee {
            Expression::StaticMemberExpression(static_member) => {
                // `super.m(...)`: the parent method must run with the current
                // `this`, which plain property access cannot provide, so route
                // it through `Function.prototype.call`.
                if matches!(&static_member.object, Expression::Super(_)) {
                    let this = self.builder.load_this();
                    let super_proto = self.lower_super_proto();
                    let method = self
                        .builder
                        .get_property(super_proto, static_member.property.name.as_str());
                    let mut call_args: Vec<Value> = Vec::with_capacity(args.len() + 1);
                    call_args.push(this);
                    call_args.extend(args.iter().copied());
                    return self.builder.call_property(method, "call", call_args);
                }
                let object = self.lower_expression(&static_member.object);
                let prop_name = static_member.property.name.as_str();
                return self.builder.call_property(object, prop_name, args);
            }
            Expression::ComputedMemberExpression(computed_member) => {
                let object = self.lower_expression(&computed_member.object);
                let prop = self.lower_computed_key_for(&computed_member.expression, object.clone());
                return self.builder.call_property_dynamic(object, prop, args);
            }
            _ => {}
        }

        // For non-member calls, lower the callee normally
        let callee = self.lower_expression(&call.callee);

        // Check if this is a call to a known built-in constructor/function
        // by examining the identifier name in the callee
        let is_builtin = self.is_builtin_call(&call.callee);

        if is_builtin {
            self.builder.make_call_native(callee, args)
        } else {
            self.builder.make_call(callee, args)
        }
    }

    fn lower_new(&mut self, new: &NewExpression<'_>) -> Value {
        let constructor = self.lower_expression(&new.callee);
        if Self::has_spread_arguments(&new.arguments) {
            let argv = self.lower_spread_arguments(&new.arguments);
            return self.builder.new_spread(constructor, argv);
        }
        let args: Vec<Value> = new
            .arguments
            .iter()
            .map(|arg| self.lower_argument_expr(arg))
            .collect();

        self.builder.new_(constructor, args)
    }

    fn lower_member_expr(&mut self, expr: &Expression<'_>) -> Value {
        match expr {
            Expression::Super(_) => self.lower_super_proto(),
            Expression::StaticMemberExpression(static_member) => {
                // `super.name` — read it from the parent's prototype.
                if matches!(&static_member.object, Expression::Super(_)) {
                    let super_proto = self.lower_super_proto();
                    return self
                        .builder
                        .get_property(super_proto, static_member.property.name.as_str());
                }
                let object = self.lower_expression(&static_member.object);
                self.builder
                    .get_property(object, static_member.property.name.as_str())
            }
            Expression::ComputedMemberExpression(computed) => {
                if matches!(&computed.object, Expression::Super(_)) {
                    let super_proto = self.lower_super_proto();
                    let index = self.lower_expression(&computed.expression);
                    return self.builder.index_get(super_proto, index);
                }
                let object = self.lower_expression(&computed.object);
                let index = self.lower_computed_key_for(&computed.expression, object.clone());
                self.builder.index_get(object, index)
            }
            Expression::PrivateFieldExpression(_) => {
                log::warn!("private field expression not supported");
                Value::Primitive(Primitive::Null)
            }
            _ => {
                log::warn!("unexpected member expression variant: {:?}", expr);
                Value::Primitive(Primitive::Null)
            }
        }
    }

    // --------------------------- `super` ---------------------------

    /// The prototype `super` reads from, as recorded on the running function
    /// when its class (or object literal) was defined.
    ///
    /// Deriving it from `this` instead would break in the middle of an
    /// inheritance chain: `this` belongs to the most-derived class, so an
    /// intermediate `super.m()` would resolve back to itself.
    fn lower_super_proto(&mut self) -> Value {
        let current = self.builder.load_current_function();
        self.builder.get_property(current, "__superProto__")
    }

    /// The parent constructor of the *running* constructor.
    ///
    /// The parent is recorded as `__super__` on each class constructor when the
    /// class is defined. Reading it back from the running function (rather than
    /// deriving it from `this`) is what makes `super()` work in the middle of an
    /// inheritance chain: `this` always belongs to the most-derived class, so a
    /// receiver-based lookup would resolve every intermediate `super()` to the
    /// same parent and recurse forever.
    fn lower_super_ctor(&mut self) -> Value {
        let current = self.builder.load_current_function();
        self.builder.get_property(current, "__super__")
    }

    fn lower_conditional(&mut self, cond: &ConditionalExpression<'_>) -> Value {
        let result = self.builder.alloc();
        let then_blk = self.create_block("cond_then");
        let else_blk = self.create_block("cond_else");
        let merge_blk = self.create_block("cond_merge");

        let test = self.lower_expression(&cond.test);
        self.builder.br_if(test, then_blk, else_blk);

        self.builder.switch_to_block(then_blk);
        let then_val = self.lower_expression(&cond.consequent);
        self.builder.assign(result, then_val);
        self.builder.jump(merge_blk);

        self.builder.switch_to_block(else_blk);
        let else_val = self.lower_expression(&cond.alternate);
        self.builder.assign(result, else_val);
        self.builder.jump(merge_blk);

        self.builder.switch_to_block(merge_blk);
        result
    }

    fn lower_array(&mut self, arr: &ArrayExpression<'_>) -> Value {
        let array = self.builder.make_array();
        for element in &arr.elements {
            match element {
                ArrayExpressionElement::SpreadElement(spread) => {
                    let src = self.lower_expression(&spread.argument);
                    self.emit_iterate_push(array, src);
                }
                ArrayExpressionElement::Elision(_) => {
                    // An elision is a *hole*, not `undefined`: the slot has to be
                    // flagged so `flat` / `forEach` / `join` skip it.
                    let undef = Value::Primitive(Primitive::Undefined);
                    self.builder.array_push(array, undef);
                    self.builder.mark_hole(array);
                }
                _ => {
                    let elem = self.lower_expression_or_null(element);
                    self.builder.array_push(array, elem);
                }
            }
        }
        array
    }

    /// Lower a property key written in source (`{[k]: v}`, `class { [k]() {} }`).
    ///
    /// A non-computed literal stays a static string, so the common case keeps
    /// the cheap constant path; everything else (including a computed key whose
    /// expression happens to be a literal) is evaluated here, in source order.
    fn lower_member_key(&mut self, key: &PropertyKey<'_>, computed: bool) -> MemberKey {
        if computed {
            let value = self.lower_property_key_expression(key);
            let key = self.builder.to_property_key(value);
            return MemberKey::Dynamic(key);
        }
        match key {
            PropertyKey::StaticIdentifier(id) => MemberKey::Static(id.name.to_string()),
            PropertyKey::StringLiteral(lit) => MemberKey::Static(lit.value.to_string()),
            PropertyKey::NumericLiteral(lit) => {
                MemberKey::Static(crate::builtins::number_to_string(lit.value))
            }
            _ => MemberKey::Dynamic(self.lower_property_key_expression(key)),
        }
    }

    /// 计算属性访问 / 赋值 / 删除用的键：ES 要先 ToPropertyKey（函数对象
    /// 要跑 Function.prototype.toString），不能把对象直接当键。
    fn lower_computed_key(&mut self, expr: &Expression<'_>) -> Value {
        let value = self.lower_expression(expr);
        self.lower_property_key_value(value)
    }

    /// 计算成员访问：基值先做 RequireObjectCoercible（null/undefined 的
    /// TypeError 必须早于键的 ToPropertyKey）。
    fn lower_computed_key_for(&mut self, expr: &Expression<'_>, object: Value) -> Value {
        let value = self.lower_expression(expr);
        self.require_object_coercible_value(object);
        self.lower_property_key_value(value)
    }

    /// Emit `RequireObjectCoercible(value)` through the same VM helper the
    /// reference-evaluation paths use (a null/undefined base throws TypeError
    /// at the point the spec evaluates the reference).
    fn require_object_coercible_value(&mut self, object: Value) {
        self.builder.require_object_coercible(object);
    }

    /// 对已经求值出的键做 ToPropertyKey（调用方负责先完成 RequireObjectCoercible
    /// 与键表达式求值）。
    fn lower_property_key_value(&mut self, value: Value) -> Value {
        self.builder.to_property_key(value)
    }

    /// `target[key] = value`, or `target.name = value` for a static key.
    fn set_member(&mut self, target: Value, key: &MemberKey, value: Value) {
        match key {
            MemberKey::Static(name) => self.builder.set_property(target, name, value),
            MemberKey::Dynamic(key_value) => {
                self.builder.set_property_dynamic(target, key_value.clone(), value)
            }
        }
    }

    /// `CreateDataPropertyOrThrow(target, key, value)` (ES 7.3.3).
    ///
    /// Object literals use this instead of `[[Set]]`: `{ x: 1 }` always creates
    /// an own data property, even when the prototype chain has a read-only
    /// accessor called `x`. It is a dedicated instruction rather than
    /// `Object.defineProperty` because the latter builds a descriptor object and
    /// calls a native per property — measurably slower on literal-heavy code.
    fn create_data_member(&mut self, target: Value, key: &MemberKey, value: Value) {
        let key_value = match key {
            MemberKey::Static(name) => self.builder.load_constant(
                crate::bytecode::Constant::String(std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(&name))),
            ),
            MemberKey::Dynamic(value) => value.clone(),
        };
        self.builder.define_own(target, key_value, value);
    }

    /// `Object.defineProperty(target, key, descriptor)` with a key that may only
    /// be known at run time.
    fn define_member(&mut self, target: Value, key: &MemberKey, desc: Value) {
        let key_value = match key {
            MemberKey::Static(name) => self.builder.load_constant(
                crate::bytecode::Constant::String(std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(&name))),
            ),
            MemberKey::Dynamic(value) => value.clone(),
        };
        let object_fn = self.builder.load_external_variable(self.binding_id("Object"));
        self.builder.call_property(
            object_fn,
            "defineProperty",
            vec![target, key_value, desc],
        );
    }

    /// Computed class keys: the spec name is the *evaluated* property key, which
    /// only exists at run time, so the freshly created function is renamed.
    ///
    /// Accessor prefixes are not applied on this path: `"get " + key` is string
    /// concatenation, and a symbol key would need its description instead, so a
    /// missing name beats a `TypeError` thrown while defining the member. The
    /// static-key path (the overwhelmingly common one) is exact.
    fn rename_member_function(&mut self, func_val: Value, key: &MemberKey, accessor: Option<bool>) {
        if let MemberKey::Dynamic(key_value) = key {
            match accessor {
                Some(true) => self
                    .builder
                    .set_function_name_prefixed(func_val, key_value.clone(), "get "),
                Some(false) => self
                    .builder
                    .set_function_name_prefixed(func_val, key_value.clone(), "set "),
                None => self.builder.set_function_name(func_val, key_value.clone()),
            }
        }
    }

    /// `Object.defineProperty` descriptor for a method-like member.
    ///
    /// Matches `CreateMethodProperty`: writable and configurable, and
    /// **non-enumerable** — that is what keeps `Object.keys(C.prototype)` empty.
    fn method_descriptor(&mut self, value: Value) -> Value {
        let desc = self.builder.make_object();
        self.builder.set_property(desc, "value", value);
        self.builder
            .set_property(desc, "writable", Value::Primitive(Primitive::Boolean(true)));
        self.builder.set_property(
            desc,
            "enumerable",
            Value::Primitive(Primitive::Boolean(false)),
        );
        self.builder.set_property(
            desc,
            "configurable",
            Value::Primitive(Primitive::Boolean(true)),
        );
        desc
    }

    /// `Object.defineProperty` descriptor for an accessor member.
    ///
    /// Only the halves that exist are mentioned, so `[[DefineOwnProperty]]`
    /// merges a `get`/`set` pair that was declared as two separate members.
    fn accessor_descriptor(
        &mut self,
        getter: Option<Value>,
        setter: Option<Value>,
        enumerable: bool,
    ) -> Value {
        let desc = self.builder.make_object();
        if let Some(getter) = getter {
            self.builder.set_property(desc, "get", getter);
        }
        if let Some(setter) = setter {
            self.builder.set_property(desc, "set", setter);
        }
        self.builder.set_property(
            desc,
            "enumerable",
            Value::Primitive(Primitive::Boolean(enumerable)),
        );
        self.builder.set_property(
            desc,
            "configurable",
            Value::Primitive(Primitive::Boolean(true)),
        );
        desc
    }

    fn lower_object(&mut self, obj: &ObjectExpression<'_>) -> Value {
        let object = self.builder.make_object();
        for prop in &obj.properties {
            match prop {
                ObjectPropertyKind::ObjectProperty(p) => {
                    // Per ES 12.2.6.8 the key is evaluated before the value.
                    let key = self.lower_member_key(&p.key, p.computed);
                    // A method's [[HomeObject]] is the literal itself, so `super.x`
                    // must read from `getPrototypeOf(object)`.
                    let home = p.method.then(|| self.get_prototype_of(object));
                    match p.kind {
                        PropertyKind::Get => {
                            // `{ get id() {} }` names the function `get id`
                            // (ES 19.2.4.2). Computed keys keep the placeholder
                            // name for the same reason as class accessors.
                            let name = static_member_name(&key, Some(true));
                            let hint = self.name_hint(name);
                            self.pending_function_source = Some((p.span, true));
                            let getter = self.lower_expression_named(&p.value, hint);
                            let getter = match &home {
                                Some(super_proto) => {
                                    self.attach_super_proto(getter, super_proto.clone())
                                }
                                None => getter,
                            };
                            if let MemberKey::Dynamic(key_value) = &key {
                                self.builder.set_function_name_prefixed(
                                    getter.clone(),
                                    key_value.clone(),
                                    "get ",
                                );
                            }
                            let desc = self.accessor_descriptor(Some(getter), None, true);
                            self.define_member(object, &key, desc);
                        }
                        PropertyKind::Set => {
                            let name = static_member_name(&key, Some(false));
                            let hint = self.name_hint(name);
                            self.pending_function_source = Some((p.span, true));
                            let setter = self.lower_expression_named(&p.value, hint);
                            let setter = match &home {
                                Some(super_proto) => {
                                    self.attach_super_proto(setter, super_proto.clone())
                                }
                                None => setter,
                            };
                            if let MemberKey::Dynamic(key_value) = &key {
                                self.builder.set_function_name_prefixed(
                                    setter.clone(),
                                    key_value.clone(),
                                    "set ",
                                );
                            }
                            let desc = self.accessor_descriptor(None, Some(setter), true);
                            self.define_member(object, &key, desc);
                        }
                        PropertyKind::Init => {
                            // ES 12.2.6.8: `{ m: function () {} }` names the
                            // function after the key. A computed key needs no
                            // conversion here — `lower_member_key` already ran
                            // `ToPropertyKey` on it, and doing it twice would run
                            // the key's `toString` twice (`{ [k1]: fn }` pushed its
                            // log entry twice).
                            let is_proto_key = matches!(&key, MemberKey::Static(name) if name == "__proto__")
                                && !p.computed
                                && !p.shorthand
                                && !p.method;
                            let hint = if is_proto_key {
                                None
                            } else {
                                match &key {
                                    MemberKey::Static(name) => self.name_hint(Some(name.clone())),
                                    MemberKey::Dynamic(value) => Some(value.clone()),
                                }
                            };
                            if p.method {
                                self.pending_function_source = Some((p.span, true));
                            }
                            let value = self.lower_expression_named(&p.value, hint);
                            let value = match &home {
                                Some(super_proto) => {
                                    self.attach_super_proto(value, super_proto.clone())
                                }
                                None => value,
                            };
                            // ES 12.2.6.8 的 `PropertyDefinitionEvaluation` 用
                            // `CreateDataPropertyOrThrow`：字面量的键**总是**建自己的
                            // 数据属性，即使原型链上有同名的只读/访问器属性 ——
                            // `Object.prototype` 上的 getter-only `x` 不该让
                            // `{ x: 2 }` 抛 TypeError（`15.4.4.15-8-b-i-6` 一族正是
                            // 靠这一点把所有数组方法的 `Object.prototype[0]` 访问器
                            // 打上标记）。
                            //
                            // 唯一的例外是 `__proto__`：它是 `Object.prototype` 上的
                            // 访问器，字面量里的 `__proto__: p` 必须走 `[[Set]]` 才能
                            // 改原型。
                            if is_proto_key {
                                let object_fn =
                                    self.builder.load_external_variable(self.binding_id("Object"));
                                self.builder.call_property(
                                    object_fn,
                                    "__objectLiteralProto__",
                                    vec![object, value],
                                );
                            } else {
                                self.create_data_member(object, &key, value);
                            }
                        }
                    }
                }
                ObjectPropertyKind::SpreadProperty(spread) => {
                    let src = self.lower_expression(&spread.argument);
                    self.emit_object_spread(object, src);
                }
            }
        }
        object
    }

    /// Names a nested function body reads from the enclosing scopes: every
    /// referenced identifier the body does not declare itself (parameters
    /// included).
    fn free_idents_of_function(
        &self,
        params: &FormalParameters<'_>,
        body: &FunctionBody<'_>,
    ) -> Vec<String> {
        let mut declared: std::collections::HashSet<String> = params
            .items
            .iter()
            .map(|p| self.binding_pattern_name(&p.pattern))
            .collect();
        if let Some(rest) = params.rest.as_deref() {
            declared.insert(self.binding_pattern_name(&rest.rest.argument));
        }
        // `arguments` belongs to the function itself (ES 10.2.5 creates it in the
        // function's own environment), so it is never an outer variable.
        declared.insert("arguments".to_string());
        let mut referenced = std::collections::HashSet::new();
        self.collect_free_idents_from_body(body, &mut referenced, &mut declared, false);
        referenced
            .into_iter()
            .filter(|name| !declared.contains(*name))
            .map(String::from)
            .collect()
    }

    /// Same, for a class member: the constructor also owns the instance-field
    /// initialisers (they run in its scope), so their references count as the
    /// constructor's free identifiers too.
    fn free_idents_of_class_member(
        &self,
        params: &FormalParameters<'_>,
        body: Option<&FunctionBody<'_>>,
        instance_fields: &[&PropertyDefinition<'_>],
    ) -> Vec<String> {
        let Some(body) = body else { return Vec::new() };
        let mut declared: std::collections::HashSet<String> = params
            .items
            .iter()
            .map(|p| self.binding_pattern_name(&p.pattern))
            .collect();
        if let Some(rest) = params.rest.as_deref() {
            declared.insert(self.binding_pattern_name(&rest.rest.argument));
        }
        declared.insert("arguments".to_string());
        let mut referenced = std::collections::HashSet::new();
        self.collect_free_idents_from_body(body, &mut referenced, &mut declared, false);
        for field in instance_fields {
            if let Some(init) = &field.value {
                self.collect_free_idents_from_expression(
                    init,
                    &mut referenced,
                    &mut declared,
                    false,
                );
            }
        }
        referenced
            .into_iter()
            .filter(|name| !declared.contains(*name))
            .map(String::from)
            .collect()
    }

    /// Push one `ClosureVar` per captured name that is visible here, so the
    /// `Make*FuncObj` that follows can attach them to the new function object.
    fn emit_closure_vars(&mut self, captured_names: &[String]) {
        for name in captured_names {
            // *Environment-backed* names must not be captured: a script-scope
            // `var` (the global object) and script-scope `let`/`const`/`class`
            // (the script's declarative record) are already shared between the
            // enclosing code and the closure — both sides go through
            // `LoadEnv`/`StoreEnv`. Capturing one freezes a copy, which made the
            // single most common test262 shape
            // `var callCount = 0; var f = function () { callCount += 1; };`
            // report 0 instead of 1.
            // B5: 块级捕获绑定（含 catch 参数）即使与脚本顶层 var/let 同名也
            // 必须捕获 cell —— 它活在 catch 自己的环境里，不是那个全局名字。
            let is_block_cell = self.block_cells.contains(name.as_str());
            if !is_block_cell
                && (self.global_names.contains(name.as_str())
                    || self.script_lexical.contains(name.as_str()))
            {
                continue;
            }
            // A closure in the parameter list must not capture a body-declared
            // binding: the two live in different environments (see the field's
            // comment). Parameters themselves are bound by now, so they still
            // capture normally.
            if self.in_param_default
                && self.is_captured_local(name.as_str())
                && self.symbols.lookup(name.as_str()).is_none()
            {
                continue;
            }
            let slot = self.symbols.lookup(name.as_str()).map(|v| v.slot);
            let id = self.binding_id(name.as_str());
            match slot {
                // A cell-backed name captures the *cell*; a name with no
                // binding here resolves through the environment at read time.
                Some(slot) => self.builder.closure_var(id, slot),
                None => self.builder.closure_var(
                    id,
                    Value::Primitive(Primitive::Undefined),
                ),
            }
        }
    }

    fn lower_arrow_function(&mut self, arrow: &ArrowFunctionExpression<'_>) -> Value {
        // An anonymous arrow's `name` is the empty string (ES 14.2.16); name
        // inference from the assignment target is not implemented.
        let name = String::new();

        // Arrow functions with expression body need automatic return
        let is_expression_body = arrow.expression;

        // Determine which outer variables need to be captured.
        // We collect all referenced identifiers and subtract those declared inside the arrow body.
        let param_names: std::collections::HashSet<String> = arrow
            .params
            .items
            .iter()
            .map(|p| self.binding_pattern_name(&p.pattern))
            .collect();
        let mut referenced = std::collections::HashSet::new();
        let mut declared = std::collections::HashSet::new();
        // Parameters are considered "declared" locally
        for p in &param_names {
            declared.insert(p.clone());
        }
        self.collect_free_idents_from_body(&arrow.body, &mut referenced, &mut declared, false);
        let free_idents: std::collections::HashSet<&str> = referenced
            .iter()
            .filter(|name| !declared.contains(**name))
            .copied()
            .collect();

        // Lower the arrow function body
        let func_val = self.lower_function_inner(
            Some(name),
            &arrow.params,
            &arrow.body,
            None,
            is_expression_body,
            &free_idents
                .iter()
                .map(|s| String::from(*s))
                .collect::<Vec<String>>(),
            true,
            &[],
            false,
            arrow.r#async,
            false,
            Some(self.source_slice(arrow.span.start, arrow.span.end)),
        );

        // At runtime, capture the current `this` value. No `load_this` here on
        // purpose: in a derived constructor `this` is still uninitialized, and
        // an arrow that only calls `super()` must not trip over reading it —
        // `MakeArrowFuncObj` takes the frame's `this` instead.

        // Capture each free variable — the same rule a `function` expression
        // follows (cell for a shared binding, value for a block-scoped one,
        // nothing at all for a script-scope global).
        let free_idents: Vec<String> = free_idents.iter().map(|s| String::from(*s)).collect();
        self.emit_closure_vars(&free_idents);

        // Create arrow function object with captured `this` and captured vars
        self.builder
            .make_arrow_func_obj(func_val, Value::Primitive(Primitive::Undefined))
    }

    fn lower_function_expr(&mut self, func: &Function<'_>) -> Value {
        // An anonymous function expression has an **empty** name: ES 15.2.3
        // creates it with `""`, and only a later `SetFunctionName` (inferred from
        // the binding it lands in) gives it one. `None` is what the signature
        // carries for that — `CodeBlock::name` turns it back into `""`, because the
        // `name` property must be `""`, not a placeholder like `<anonymous>`.
        let name = func.id.as_ref().map(|id| id.name.to_string());

        if let Some(body) = &func.body {
            let captured = self.free_idents_of_function(&func.params, body);
            let func_val = self.lower_function_inner(
                name,
                &func.params,
                body,
                None,
                false,
                &captured,
                false,
                &[],
                func.generator,
                func.r#async,
                false,
                Some(self.source_slice(func.span.start, func.span.end)),
            );
            self.emit_closure_vars(&captured);
            self.builder.make_func_obj(func_val)
        } else {
            Value::Primitive(Primitive::Null)
        }
    }

    fn lower_sequence(&mut self, seq: &SequenceExpression<'_>) -> Value {
        let mut result = Value::Primitive(Primitive::Null);
        for expr in &seq.expressions {
            result = self.lower_expression(expr);
        }
        result
    }

    /// A regex literal: build the object from its source text and flags.
    ///
    /// `/a+/gi` and `new RegExp("a+", "gi")` produce the same thing; the literal
    /// just carries both pieces at compile time.
    fn lower_regexp_literal(
        &mut self,
        lit: &oxc_ast::ast::RegExpLiteral<'_>,
    ) -> Value {
        let dst = self.builder.alloc();
        let source = self.make_name_constant(&lit.regex.pattern.text.as_str().to_string());
        let flags = self.make_name_constant(&lit.regex.flags.to_string());
        self.builder.make_regexp(dst, source, flags);
        dst
    }

    fn lower_template_literal(&mut self, tpl: &TemplateLiteral<'_>) -> Value {
        // Interleave cooked quasis with ToString'd expressions:
        //   `a${x}b` → "a" ++ ToString(x) ++ "b"
        // ToString (not Addx) is required: with plain Addx, two leading
        // numbers would add arithmetically instead of concatenating.
        let mut result: Option<Value> = None;

        for (i, quasi) in tpl.quasis.iter().enumerate() {
            let cooked = quasi.value.cooked.as_ref().map(|s| s.as_str()).unwrap_or("");
            if !cooked.is_empty() {
                let part = self.builder.load_constant(cooked.into());
                result = Some(match result {
                    None => part,
                    Some(prev) => self.builder.binop(Opcode::Addx, prev, part),
                });
            }

            if let Some(expr) = tpl.expressions.get(i) {
                let value = self.lower_expression(expr);
                let part = self.builder.to_string(value);
                result = Some(match result {
                    None => part,
                    Some(prev) => self.builder.binop(Opcode::Addx, prev, part),
                });
            }
        }

        result.unwrap_or(Value::Primitive(Primitive::Undefined))
    }

    /// ES 12.3.7 `TaggedTemplate`: `` tag`a${x}b` ``.
    ///
    /// Expands to `tag(strings, x, …)` where `strings` is the *template object*:
    /// an array of the cooked quasis carrying a `raw` array of the raw ones
    /// (`{ writable: false, enumerable: false, configurable: false }`, per
    /// `GetTemplateObject`). The engine had no arm for this expression at all,
    /// so it fell through the catch-all and compiled to `null` — which is why
    /// `String.raw` existed as a built-in while `` String.raw`a\nb` `` answered
    /// `null`.
    ///
    /// Order matters and is observable: the tag reference is evaluated first,
    /// then the template object, then the substitutions left to right, then the
    /// call (ES 12.3.7.1).
    fn lower_tagged_template(&mut self, tagged: &TaggedTemplateExpression<'_>) -> Value {
        // 1. The tag. A *member* tag keeps its base: `obj.m`…`` calls `m` with
        //    `this === obj` (ES 12.3.7.1 `EvaluateCall`).
        let mut tag_func: Option<Value> = None;
        let mut receiver: Option<Value> = None;
        let mut key: Option<MemberKey> = None;
        match &tagged.tag {
            Expression::StaticMemberExpression(member) => {
                receiver = Some(self.lower_expression(&member.object));
                key = Some(MemberKey::Static(member.property.name.to_string()));
            }
            Expression::ComputedMemberExpression(member) => {
                receiver = Some(self.lower_expression(&member.object));
                let computed = self.lower_expression(&member.expression);
                key = Some(MemberKey::Dynamic(computed));
            }
            other => tag_func = Some(self.lower_expression(other)),
        }

        // 2. The template object. `GetTemplateObject` is **per call site** —
        //    every evaluation of this site must see the *same* frozen object —
        //    so the strings are registered as a module-level table entry and the
        //    VM caches the object on first use.
        let mut site = crate::bytecode::TemplateSite {
            cooked: Vec::with_capacity(tagged.quasi.quasis.len()),
            raw: Vec::with_capacity(tagged.quasi.quasis.len()),
        };
        for quasi in &tagged.quasi.quasis {
            // `cooked` is `None` for an invalid escape sequence — ES 2018 made
            // those legal in a tagged template, and the hole is the point.
            site.cooked
                .push(quasi.value.cooked.as_ref().map(|s| s.to_string()));
            site.raw.push(quasi.value.raw.to_string());
        }
        let site = self.builder.module_mut().declare_template(site);
        let strings = self.builder.make_template(site);

        // 3. Substitutions, left to right, then the call.
        let mut args = vec![strings];
        for expr in &tagged.quasi.expressions {
            args.push(self.lower_expression(expr));
        }

        if let (Some(object), Some(key)) = (receiver, key) {
            return match key {
                MemberKey::Static(name) => self.builder.call_property(object, &name, args),
                MemberKey::Dynamic(computed) => {
                    self.builder.call_property_dynamic(object, computed, args)
                }
            };
        }
        let func = tag_func.unwrap_or(Value::Primitive(Primitive::Undefined));
        self.builder.make_call(func, args)
    }

    // ──────────────────────── Function Lowering ────────────────────────

    /// Collect a function declaration for hoisting (returns name and function value).
    fn collect_function_declaration(&mut self, func: &Function<'_>) -> Option<(String, Value)> {
        let name = func
            .id
            .as_ref()
            .map(|id| id.name.to_string())
            .unwrap_or_else(|| "<anonymous>".to_string());

        if let Some(body) = &func.body {
            // A hoisted `function` cannot be handled by the snapshot capture
            // model: its object is created before the enclosing body runs, so a
            // snapshot would freeze the pre-declaration (hoisted) value of every
            // outer binding. It needs the shared-cell model — which is what the
            // captures below give it (`ClosureVar` hands over the *cell*).
            // At script scope this runs *before* the entry block exists (the
            // script's first pass), so nothing can be emitted here — and nothing
            // needs to be: script-scope bindings are shared through the script
            // record / global object, so a hoisted script-level function has no
            // cells to capture anyway.
            if self.is_script {
                let func_id_val = self.lower_function_inner(
                    Some(name.clone()),
                    &func.params,
                    body,
                    None,
                    false,
                    &[],
                    false,
                    &[],
                    func.generator,
                    func.r#async,
                    false,
                    Some(self.source_slice(func.span.start, func.span.end)),
                );
                return Some((name, func_id_val));
            }
            let captured = self.free_idents_of_function(&func.params, body);
            let func_id_val = self.lower_function_inner(
                Some(name.clone()),
                &func.params,
                body,
                None,
                false,
                &captured,
                false,
                &[],
                func.generator,
                func.r#async,
                false,
                Some(self.source_slice(func.span.start, func.span.end)),
            );
            self.emit_closure_vars(&captured);
            Some((name, self.builder.make_func_obj(func_id_val)))
        } else {
            None
        }
    }

    /// Lower a function into a new IrFunction and return its Value.
    /// For arrow functions:
    /// - `captured_this` contains the lexically captured `this` value
    /// - `auto_return` indicates if the body is an expression that should be auto-returned
    /// - `captured_names` lists variable names captured by closure — these will be excluded from
    ///   the inner function's symbol table so they resolve via LoadEnv at runtime
    fn lower_function_inner(
        &mut self,
        name: Option<String>,
        formal_params: &FormalParameters<'_>,
        body: &FunctionBody<'_>,
        captured_this: Option<Value>,
        auto_return: bool,
        captured_names: &[String],
        is_arrow: bool,
        instance_fields: &[&PropertyDefinition<'_>],
        is_generator: bool,
        is_async: bool,
        is_derived_ctor: bool,
        source: Option<String>,
    ) -> Value {
        // During hoisting, there may be no current block yet
        let curr = self.builder.try_current_block();
        // `...rest` lives outside `items` in the AST, so the lowering uses this
        // slice for the declared parameters and handles the rest element once,
        // after them.
        let params = &formal_params.items[..];

        let sig_params: Vec<FuncParam> = params
            .iter()
            .map(|p| FuncParam::new(self.binding_pattern_name(&p.pattern)))
            .collect();
        // `fn.length` counts only the leading parameters without an initializer
        // (`function f(a, b = 1, c)` has length 1). Rest parameters live in
        // `FormalParameters::rest`, so they are not part of `params` at all.
        let arity = params
            .iter()
            .take_while(|p| {
                p.initializer.is_none()
                    && !matches!(p.pattern, BindingPattern::AssignmentPattern(_))
            })
            .count();
        let func_sig = FuncSignature::with_arity(name.clone(), sig_params, arity);
        let func_sig = if is_generator {
            func_sig.as_generator()
        } else {
            func_sig
        };
        let func_sig = if is_async {
            func_sig.as_async()
        } else {
            func_sig
        };
        let func_sig = if is_derived_ctor {
            func_sig.as_derived_ctor()
        } else {
            func_sig
        };
        let func_strict = self.strict
            || body
                .directives
                .iter()
                .any(|d| d.expression.value.as_str() == "use strict");
        let mut func_sig = FuncSignature {
            source,
            is_strict: func_strict,
            ..func_sig
        };
        if let Some((span, is_method)) = self.pending_function_source.take() {
            let raw = self.source_slice(span.start, span.end);
            let mut text = raw.trim_start();
            if let Some(rest) = text.strip_prefix("static") {
                text = rest.trim_start();
                while let Some(after) = text.strip_prefix("/*").and_then(|s| s.find("*/").map(|e| &s[e + 2..])) {
                    text = after.trim_start();
                }
            }
            func_sig.source = Some(text.to_string());
            func_sig.is_method = is_method;
        }
        let func_id = self.builder.module_mut().declare_function(func_sig.clone());

        let mut func = IrFunction::new(func_id, func_sig);

        let symbols = self.nested_function_symbols(captured_names);

        let mut func_builder = FunctionBuilder::new(self.builder.module_mut(), &mut func);
        let mut func_lower = JSASTLower::new(&mut func_builder, symbols, std::rc::Rc::clone(&self.bindings), self.source);

        // Set up arrow function this capture if provided
        func_lower.arrow_this_var = captured_this;
        func_lower.strict = func_strict;

        let entry = func_lower.create_block(name.clone().unwrap_or_else(|| "<fn>".to_string()));
        func_lower.builder.set_entry(entry);
        func_lower.builder.switch_to_block(entry);

        // Which of this function's own bindings a nested function captures.
        // Decided before anything is emitted: the cells have to exist before
        // the parameter binding writes them and before any hoisted declaration
        // creates a closure that looks them up.
        func_lower.prepare_captured_locals(formal_params, body, name.as_deref());
        func_lower.emit_captured_cells();

        // `arguments` 必须在**参数默认值之前**建好：ES 10.2.11 的
        // `FunctionDeclarationInstantiation` 先 `CreateUnmappedArgumentsObject`
        // 并 `CreateMutableBinding("arguments")`，之后才
        // `IteratorBindingInitialization` 求值默认值。所以
        // `function f(a = arguments[0]) {}` 里 `arguments` 是可用的
        // （`params-dflt-ref-arguments` 一族，14 条）。
        //
        // 它同样要**急切**绑定（不是首次使用时）：嵌套箭头函数克隆这份符号表，
        // 靠它词法解析 `arguments`。
        if !is_arrow {
            let args_val = func_lower.builder.arguments_object();
            if func_lower.is_captured_local("arguments") {
                // A nested function reads `arguments` through the cell, so the
                // object is stored there; the register is a placeholder.
                let arguments_id = func_lower.binding_id("arguments");
                func_lower.builder.init_lexical_name(arguments_id, args_val);
                let dst = func_lower.builder.alloc();
                func_lower
                    .symbols
                    .insert("arguments".to_string(), Variable::new(dst));
            } else {
                func_lower
                    .symbols
                    .insert("arguments".to_string(), Variable::new(args_val));
            }
        }

        // Load arguments and bind parameters. A parameter with an initializer
        // (default value) gets an `undefined` check: the initializer runs only
        // when the argument was not passed (or was passed as `undefined`).
        // Initializers may reference earlier parameters, so bindings happen in
        // declaration order before each initializer is lowered.
        for (idx, param) in params.iter().enumerate() {
            let arg = func_lower.builder.load_arg(idx);
            let param_name = func_lower.binding_pattern_name(&param.pattern);
            // A captured parameter lives in its cell: the argument register is
            // only the delivery vehicle, so the value is copied into the cell
            // once (after the default, if any) and the symbol table keeps a
            // placeholder register that nothing reads.
            let param_cell = func_lower.is_captured_local(&param_name);

            if let BindingPattern::BindingIdentifier(_) = &param.pattern
                && !param_cell
            {
                // ES FunctionDeclarationInstantiation：默认值在自己的初始化器
                // 里读同名形参是 TDZ（`function f(x = x) {}` 调用时 ReferenceError）。
                // 有默认值的形参先以未初始化绑定入表，默认值求完再标记初始化。
                let var = if param.initializer.is_some() {
                    Variable::uninitialized(arg)
                } else {
                    Variable::new(arg)
                };
                func_lower.symbols.insert(param_name.clone(), var);
            }

            if let Some(init) = &param.initializer {
                let undefined = Value::Primitive(Primitive::Undefined);
                let is_undef = func_lower
                    .builder
                    .binop(Opcode::StrictEqual, arg, undefined);
                let default_blk = func_lower.create_block("param_default");
                let merge_blk = func_lower.create_block("param_merge");
                func_lower.builder.br_if(is_undef, default_blk, merge_blk);

                func_lower.builder.switch_to_block(default_blk);
                // `function f(x = function () {}) {}` names the function `x`.
                let hint = func_lower.name_hint(pattern_hint_name(&param.pattern));
                func_lower.in_param_default = true;
                let default_val = func_lower.lower_expression_named(init, hint);
                func_lower.in_param_default = false;
                if param_cell {
                    let id = func_lower.binding_id(&param_name);
                    func_lower.builder.store_env(id, default_val);
                } else {
                    func_lower.builder.assign(arg, default_val);
                }
                func_lower.builder.jump(merge_blk);

                func_lower.builder.switch_to_block(merge_blk);
            }

            if param_cell {
                let id = func_lower.binding_id(&param_name);
                func_lower.builder.init_lexical_name(id, arg);
                func_lower
                    .symbols
                    .insert(param_name, Variable::new(func_lower.builder.alloc()));
            } else if param.initializer.is_some() {
                // 默认值（或无默认值的实参路径）已经写入 arg 寄存器，TDZ 结束。
                func_lower.symbols.mark_initialized(&param_name);
            }

            // Destructuring parameter (`function f([a, b]) {}`): bind after
            // the default-value prologue so defaults feed into the pattern.
            if !matches!(&param.pattern, BindingPattern::BindingIdentifier(_)) {
                func_lower.bind_pattern(&param.pattern, arg, false);
            }
        }

        // `...rest` (ES 14.1 `BindingRestElement`): an array of the arguments
        // from `params.len()` on. Unlike every other parameter it is *never*
        // absent — `f()` still binds `rest` to `[]` — and its target may itself
        // be a pattern (`function f(...[a, b])`).
        if let Some(rest) = formal_params.rest.as_deref() {
            let rest_args = func_lower.builder.make_rest(params.len());
            func_lower.bind_pattern(&rest.rest.argument, rest_args, false);
        }

        // A generator binds its parameters — and builds `arguments` — when it is
        // *called*, so everything up to here is the prologue the VM runs eagerly.
        // The barrier marks its end: the frame parks there and the first `next()`
        // continues right after it. Declarations and the body stay deferred.
        if is_generator {
            func_lower.builder.prologue_end();
        }

        // `var` bindings of this function, hoisted out of every nested block.
        func_lower.hoist_var_bindings(&body.statements);
        // The function scope's own `let`/`const`, in their dead zone until their
        // declaration is evaluated.
        func_lower.hoist_lexical_bindings(&body.statements, false);

        // First pass: collect nested function declarations for hoisting
        let mut hoisted_funcs: Vec<(String, Value)> = Vec::new();
        for stmt in &body.statements {
            if let Statement::FunctionDeclaration(nested_func) = stmt {
                let func_val = func_lower.collect_function_declaration(nested_func);
                if let Some((inner_name, val)) = func_val {
                    hoisted_funcs.push((inner_name, val));
                }
            }
        }
        // Assign hoisted nested functions to this function's symbol table
        for (inner_name, func_val) in &hoisted_funcs {
            let dst = func_lower.builder.alloc();
            // `collect_function_declaration` 已在函数作用域物化过，这里直接用对象。
            // A hoisted declaration a nested function captures is reachable
            // through its cell, and it is bound *before* the body runs — the
            // closure reads the cell whenever it is finally called.
            if func_lower.is_captured_local(inner_name) {
                let id = func_lower.binding_id(inner_name);
                func_lower.builder.init_lexical_name(id, *func_val);
            } else {
                func_lower.builder.assign(dst, *func_val);
            }
            func_lower
                .symbols
                .insert(inner_name.clone(), Variable::new(dst));
        }

        // Register the function's own name for recursion
        if let Some(ref func_name) = name {
            // 自引用必须是本次调用的函数对象本身：每入口重新 MakeFuncObj 会让
            // `new F()` 里的 `this instanceof F` 因原型对象不同而变成 false。
            let func_obj = func_lower.builder.load_current_function();
            let dst = func_lower.builder.alloc();
            if func_lower.is_captured_local(func_name) {
                let id = func_lower.binding_id(func_name);
                func_lower.builder.init_lexical_name(id, func_obj);
            } else {
                func_lower.builder.assign(dst, func_obj);
            }
            func_lower
                .symbols
                .insert(func_name.clone(), Variable::new(dst));
        }

        // Instance fields (`x = 1` in a class body) are initialized before the
        // constructor body runs — but a *derived* class's fields may not touch
        // `this` until `super()` has run, so there they are emitted at the super
        // call instead (see `statement_calls_super`).
        if !is_derived_ctor {
            func_lower.emit_instance_field_inits(instance_fields);
        }

        // Lower body statements (skip nested function declarations, already hoisted)
        if auto_return && body.statements.len() == 1 {
            // For arrow functions with expression body: () => expr
            // The body contains a single ExpressionStatement, return its value
            if let Statement::ExpressionStatement(expr_stmt) = &body.statements[0] {
                let result = func_lower.lower_expression(&expr_stmt.expression);
                func_lower.builder.return_(Some(result));
            } else {
                // Should not happen, but handle gracefully
                for stmt in &body.statements {
                    func_lower.lower_statement(stmt);
                }
                if !func_lower.current_block_is_terminated() {
                    func_lower.builder.return_(None);
                }
            }
        } else {
            for stmt in &body.statements {
                if matches!(stmt, Statement::FunctionDeclaration(_)) {
                    continue;
                }
                func_lower.lower_statement(stmt);
                // ES `InitializeInstanceElements` runs as soon as `super()`
                // returns: that is the only point where a derived class's fields
                // may be installed.
                if is_derived_ctor && statement_calls_super(stmt) {
                    func_lower.emit_instance_field_inits(instance_fields);
                }
            }

            // Ensure function has a return
            if !func_lower.current_block_is_terminated() {
                func_lower.builder.return_(None);
            }
        }
        func_lower
            .builder
            .seal_block(func_lower.builder.current_block());

        self.builder.module_mut().define_function(func_id, func);

        // Restore builder to the current block (if one existed before)
        if let Some(block) = curr {
            self.builder.switch_to_block(block);
        }

        Value::FuncRef(func_id)
    }

    // ──────────────────────── Helpers ────────────────────────

    fn lower_argument_expr(&mut self, arg: &Argument<'_>) -> Value {
        if let Argument::SpreadElement(spread) = arg {
            return self.lower_expression(&spread.argument);
        }
        // Argument inherits Expression variants; use as_expression()
        match arg.as_expression() {
            Some(expr) => self.lower_expression(expr),
            None => {
                log::warn!("unhandled argument type: {:?}", arg);
                Value::Primitive(Primitive::Null)
            }
        }
    }

    fn lower_expression_or_null(&mut self, elem: &ArrayExpressionElement<'_>) -> Value {
        if let ArrayExpressionElement::SpreadElement(spread) = elem {
            return self.lower_expression(&spread.argument);
        }
        // ArrayExpressionElement inherits Expression variants; use as_expression()
        match elem.as_expression() {
            Some(expr) => self.lower_expression(expr),
            None => {
                log::warn!("unhandled array element: {:?}", elem);
                Value::Primitive(Primitive::Null)
            }
        }
    }

    fn binding_pattern_name(&self, pat: &BindingPattern<'_>) -> String {
        match pat {
            BindingPattern::BindingIdentifier(id) => id.name.to_string(),
            _ => {
                log::warn!("destructuring patterns not yet supported");
                "<destructured>".to_string()
            }
        }
    }

    // ----------------------- Destructuring -----------------------

    /// Bind a destructuring `pattern` to an already-evaluated `value`.
    ///
    /// Array patterns iterate their source (iterator protocol); object
    /// patterns read properties; `AssignmentPattern` nodes supply defaults
    /// via an `undefined` check. Leaf identifiers become locals, and -- when
    /// `publish_global` is set -- are also published to the global
    /// environment (script-scope declarations).
    fn bind_pattern(&mut self, pattern: &BindingPattern<'_>, value: Value, publish_global: bool) {
        match pattern {
            BindingPattern::BindingIdentifier(id) => {
                let name = id.name.as_str();
                if self.is_captured_local(name) {
                    // Captured local: bind first (at whatever scope this
                    // declaration belongs to), then let `store_binding` decide —
                    // a function-scope binding writes the cell, a block-scoped
                    // one writes its own register.
                    let dst = self.builder.alloc();
                    self.insert_binding(name, Variable::new(dst));
                    self.init_binding(name, value.clone());
                } else {
                    self.insert_binding(name, Variable::new(value));
                }
                if publish_global && self.publishes_as_global() {
                    // Through `define_global`, not a raw store: a script-scope
                    // `let`/`const` bound by a *pattern* (`const [x] = [1]`) is
                    // initialized here, and initialization is the one write that
                    // may end the binding's dead zone.
                    self.define_global(name, value.clone());
                }
            }
            BindingPattern::AssignmentPattern(ap) => {
                let result = self.builder.alloc();
                self.builder.assign(result, value.clone());
                let undefined = Value::Primitive(Primitive::Undefined);
                let is_undef = self
                    .builder
                    .binop(Opcode::StrictEqual, result.clone(), undefined);
                let hint = self.name_hint(pattern_hint_name(&ap.left));
                let default_val = self.eval_default_on(&[is_undef], &ap.right, result.clone(), hint);
                self.bind_pattern(&ap.left, default_val, publish_global);
            }
            BindingPattern::ObjectPattern(op) => {
                // ES 8.5.2 `DestructuringAssignmentEvaluation` for
                // `ObjectAssignmentPattern` starts with
                // `? RequireObjectCoercible(value)`, before any property is
                // read. The check has to be unconditional: an *empty* pattern
                // (`{} = null`) reads nothing, so without it there is nothing
                // left to notice the nullish source.
                self.builder.require_object_coercible(value.clone());
                let mut consumed: Vec<Value> = Vec::new();
                for prop in &op.properties {
                    let (key_value, key_name, computed) =
                        self.lower_binding_property_key(&prop.key, prop.computed);
                    consumed.push(key_value.clone());

                    let prop_val = if computed {
                        self.builder.index_get(value.clone(), key_value)
                    } else {
                        self.builder
                            .get_property(value.clone(), key_name.unwrap_or_default().as_str())
                    };
                    self.bind_pattern(&prop.value, prop_val, publish_global);
                }

                if let Some(rest) = &op.rest {
                    let rest_obj = self.builder.make_object();
                    self.emit_rest_object(rest_obj, value.clone(), consumed);
                    self.bind_pattern(&rest.argument, rest_obj, publish_global);
                }
            }
            BindingPattern::ArrayPattern(ap) => {
                let it = self.builder.make_iterator(value);
                self.builder.dstr_iter_open(it);

                // `has_next` of the last element stepped. ES 8.5.1 closes the
                // iterator when the pattern stops before the source is
                // exhausted, and `IteratorClose` itself validates what
                // `return()` answers.
                let mut last_has_next: Option<Value> = None;
                for element in &ap.elements {
                    match element {
                        // Elision hole: step the iterator, discard the value.
                        None => {
                            let (_, has_next) = self.builder.iterate_next(it);
                            last_has_next = Some(has_next);
                        }
                        Some(pat) => {
                            let (item, has_next) = self.builder.iterate_next(it);
                            last_has_next = Some(has_next.clone());
                            self.bind_array_element_pattern(pat, item, has_next, publish_global);
                        }
                    }
                }

                if let Some(rest) = &ap.rest {
                    // The rest element drains the iterator, so there is nothing
                    // left to close.
                    let rest_arr = self.builder.make_array();
                    self.emit_rest_collect(rest_arr, it);
                    self.bind_pattern(&rest.argument, rest_arr, publish_global);
                    self.builder.dstr_iter_close(it);
                } else if let Some(has_next) = last_has_next {
                    // Drop the abrupt-completion registration *before* calling
                    // `return()`: if that call throws, it is already the close.
                    self.builder.dstr_iter_close(it);
                    self.emit_iterator_close_if(has_next, it);
                } else {
                    // Empty array pattern: no `IterateNext` happened, but the
                    // source still owes an unconditional `IteratorClose`.
                    self.builder.dstr_iter_close(it);
                    self.builder.iterator_close(it);
                }
            }
            _ => {
                log::warn!("unsupported binding pattern in destructuring");
            }
        }
    }

    /// `if (cond) IteratorClose(it)` — an array pattern that stops early owes
    /// the source an `IteratorClose` (ES 8.5.1), but only then.
    fn emit_iterator_close_if(&mut self, cond: Value, it: Value) {
        let close_blk = self.create_block("dstr_close");
        let after_blk = self.create_block("dstr_close_after");
        self.builder.br_if(cond, close_blk, after_blk);
        self.builder.switch_to_block(close_blk);
        self.builder.iterator_close(it);
        self.builder.jump(after_blk);
        self.builder.switch_to_block(after_blk);
    }

    /// Bind one element of an array pattern, honouring defaults.
    fn bind_array_element_pattern(
        &mut self,
        pat: &BindingPattern<'_>,
        item: Value,
        has_next: Value,
        publish_global: bool,
    ) {
        match pat {
            BindingPattern::AssignmentPattern(ap) => {
                // `x = default`: take the default when the element is missing
                // (iterator exhausted) or explicitly undefined. The two
                // conditions combine with a bitwise OR on booleans.
                let result = self.builder.alloc();
                self.builder.assign(result, item);
                let undefined = Value::Primitive(Primitive::Undefined);
                let is_undef = self
                    .builder
                    .binop(Opcode::StrictEqual, result.clone(), undefined);
                let no_next = self.builder.unaryop(Opcode::Not, has_next);
                let missing = self.builder.binop(Opcode::BitOr, no_next, is_undef);
                let hint = self.name_hint(pattern_hint_name(&ap.left));
                let default_val =
                    self.eval_default_on(&[missing], &ap.right, result.clone(), hint);
                self.bind_pattern(&ap.left, default_val, publish_global);
            }
            other => self.bind_pattern(other, item, publish_global),
        }
    }

    /// Evaluate `default_expr` when any of `conds` is truthy; return the merged
    /// value (same IR variable on both paths, filled by SSA phi).
    fn eval_default_on(
        &mut self,
        conds: &[Value],
        default_expr: &Expression<'_>,
        result: Value,
        name_hint: Option<Value>,
    ) -> Value {
        let default_blk = self.create_block("destr_default");
        let merge_blk = self.create_block("destr_merge");

        for (i, cond) in conds.iter().enumerate() {
            let is_last = i + 1 == conds.len();
            let false_target = if is_last {
                merge_blk
            } else {
                self.create_block("destr_cond")
            };
            self.builder.br_if(*cond, default_blk, false_target);
            if !is_last {
                self.builder.switch_to_block(false_target);
            }
        }

        self.builder.switch_to_block(default_blk);
        // `[f = function () {}] = []` names the function `f`: the default is a
        // NamedEvaluation site, so the *target* name travels down with it.
        let default_val = self.lower_expression_named(default_expr, name_hint);
        self.builder.assign(result.clone(), default_val);
        self.builder.jump(merge_blk);

        self.builder.switch_to_block(merge_blk);
        result
    }

    /// Evaluate a `BindingProperty` key: returns (runtime key value, static
    /// property name, use index access).
    fn lower_binding_property_key(
        &mut self,
        key: &PropertyKey<'_>,
        computed: bool,
    ) -> (Value, Option<String>, bool) {
        match key {
            PropertyKey::StaticIdentifier(id) => {
                let kv = self.builder.load_constant(crate::bytecode::Constant::String(
                    std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(&id.name)),
                ));
                (kv, Some(id.name.to_string()), false)
            }
            PropertyKey::StringLiteral(lit) => {
                let name = lit.value.to_string();
                let kv = self.builder.load_constant(crate::bytecode::Constant::String(
                    std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(&name)),
                ));
                (kv, Some(name), false)
            }
            PropertyKey::NumericLiteral(lit) => {
                let name = crate::builtins::number_to_string(lit.value);
                let kv = self.builder.load_constant(crate::bytecode::Constant::String(
                    std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(&name)),
                ));
                (kv, Some(name), false)
            }
            _ => {
                let kv = self.lower_property_key_expression(key);
                (kv, None, true || computed)
            }
        }
    }

    /// Lower a computed property key expression.
    fn lower_property_key_expression(&mut self, key: &PropertyKey<'_>) -> Value {
        match key {
            PropertyKey::Identifier(id) => self.lower_identifier(id),
            PropertyKey::StringLiteral(lit) => self.builder.load_constant(
                crate::bytecode::Constant::String(std::sync::Arc::new(
                    crate::vm::wtf8::Wtf8Buf::from_str(&lit.value),
                )),
            ),
            PropertyKey::NumericLiteral(lit) => self.lower_numeric_literal(lit),
            PropertyKey::TemplateLiteral(tpl) => self.lower_template_literal(tpl),
            // A computed key is an arbitrary expression (`[f()]`, `[a + b]`,
            // `[obj]`, …): lower it like any other expression.
            _ => match key.as_expression() {
                Some(expr) => self.lower_expression(expr),
                None => {
                    log::warn!("unsupported computed property key");
                    self.builder
                        .load_constant(crate::bytecode::Constant::String(std::sync::Arc::new(
                            crate::vm::wtf8::Wtf8Buf::from_str(""),
                        )))
                }
            },
        }
    }

    /// `restObj = {}` minus the consumed keys, filled from `value`.
    fn emit_rest_object(&mut self, rest_obj: Value, value: Value, consumed: Vec<Value>) {
        let consumed_arr = self.builder.make_array();
        for k in &consumed {
            self.builder.array_push(consumed_arr, k.clone());
        }

        let obj_fn = self.builder.load_external_variable(self.binding_id("Object"));
        let keys = self
            .builder
            .call_property(obj_fn, "keys", vec![value.clone()]);
        let it = self.builder.make_iterator(keys);

        let cond_blk = self.create_block("rest_cond");
        let body_blk = self.create_block("rest_body");
        let put_blk = self.create_block("rest_put");
        let after_blk = self.create_block("rest_after");

        self.builder.jump(cond_blk);
        self.builder.switch_to_block(cond_blk);
        let (k, has_next) = self.builder.iterate_next(it);
        self.builder.br_if(has_next, body_blk, after_blk);

        self.builder.switch_to_block(body_blk);
        if consumed.is_empty() {
            let v = self.builder.index_get(value.clone(), k.clone());
            self.builder.index_set(rest_obj.clone(), k.clone(), v);
            self.builder.jump(cond_blk);
        } else {
            let taken = self
                .builder
                .call_property(consumed_arr, "includes", vec![k.clone()]);
            // taken -> skip (back to cond); not taken -> put and continue.
            self.builder.br_if(taken, cond_blk, put_blk);
            self.builder.switch_to_block(put_blk);
            let v = self.builder.index_get(value.clone(), k.clone());
            self.builder.index_set(rest_obj.clone(), k.clone(), v);
            self.builder.jump(cond_blk);
        }

        self.builder.switch_to_block(after_blk);
    }

    // ------------------- Destructuring assignment targets -------------------

    /// Bind an assignment target to `value` (`[a, b] = arr`, `({x} = obj)`).
    fn bind_assignment_target(&mut self, target: &AssignmentTarget<'_>, value: Value) {
        match target {
            AssignmentTarget::AssignmentTargetIdentifier(ident) => {
                self.store_into_identifier(ident.name.as_str(), value);
            }
            AssignmentTarget::StaticMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                self.builder
                    .set_property(object, member.property.name.as_str(), value);
            }
            AssignmentTarget::ComputedMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                let index = self.lower_expression(&member.expression);
                self.builder.index_set(object, index, value);
            }
            AssignmentTarget::ArrayAssignmentTarget(target) => {
                self.bind_array_assignment_target(target, value);
            }
            AssignmentTarget::ObjectAssignmentTarget(target) => {
                self.bind_object_assignment_target(target, value);
            }
            _ => {
                log::warn!("unsupported assignment target in destructuring");
            }
        }
    }

    /// `[a, b, ...rest] = value`
    fn bind_array_assignment_target(
        &mut self,
        target: &ArrayAssignmentTarget<'_>,
        value: Value,
    ) {
        let it = self.builder.make_iterator(value);
        self.builder.dstr_iter_open(it);
        // Same obligation as the binding form: an `ArrayAssignmentPattern` that
        // stops before the source is exhausted closes the iterator.
        let mut last_has_next: Option<Value> = None;
        for element in &target.elements {
            match element {
                // Elision hole: step the iterator, discard the value.
                None => {
                    let (_, has_next) = self.builder.iterate_next(it);
                    last_has_next = Some(has_next);
                }
                Some(element) => {
                    let prepared = self.prepare_assignment_ref_maybe(element);
                    let (item, has_next) = self.builder.iterate_next(it);
                    last_has_next = Some(has_next.clone());
                    self.bind_element_maybe_default(element, item, has_next, prepared);
                }
            }
        }
        if let Some(rest) = &target.rest {
            let rest_arr = self.builder.make_array();
            self.emit_rest_collect(rest_arr, it);
            // PutValue for the rest target is not covered by IteratorClose;
            // drop the abrupt-completion registration before writing.
            self.builder.dstr_iter_close(it);
            self.bind_assignment_target(&rest.target, rest_arr);
        } else if let Some(has_next) = last_has_next {
            self.builder.dstr_iter_close(it);
            self.emit_iterator_close_if(has_next, it);
        } else {
            // An empty `[] = value` still calls `iterator.return()`.
            self.builder.dstr_iter_close(it);
            self.builder.iterator_close(it);
        }
    }

    /// `({a, b: target, ...rest} = value)`
    fn bind_object_assignment_target(
        &mut self,
        target: &ObjectAssignmentTarget<'_>,
        value: Value,
    ) {
        // `? RequireObjectCoercible(value)` comes before any property access,
        // and an empty pattern (`{} = null`) accesses none — so the check has to
        // be here rather than implied by the reads.
        self.builder.require_object_coercible(value.clone());
        let mut consumed: Vec<Value> = Vec::new();
        for prop in &target.properties {
            match prop {
                // Shorthand `{a}` — optionally `{a = default}`.
                AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p) => {
                    let name = p.binding.name.to_string();
                    let kv = self.builder.load_constant(crate::bytecode::Constant::String(
                        std::sync::Arc::new(crate::vm::wtf8::Wtf8Buf::from_str(&name)),
                    ));
                    consumed.push(kv);
                    let prop_val = self.builder.get_property(value.clone(), &name);
                    match &p.init {
                        Some(init) => {
                            let result = self.builder.alloc();
                            self.builder.assign(result, prop_val);
                            let undefined = Value::Primitive(Primitive::Undefined);
                            let is_undef = self
                                .builder
                                .binop(Opcode::StrictEqual, result.clone(), undefined);
                            // `{ a = function () {} } = {}` names it `a`.
                            let hint = self.name_hint(Some(name.clone()));
                            let default_val =
                                self.eval_default_on(&[is_undef], init, result.clone(), hint);
                            self.store_into_identifier(&name, default_val);
                        }
                        None => self.store_into_identifier(&name, prop_val),
                    }
                }
                // `{k: target}` (also `{"k": target}` and `{[k]: target}`).
                AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => {
                    let (key_value, key_name, computed) =
                        self.lower_binding_property_key(&p.name, p.computed);
                    consumed.push(key_value.clone());
                    let prop_val = if computed {
                        self.builder.index_get(value.clone(), key_value)
                    } else {
                        self.builder
                            .get_property(value.clone(), key_name.unwrap_or_default().as_str())
                    };
                    match &p.binding {
                        AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => {
                            let result = self.builder.alloc();
                            self.builder.assign(result, prop_val);
                            let undefined = Value::Primitive(Primitive::Undefined);
                            let is_undef = self
                                .builder
                                .binop(Opcode::StrictEqual, result.clone(), undefined);
                            let hint = self.name_hint(target_hint_name(&d.binding));
                            let default_val =
                                self.eval_default_on(&[is_undef], &d.init, result.clone(), hint);
                            self.bind_assignment_target(&d.binding, default_val);
                        }
                        other => self.bind_assignment_target_maybe(other, prop_val),
                    }
                }
            }
        }
        if let Some(rest) = &target.rest {
            let rest_obj = self.builder.make_object();
            self.emit_rest_object(rest_obj, value.clone(), consumed);
            self.bind_assignment_target(&rest.target, rest_obj);
        }
    }

    /// Bind one array element that may carry a default value.
    /// 在 `IterateNext` 之前求值成员赋值目标的 object / index。
    fn prepare_assignment_ref(&mut self, target: &AssignmentTarget<'_>) -> PreparedAssignRef {
        match target {
            AssignmentTarget::StaticMemberExpression(member) => PreparedAssignRef::Static {
                object: self.lower_expression(&member.object),
                name: member.property.name.to_string(),
            },
            AssignmentTarget::ComputedMemberExpression(member) => PreparedAssignRef::Computed {
                object: self.lower_expression(&member.object),
                index: self.lower_expression(&member.expression),
            },
            _ => PreparedAssignRef::None,
        }
    }

    fn prepare_assignment_ref_maybe(
        &mut self,
        element: &AssignmentTargetMaybeDefault<'_>,
    ) -> PreparedAssignRef {
        match element {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => {
                self.prepare_assignment_ref(&d.binding)
            }
            AssignmentTargetMaybeDefault::StaticMemberExpression(member) => {
                PreparedAssignRef::Static {
                    object: self.lower_expression(&member.object),
                    name: member.property.name.to_string(),
                }
            }
            AssignmentTargetMaybeDefault::ComputedMemberExpression(member) => {
                PreparedAssignRef::Computed {
                    object: self.lower_expression(&member.object),
                    index: self.lower_expression(&member.expression),
                }
            }
            _ => PreparedAssignRef::None,
        }
    }

    fn bind_assignment_target_prepared(
        &mut self,
        target: &AssignmentTarget<'_>,
        value: Value,
        prepared: PreparedAssignRef,
    ) {
        match prepared {
            PreparedAssignRef::Static { object, name }
                if matches!(target, AssignmentTarget::StaticMemberExpression(_)) =>
            {
                self.builder.set_property(object, &name, value);
            }
            PreparedAssignRef::Computed { object, index }
                if matches!(target, AssignmentTarget::ComputedMemberExpression(_)) =>
            {
                self.builder.index_set(object, index, value);
            }
            _ => self.bind_assignment_target(target, value),
        }
    }

    fn bind_element_maybe_default(
        &mut self,
        element: &AssignmentTargetMaybeDefault<'_>,
        item: Value,
        has_next: Value,
        prepared: PreparedAssignRef,
    ) {
        match element {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => {
                // Default when the element is missing or explicitly undefined.
                let result = self.builder.alloc();
                self.builder.assign(result, item);
                let undefined = Value::Primitive(Primitive::Undefined);
                let is_undef = self
                    .builder
                    .binop(Opcode::StrictEqual, result.clone(), undefined);
                let no_next = self.builder.unaryop(Opcode::Not, has_next);
                let missing = self.builder.binop(Opcode::BitOr, no_next, is_undef);
                let hint = self.name_hint(target_hint_name(&d.binding));
                let default_val =
                    self.eval_default_on(&[missing], &d.init, result.clone(), hint);
                self.bind_assignment_target_prepared(&d.binding, default_val, prepared);
            }
            other => match prepared {
                PreparedAssignRef::Static { object, name } => {
                    self.builder.set_property(object, &name, item);
                }
                PreparedAssignRef::Computed { object, index } => {
                    self.builder.index_set(object, index, item);
                }
                PreparedAssignRef::None => self.bind_assignment_target_maybe(other, item),
            },
        }
    }

    /// Same as `bind_assignment_target`, for the `MaybeDefault` wrapper.
    fn bind_assignment_target_maybe(
        &mut self,
        target: &AssignmentTargetMaybeDefault<'_>,
        value: Value,
    ) {
        match target {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => {
                let result = self.builder.alloc();
                self.builder.assign(result, value);
                let undefined = Value::Primitive(Primitive::Undefined);
                let is_undef = self
                    .builder
                    .binop(Opcode::StrictEqual, result.clone(), undefined);
                let hint = self.name_hint(target_hint_name(&d.binding));
                let default_val =
                    self.eval_default_on(&[is_undef], &d.init, result.clone(), hint);
                self.bind_assignment_target(&d.binding, default_val);
            }
            AssignmentTargetMaybeDefault::AssignmentTargetIdentifier(ident) => {
                self.store_into_identifier(ident.name.as_str(), value);
            }
            AssignmentTargetMaybeDefault::StaticMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                self.builder
                    .set_property(object, member.property.name.as_str(), value);
            }
            AssignmentTargetMaybeDefault::ComputedMemberExpression(member) => {
                let object = self.lower_expression(&member.object);
                let index = self.lower_expression(&member.expression);
                self.builder.index_set(object, index, value);
            }
            AssignmentTargetMaybeDefault::ArrayAssignmentTarget(target) => {
                self.bind_array_assignment_target(target, value);
            }
            AssignmentTargetMaybeDefault::ObjectAssignmentTarget(target) => {
                self.bind_object_assignment_target(target, value);
            }
            _ => {
                log::warn!("unsupported assignment target in destructuring");
            }
        }
    }

    /// Assign `value` to the identifier `name`, routing through the global
    /// environment when `name` is a script-scope global.
    fn store_into_identifier(&mut self, name: &str, value: Value) {
        if self.global_names.contains(name) {
            self.store_global_name(name, value);
            return;
        }
        match self.symbols.lookup(name) {
            Some(var) if !var.initialized => {
                // Writing into a binding that is still in its dead zone (the
                // `let x;` declared *after* the loop the write happens in) is a
                // `ReferenceError` as well, not a silent assignment.
                self.throw_tdz(name);
            }
            // Destructuring / `for (const x of …)` assignment into an immutable
            // binding: the element value is discarded and the write throws
            // (`for-of/dstr/array-elem-put-const` 一族).
            Some(var) if !var.mutable => {
                let _ = value;
                self.throw_const_assignment(name);
            }
            Some(var) => {
                let slot = var.slot;
                self.builder.assign(slot, value);
                self.sync_global(name, value);
            }
            None => self.store_global_name(name, value),
        }
    }

    /// Copy every own enumerable key of `src` onto `target` (`{...src}`).
    ///
    /// ES 2018 `CopyDataProperties` (7.3.23) step 1: `undefined` and `null`
    /// copy nothing and are **not** an error (`{...null}` is `{}`). `Object.keys`
    /// throws for them, so the guard has to come before the key collection.
    fn emit_object_spread(&mut self, target: Value, src: Value) {
        let null = Value::Primitive(Primitive::Null);
        let undefined = Value::Primitive(Primitive::Undefined);
        let is_null = self
            .builder
            .binop(Opcode::StrictEqual, src.clone(), null);
        let is_undef = self
            .builder
            .binop(Opcode::StrictEqual, src.clone(), undefined);
        let empty_source = self.builder.binop(Opcode::BitOr, is_null, is_undef);

        let keys_blk = self.create_block("ospr_keys");
        let after_blk = self.create_block("ospr_after");
        self.builder.br_if(empty_source, after_blk, keys_blk);

        self.builder.switch_to_block(keys_blk);
        let obj_fn = self.builder.load_external_variable(self.binding_id("Object"));
        let keys = self
            .builder
            .call_property(obj_fn, "keys", vec![src.clone()]);
        let it = self.builder.make_iterator(keys);

        let cond_blk = self.create_block("ospr_cond");
        let body_blk = self.create_block("ospr_body");

        self.builder.jump(cond_blk);
        self.builder.switch_to_block(cond_blk);
        let (k, has_next) = self.builder.iterate_next(it);
        self.builder.br_if(has_next, body_blk, after_blk);

        self.builder.switch_to_block(body_blk);
        let v = self.builder.index_get(src.clone(), k.clone());
        self.builder.index_set(target.clone(), k, v);
        self.builder.jump(cond_blk);

        self.builder.switch_to_block(after_blk);
    }

    /// Collect the remaining iterator elements into `rest_arr`.
    fn emit_rest_collect(&mut self, rest_arr: Value, it: Value) {
        let cond_blk = self.create_block("restcol_cond");
        let body_blk = self.create_block("restcol_body");
        let after_blk = self.create_block("restcol_after");

        self.builder.jump(cond_blk);
        self.builder.switch_to_block(cond_blk);
        let (item, has_next) = self.builder.iterate_next(it);
        self.builder.br_if(has_next, body_blk, after_blk);

        self.builder.switch_to_block(body_blk);
        self.builder.array_push(rest_arr, item);
        self.builder.jump(cond_blk);

        self.builder.switch_to_block(after_blk);
    }

    fn catch_clause_param_name(&self, catch: &CatchClause<'_>) -> String {
        match &catch.param {
            Some(param) => self.binding_pattern_name(&param.pattern),
            None => "<catch>".to_string(),
        }
    }

    fn property_key_to_string(&self, key: &PropertyKey<'_>) -> String {
        match key {
            PropertyKey::StaticIdentifier(id) => id.name.to_string(),
            PropertyKey::StringLiteral(lit) => lit.value.to_string(),
            PropertyKey::NumericLiteral(lit) => lit.value.to_string(),
            _ => {
                log::warn!("computed property key not supported in object literal");
                "<computed>".to_string()
            }
        }
    }

    fn is_builtin_call(&self, expr: &Expression<'_>) -> bool {
        if let Expression::Identifier(ident) = expr {
            matches!(
                ident.name.as_str(),
                "Object"
                    | "Array"
                    | "Error"
                    | "TypeError"
                    | "ReferenceError"
                    | "RangeError"
                    | "Boolean"
                    | "Number"
                    | "String"
                    | "Symbol"
            )
        } else {
            false
        }
    }

    fn create_block(&mut self, label: impl Into<Name>) -> BlockId {
        self.builder.create_block(label.into())
    }

    fn loop_context(&self) -> &LoopContext {
        self.loop_contexts
            .last()
            .expect("break/continue outside loop")
    }

    fn enter_loop_context(&mut self, break_point: BlockId, continue_point: BlockId) {
        self.loop_contexts.push(LoopContext::new(
            break_point,
            continue_point,
            self.seh_depth,
        ));
        // `outer: for (…)`: the label was lowered before the loop existed, so it
        // is claimed here, where the loop's own targets are known. Chained labels
        // (`a: b: for (…)`) all land on the same pair.
        let loop_depth = self.loop_contexts.len();
        for name in std::mem::take(&mut self.pending_labels) {
            self.labels.push(LabelContext {
                name,
                break_point,
                continue_point: Some(continue_point),
                seh_depth: self.seh_depth,
                loop_depth,
            });
        }
    }

    fn leave_loop_context(&mut self) {
        let loop_depth = self.loop_contexts.len();
        self.loop_contexts.pop();
        // Drop the labels this loop bound (they are the innermost ones, and a
        // label registered outside a loop has a smaller `loop_depth`).
        while self
            .labels
            .last()
            .is_some_and(|label| label.loop_depth >= loop_depth)
        {
            self.labels.pop();
        }
    }

    /// Check if the current block already has a terminator instruction.
    fn current_block_is_terminated(&self) -> bool {
        let cfg = self.builder.control_flow_graph();
        if let Some(block_id) = cfg.current_block() {
            if let Some(block) = cfg.get_block(block_id) {
                if let Some(last) = block.instructions().last() {
                    return last.is_terminator();
                }
            }
        }
        false
    }

    fn lower_block_like(&mut self, stmts: &[Statement<'_>]) {
        for stmt in stmts {
            self.lower_statement(stmt);
            if self.current_block_is_terminated() {
                break;
            }
        }
    }

    /// Like `lower_block_like` but returns the value of the last expression statement
    /// in the (linear) sequence, used to propagate block results as expression values.
    fn lower_block_like_with_result(&mut self, stmts: &[Statement<'_>]) -> Option<Value> {
        let mut last_result: Option<Value> = None;
        for stmt in stmts {
            if let Statement::ExpressionStatement(expr_stmt) = stmt {
                last_result = Some(self.lower_expression(&expr_stmt.expression));
            } else {
                self.lower_statement(stmt);
                last_result = None;
            }
            if self.current_block_is_terminated() {
                break;
            }
        }
        last_result
    }

    /// Recursively collect referenced and declared identifiers from a function body.
    /// `referenced` tracks names used in expressions; `declared` tracks names declared locally.
    /// Free identifiers of a function **nested** inside the one being analysed,
    /// merged into `referenced`.
    ///
    /// A fresh `declared` set per boundary is what keeps a deeper function's
    /// locals from polluting the outer name set — with one shared set,
    /// `function f() { var g = function () { var x = 2; return x; }; return () => x; }`
    /// stopped capturing `f`'s `x` because `g`'s declaration of the same name
    /// had already been recorded as "declared".
    fn collect_free_idents_of_nested_function<'b>(
        &self,
        params: &FormalParameters<'b>,
        body: Option<&'b FunctionBody<'b>>,
        referenced: &mut std::collections::HashSet<&'b str>,
    ) {
        let Some(body) = body else { return };
        let mut inner_ref = std::collections::HashSet::new();
        let mut inner_decl = std::collections::HashSet::new();
        for p in &params.items {
            inner_decl.insert(self.binding_pattern_name(&p.pattern));
        }
        if let Some(rest) = params.rest.as_deref() {
            inner_decl.insert(self.binding_pattern_name(&rest.rest.argument));
        }
        self.collect_free_idents_from_body(body, &mut inner_ref, &mut inner_decl, false);
        for name in inner_ref {
            if !inner_decl.contains(name) {
                referenced.insert(name);
            }
        }
    }

    /// References from every function-like part of a class body: method bodies,
    /// accessor bodies, static blocks and field initialisers. Computed *keys*
    /// are deliberately **not** collected — they are evaluated in the enclosing
    /// frame, which reads its own registers directly.
    fn collect_free_idents_of_nested_class<'b>(
        &self,
        class: &'b Class<'b>,
        referenced: &mut std::collections::HashSet<&'b str>,
    ) {
        for element in &class.body.body {
            match element {
                ClassElement::MethodDefinition(method) => {
                    self.collect_free_idents_of_nested_function(
                        &method.value.params,
                        method.value.body.as_deref(),
                        referenced,
                    );
                }
                ClassElement::PropertyDefinition(field) => {
                    if let Some(init) = &field.value {
                        self.collect_free_idents_from_expression(
                            init,
                            referenced,
                            &mut std::collections::HashSet::new(),
                            false,
                        );
                    }
                }
                ClassElement::StaticBlock(block) => {
                    for stmt in &block.body {
                        self.collect_free_idents_from_statement(
                            stmt,
                            referenced,
                            &mut std::collections::HashSet::new(),
                            false,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_free_idents_from_body<'b>(
        &self,
        body: &'b FunctionBody<'b>,
        referenced: &mut std::collections::HashSet<&'b str>,
        declared: &mut std::collections::HashSet<String>,
        nested_only: bool,
    ) {
        for stmt in &body.statements {
            self.collect_free_idents_from_statement(stmt, referenced, declared, nested_only);
        }
    }

    fn collect_free_idents_from_statement<'b>(
        &self,
        stmt: &'b Statement<'b>,
        referenced: &mut std::collections::HashSet<&'b str>,
        declared: &mut std::collections::HashSet<String>,
        nested_only: bool,
    ) {
        match stmt {
            Statement::ExpressionStatement(expr_stmt) => {
                self.collect_free_idents_from_expression(
                    &expr_stmt.expression,
                    referenced,
                    declared,
                    nested_only,
                );
            }
            Statement::ReturnStatement(ret) => {
                if let Some(arg) = &ret.argument {
                    self.collect_free_idents_from_expression(arg, referenced, declared, nested_only);
                }
            }
            Statement::VariableDeclaration(decl) => {
                for d in &decl.declarations {
                    let name = self.binding_pattern_name(&d.id);
                    declared.insert(name);
                    if let Some(init) = &d.init {
                        self.collect_free_idents_from_expression(
                            init, referenced, declared, nested_only,
                        );
                    }
                }
            }
            Statement::BlockStatement(block) => {
                for s in &block.body {
                    self.collect_free_idents_from_statement(s, referenced, declared, nested_only);
                }
            }
            Statement::IfStatement(if_stmt) => {
                self.collect_free_idents_from_expression(
                    &if_stmt.test,
                    referenced,
                    declared,
                    nested_only,
                );
                self.collect_free_idents_from_statement(
                    &if_stmt.consequent,
                    referenced,
                    declared,
                    nested_only,
                );
                if let Some(alt) = &if_stmt.alternate {
                    self.collect_free_idents_from_statement(alt, referenced, declared, nested_only);
                }
            }
            Statement::ForStatement(for_stmt) => {
                if let Some(init) = &for_stmt.init {
                    match init {
                        ForStatementInit::VariableDeclaration(decl) => {
                            for d in &decl.declarations {
                                let name = self.binding_pattern_name(&d.id);
                                declared.insert(name);
                                if let Some(init) = &d.init {
                                    self.collect_free_idents_from_expression(
                                        init, referenced, declared, nested_only,
                                    );
                                }
                            }
                        }
                        _ => {
                            if let Some(expr) = init.as_expression() {
                                self.collect_free_idents_from_expression(
                                    expr, referenced, declared, nested_only,
                                );
                            }
                        }
                    }
                }
                if let Some(test) = &for_stmt.test {
                    self.collect_free_idents_from_expression(test, referenced, declared, nested_only);
                }
                if let Some(update) = &for_stmt.update {
                    self.collect_free_idents_from_expression(
                        update, referenced, declared, nested_only,
                    );
                }
                self.collect_free_idents_from_statement(
                    &for_stmt.body,
                    referenced,
                    declared,
                    nested_only,
                );
            }
            Statement::WhileStatement(while_stmt) => {
                self.collect_free_idents_from_expression(
                    &while_stmt.test,
                    referenced,
                    declared,
                    nested_only,
                );
                self.collect_free_idents_from_statement(
                    &while_stmt.body,
                    referenced,
                    declared,
                    nested_only,
                );
            }
            Statement::ForOfStatement(for_of) => {
                if let ForStatementLeft::VariableDeclaration(decl) = &for_of.left {
                    for d in &decl.declarations {
                        declared.insert(self.binding_pattern_name(&d.id));
                    }
                }
                self.collect_free_idents_from_expression(
                    &for_of.right,
                    referenced,
                    declared,
                    nested_only,
                );
                self.collect_free_idents_from_statement(
                    &for_of.body,
                    referenced,
                    declared,
                    nested_only,
                );
            }
            Statement::ForInStatement(for_in) => {
                if let ForStatementLeft::VariableDeclaration(decl) = &for_in.left {
                    for d in &decl.declarations {
                        declared.insert(self.binding_pattern_name(&d.id));
                    }
                }
                self.collect_free_idents_from_expression(
                    &for_in.right,
                    referenced,
                    declared,
                    nested_only,
                );
                self.collect_free_idents_from_statement(
                    &for_in.body,
                    referenced,
                    declared,
                    nested_only,
                );
            }
            Statement::ThrowStatement(throw) => {
                self.collect_free_idents_from_expression(
                    &throw.argument,
                    referenced,
                    declared,
                    nested_only,
                );
            }
            Statement::TryStatement(try_stmt) => {
                for s in &try_stmt.block.body {
                    self.collect_free_idents_from_statement(s, referenced, declared, nested_only);
                }
                if let Some(handler) = &try_stmt.handler {
                    for s in &handler.body.body {
                        self.collect_free_idents_from_statement(s, referenced, declared, nested_only);
                    }
                }
                if let Some(finalizer) = &try_stmt.finalizer {
                    for s in &finalizer.body {
                        self.collect_free_idents_from_statement(s, referenced, declared, nested_only);
                    }
                }
            }
            Statement::SwitchStatement(switch) => {
                self.collect_free_idents_from_expression(
                    &switch.discriminant,
                    referenced,
                    declared,
                    nested_only,
                );
                for case in &switch.cases {
                    if let Some(test) = &case.test {
                        self.collect_free_idents_from_expression(
                            test, referenced, declared, nested_only,
                        );
                    }
                    for s in &case.consequent {
                        self.collect_free_idents_from_statement(s, referenced, declared, nested_only);
                    }
                }
            }
            Statement::FunctionDeclaration(func) => {
                if let Some(id) = &func.id {
                    declared.insert(id.name.to_string());
                }
                self.collect_free_idents_of_nested_function(&func.params, func.body.as_deref(), referenced);
            }
            Statement::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    declared.insert(id.name.to_string());
                }
                self.collect_free_idents_of_nested_class(class, referenced);
            }
            _ => {}
        }
    }

    /// 写目标里的**子表达式**：`arr[i] = v` 读的是 `arr` 与 `i`，`o.x = v`
    /// 读的是 `o`。
    ///
    /// 以前只认「目标本身就是标识符」（`x = v`），于是
    ///
    /// ```js
    /// var arr = [0, 1];
    /// function f(v) { arr[0] = v; }   // 自由变量集合里没有 arr
    /// ```
    ///
    /// 外层因此不认为 `arr` 被捕获（不建 cell），内层函数继承了外层的**寄存器**
    /// 槽位 —— 写到的是自己的参数/`arguments` 槽：静默不生效，或者
    /// `TypeError: Cannot create property '0' on number`（两个以上参数时）。
    fn collect_free_idents_from_assignment_target<'b>(
        &self,
        target: &'b AssignmentTarget<'b>,
        referenced: &mut std::collections::HashSet<&'b str>,
        declared: &mut std::collections::HashSet<String>,
        nested_only: bool,
    ) {
        match target {
            AssignmentTarget::AssignmentTargetIdentifier(ident) => {
                if !nested_only {
                    referenced.insert(ident.name.as_str());
                }
            }
            AssignmentTarget::StaticMemberExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
            }
            AssignmentTarget::ComputedMemberExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &member.expression, referenced, declared, nested_only,
                );
            }
            AssignmentTarget::PrivateFieldExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
            }
            // `[a, b] = value` / `({ x } = value)`：递归到每个元素与默认值。
            _ => self.collect_free_idents_from_destructuring_target(
                target, referenced, declared, nested_only,
            ),
        }
    }

    /// 解构目标的元素（`AssignmentTarget` 的变体里只可能是这几个）。
    fn collect_free_idents_from_destructuring_target<'b>(
        &self,
        target: &'b AssignmentTarget<'b>,
        referenced: &mut std::collections::HashSet<&'b str>,
        declared: &mut std::collections::HashSet<String>,
        nested_only: bool,
    ) {
        match target {
            AssignmentTarget::ArrayAssignmentTarget(array) => {
                for element in array.elements.iter().flatten() {
                    self.collect_free_idents_from_maybe_default(
                        element, referenced, declared, nested_only,
                    );
                }
                if let Some(rest) = &array.rest {
                    self.collect_free_idents_from_assignment_target(
                        &rest.target, referenced, declared, nested_only,
                    );
                }
            }
            AssignmentTarget::ObjectAssignmentTarget(object) => {
                for property in &object.properties {
                    match property {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p) => {
                            if !nested_only {
                                referenced.insert(p.binding.name.as_str());
                            }
                            if let Some(init) = &p.init {
                                self.collect_free_idents_from_expression(
                                    init, referenced, declared, nested_only,
                                );
                            }
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => {
                            self.collect_free_idents_from_maybe_default(
                                &p.binding, referenced, declared, nested_only,
                            );
                        }
                    }
                }
                if let Some(rest) = &object.rest {
                    self.collect_free_idents_from_assignment_target(
                        &rest.target, referenced, declared, nested_only,
                    );
                }
            }
            _ => {}
        }
    }

    /// `AssignmentTargetMaybeDefault`：带默认值的元素要把 `init` 也算进去。
    fn collect_free_idents_from_maybe_default<'b>(
        &self,
        target: &'b AssignmentTargetMaybeDefault<'b>,
        referenced: &mut std::collections::HashSet<&'b str>,
        declared: &mut std::collections::HashSet<String>,
        nested_only: bool,
    ) {
        match target {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => {
                self.collect_free_idents_from_assignment_target(
                    &d.binding, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &d.init, referenced, declared, nested_only,
                );
            }
            AssignmentTargetMaybeDefault::AssignmentTargetIdentifier(ident) => {
                if !nested_only {
                    referenced.insert(ident.name.as_str());
                }
            }
            AssignmentTargetMaybeDefault::StaticMemberExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
            }
            AssignmentTargetMaybeDefault::ComputedMemberExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &member.expression, referenced, declared, nested_only,
                );
            }
            AssignmentTargetMaybeDefault::PrivateFieldExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
            }
            _ => {}
        }
    }

    /// `SimpleAssignmentTarget`（`++` / `--` 的操作数）：成员表达式的对象与键
    /// 同样是被读的标识符（`arr[i]++`）。
    fn collect_free_idents_from_simple_target<'b>(
        &self,
        target: &'b SimpleAssignmentTarget<'b>,
        referenced: &mut std::collections::HashSet<&'b str>,
        declared: &mut std::collections::HashSet<String>,
        nested_only: bool,
    ) {
        match target {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(ident) => {
                if !nested_only {
                    referenced.insert(ident.name.as_str());
                }
            }
            SimpleAssignmentTarget::StaticMemberExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
            }
            SimpleAssignmentTarget::ComputedMemberExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &member.expression, referenced, declared, nested_only,
                );
            }
            SimpleAssignmentTarget::PrivateFieldExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
            }
            _ => {}
        }
    }

    fn collect_free_idents_from_expression<'b>(
        &self,
        expr: &'b Expression<'b>,
        referenced: &mut std::collections::HashSet<&'b str>,
        declared: &mut std::collections::HashSet<String>,
        nested_only: bool,
    ) {
        match expr {
            Expression::Identifier(ident) => match ident.name.as_str() {
                "undefined" | "NaN" | "Infinity" | "this" => {}
                _ => {
                    if !nested_only {
                        referenced.insert(ident.name.as_str());
                    }
                }
            },
            Expression::BinaryExpression(bin) => {
                self.collect_free_idents_from_expression(
                    &bin.left, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &bin.right, referenced, declared, nested_only,
                );
            }
            Expression::UnaryExpression(unary) => {
                self.collect_free_idents_from_expression(
                    &unary.argument, referenced, declared, nested_only,
                );
            }
            Expression::LogicalExpression(logical) => {
                self.collect_free_idents_from_expression(
                    &logical.left, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &logical.right, referenced, declared, nested_only,
                );
            }
            Expression::AssignmentExpression(assign) => {
                self.collect_free_idents_from_assignment_target(
                    &assign.left, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &assign.right, referenced, declared, nested_only,
                );
            }
            Expression::CallExpression(call) => {
                self.collect_free_idents_from_expression(
                    &call.callee, referenced, declared, nested_only,
                );
                for arg in &call.arguments {
                    if let Some(expr) = arg.as_expression() {
                        self.collect_free_idents_from_expression(expr, referenced, declared, nested_only);
                    }
                }
            }
            Expression::ConditionalExpression(cond) => {
                self.collect_free_idents_from_expression(
                    &cond.test, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &cond.consequent, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &cond.alternate, referenced, declared, nested_only,
                );
            }
            Expression::StaticMemberExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
            }
            Expression::ComputedMemberExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
                self.collect_free_idents_from_expression(
                    &member.expression, referenced, declared, nested_only,
                );
            }
            Expression::PrivateFieldExpression(member) => {
                self.collect_free_idents_from_expression(
                    &member.object, referenced, declared, nested_only,
                );
            }
            Expression::SequenceExpression(seq) => {
                for e in &seq.expressions {
                    self.collect_free_idents_from_expression(e, referenced, declared, nested_only);
                }
            }
            Expression::ParenthesizedExpression(paren) => {
                self.collect_free_idents_from_expression(
                    &paren.expression, referenced, declared, nested_only,
                );
            }
            Expression::TemplateLiteral(tpl) => {
                for exp in &tpl.expressions {
                    self.collect_free_idents_from_expression(exp, referenced, declared, nested_only);
                }
            }
            Expression::UpdateExpression(update) => {
                self.collect_free_idents_from_simple_target(
                    &update.argument, referenced, declared, nested_only,
                );
            }
            Expression::ArrayExpression(arr) => {
                for elem in &arr.elements {
                    if let Some(expr) = elem.as_expression() {
                        self.collect_free_idents_from_expression(expr, referenced, declared, nested_only);
                    }
                }
            }
            Expression::ObjectExpression(obj) => {
                for prop in &obj.properties {
                    if let ObjectPropertyKind::ObjectProperty(p) = prop {
                        self.collect_free_idents_from_expression(
                            &p.value, referenced, declared, nested_only,
                        );
                    }
                }
            }
            Expression::NewExpression(new) => {
                self.collect_free_idents_from_expression(
                    &new.callee, referenced, declared, nested_only,
                );
                for arg in &new.arguments {
                    if let Some(expr) = arg.as_expression() {
                        self.collect_free_idents_from_expression(expr, referenced, declared, nested_only);
                    }
                }
            }
            Expression::ArrowFunctionExpression(arrow) => {
                // Recurse into nested arrow bodies so outer arrows can discover
                // variables that need capturing (e.g. `(y) => (z) => x + y + z`).
                // Fresh `declared` set at the boundary, like every other nested
                // function: the inner arrow's own parameters are its own.
                let mut inner_ref = std::collections::HashSet::new();
                let mut inner_decl = std::collections::HashSet::new();
                for p in &arrow.params.items {
                    inner_decl.insert(self.binding_pattern_name(&p.pattern));
                }
                for stmt in &arrow.body.statements {
                    self.collect_free_idents_from_statement(
                        stmt, &mut inner_ref, &mut inner_decl, false,
                    );
                }
                for name in inner_ref {
                    if !inner_decl.contains(name) {
                        referenced.insert(name);
                    }
                }
            }
            Expression::FunctionExpression(func) => {
                if let Some(body) = &func.body {
                    self.collect_free_idents_of_nested_function(
                        &func.params,
                        Some(&**body),
                        referenced,
                    );
                }
            }
            Expression::ClassExpression(class) => {
                self.collect_free_idents_of_nested_class(class, referenced);
            }
            // `yield x` / `yield* x`: the operand is an ordinary reference, and
            // missing this arm is how a generator body looked capture-free.
            Expression::YieldExpression(yield_expr) => {
                if let Some(arg) = &yield_expr.argument {
                    self.collect_free_idents_from_expression(arg, referenced, declared, nested_only);
                }
            }
            Expression::AwaitExpression(await_expr) => {
                self.collect_free_idents_from_expression(
                    &await_expr.argument, referenced, declared, nested_only,
                );
            }
            // `tag`..``: the tag and every substitution are references.
            Expression::TaggedTemplateExpression(tagged) => {
                self.collect_free_idents_from_expression(
                    &tagged.tag, referenced, declared, nested_only,
                );
                for expr in &tagged.quasi.expressions {
                    self.collect_free_idents_from_expression(
                        expr, referenced, declared, nested_only,
                    );
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Compiler;
    use crate::vm::{VM, Value};

    /// Helper: compile and run JS code, return the result
    fn eval(js: &str) -> Value {
        let mut compiler = Compiler::new();
        let module = compiler.compile(js).expect("compilation failed");
        let mut vm = VM::new();
        vm.run(&module).expect("runtime error")
    }

    // ──────────────────────── Compilation Pipeline Tests ────────────────────────

    #[test]
    fn test_compile_number_literal() {
        assert_eq!(eval("42;"), Value::Number(42.0));
    }

    #[test]
    fn test_compile_string_literal_directive() {
        // Test that standalone string literals work via directive handling
        assert_eq!(eval("\"hello\";"), Value::string("hello"));
    }

    #[test]
    fn test_compile_string_in_variable() {
        assert_eq!(eval("let x = \"world\"; x;"), Value::string("world"));
    }

    #[test]
    fn test_compile_arithmetic() {
        assert_eq!(eval("2 + 3 * 4;"), Value::Number(14.0));
    }

    #[test]
    fn test_compile_comparison() {
        assert_eq!(eval("5 > 3;"), Value::Bool(true));
        assert_eq!(eval("3 > 5;"), Value::Bool(false));
        assert_eq!(eval("5 == 5;"), Value::Bool(true));
        assert_eq!(eval("5 != 3;"), Value::Bool(true));
    }

    #[test]
    fn test_compile_logical_operators() {
        assert_eq!(eval("let x = true && true; x;"), Value::Bool(true));
        assert_eq!(eval("let x = true && false; x;"), Value::Bool(false));
        assert_eq!(eval("let x = false || true; x;"), Value::Bool(true));
        assert_eq!(eval("let x = false || false; x;"), Value::Bool(false));
    }

    #[test]
    fn test_compile_typeof() {
        assert_eq!(eval("typeof 42;"), Value::string("number"));
        assert_eq!(eval("typeof true;"), Value::string("boolean"));
        assert_eq!(eval("typeof undefined;"), Value::string("undefined"));
        assert_eq!(eval("typeof null;"), Value::string("object"));
        assert_eq!(eval("typeof \"hello\";"), Value::string("string"));
    }

    #[test]
    fn test_compile_unary_operators() {
        assert_eq!(eval("-5;"), Value::Number(-5.0));
        assert_eq!(eval("!true;"), Value::Bool(false));
        assert_eq!(eval("!false;"), Value::Bool(true));
        assert_eq!(eval("void 0;"), Value::Undefined);
    }

    #[test]
    fn test_compile_variable_declaration_and_use() {
        assert_eq!(eval("let x = 10; let y = 20; x + y;"), Value::Number(30.0));
    }

    #[test]
    fn test_compile_variable_assignment() {
        assert_eq!(eval("let x = 1; x = 42; x;"), Value::Number(42.0));
    }

    #[test]
    fn test_compile_compound_assignment() {
        assert_eq!(eval("let x = 10; x += 5; x;"), Value::Number(15.0));
        assert_eq!(eval("let x = 10; x -= 3; x;"), Value::Number(7.0));
        assert_eq!(eval("let x = 10; x *= 2; x;"), Value::Number(20.0));
        assert_eq!(eval("let x = 10; x /= 2; x;"), Value::Number(5.0));
        assert_eq!(eval("let x = 10; x %= 3; x;"), Value::Number(1.0));
    }

    #[test]
    fn test_compile_if_else() {
        // Note: if/else blocks don't return values directly in current implementation
        // Use variable assignment to capture results
        assert_eq!(
            eval("let x; if (true) { x = 1; } else { x = 2; } x;"),
            Value::Number(1.0)
        );
        assert_eq!(
            eval("let x; if (false) { x = 1; } else { x = 2; } x;"),
            Value::Number(2.0)
        );
    }

    #[test]
    fn test_compile_if_without_else() {
        assert_eq!(
            eval("let x = 0; if (true) { x = 42; } x;"),
            Value::Number(42.0)
        );
    }

    #[test]
    fn test_compile_while_loop() {
        assert_eq!(
            eval("let i = 0; let sum = 0; while (i < 5) { sum += i; i++; } sum;"),
            Value::Number(10.0)
        );
    }

    #[test]
    fn test_compile_for_loop() {
        assert_eq!(
            eval("let sum = 0; for (let i = 0; i < 5; i++) { sum += i; } sum;"),
            Value::Number(10.0)
        );
    }

    #[test]
    fn test_compile_break_continue() {
        // break
        assert_eq!(
            eval("let i = 0; while (true) { if (i == 3) break; i++; } i;"),
            Value::Number(3.0)
        );
        // continue
        assert_eq!(
            eval(
                "let sum = 0; for (let i = 0; i < 5; i++) { if (i == 2) continue; sum += i; } sum;"
            ),
            Value::Number(8.0)
        );
    }

    #[test]
    fn test_compile_nested_blocks() {
        assert_eq!(eval("let x = 1; { let x = 2; } x;"), Value::Number(1.0));
    }

    #[test]
    fn test_compile_conditional_expression() {
        assert_eq!(eval("true ? 1 : 2;"), Value::Number(1.0));
        assert_eq!(eval("false ? 1 : 2;"), Value::Number(2.0));
    }

    #[test]
    fn test_compile_sequence_expression() {
        assert_eq!(eval("(1, 2, 3);"), Value::Number(3.0));
    }

    #[test]
    fn test_compile_null_literal() {
        assert_eq!(eval("null;"), Value::Null);
    }

    #[test]
    fn test_compile_boolean_literals() {
        assert_eq!(eval("true;"), Value::Bool(true));
        assert_eq!(eval("false;"), Value::Bool(false));
    }

    #[test]
    fn test_compile_undefined() {
        assert_eq!(eval("undefined;"), Value::Undefined);
    }

    #[test]
    fn test_compile_parenthesized_expression() {
        assert_eq!(eval("(2 + 3) * 4;"), Value::Number(20.0));
    }

    #[test]
    fn test_compile_chained_expressions() {
        assert_eq!(eval("1 + 2 + 3 + 4;"), Value::Number(10.0));
    }

    #[test]
    fn test_compile_precedence() {
        // * has higher precedence than +
        assert_eq!(eval("2 + 3 * 4;"), Value::Number(14.0));
        // parentheses override precedence
        assert_eq!(eval("(2 + 3) * 4;"), Value::Number(20.0));
    }

    #[test]
    fn test_compile_string_concatenation() {
        assert_eq!(
            eval("\"hello\" + \" world\";"),
            Value::string("hello world")
        );
    }

    #[test]
    fn test_compile_string_number_coercion() {
        assert_eq!(
            eval("\"The answer is \" + 42;"),
            Value::string("The answer is 42")
        );
    }
}
