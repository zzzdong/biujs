//! Semantic analyzer for JavaScript AST.
//!
//! Performs semantic checks before lowering to IR:
//! - const variable reassignment detection
//! - `with` rejection (out of scope, and oxc only rejects it under strict)
//! - (future) undefined variable detection
//! - (future) duplicate declaration detection

use oxc_ast::ast::*;
use oxc_span::Span;
use std::collections::HashMap;

use crate::compiler::error::{CompileError, SourceLocation};

/// Variable binding information
#[derive(Debug, Clone, Copy, PartialEq)]
enum BindingKind {
    Let,
    Const,
    Function,
}

/// A scope containing variable bindings
struct Scope {
    bindings: HashMap<String, BindingKind>,
}

impl Scope {
    fn new() -> Self {
        Self {
            bindings: HashMap::new(),
        }
    }

    fn insert(&mut self, name: String, kind: BindingKind) {
        self.bindings.insert(name, kind);
    }

    fn lookup(&self, name: &str) -> Option<BindingKind> {
        self.bindings.get(name).copied()
    }
}

/// Semantic analyzer for JavaScript code
pub struct SemanticAnalyzer {
    scopes: Vec<Scope>,
    errors: Vec<CompileError>,
    /// 当前嵌套的函数体深度。`return` 只允许出现在函数体里（ES 12.9：
    /// `ReturnStatement` 不在 FunctionBody / 箭头函数体 / 方法体里就是
    /// **Early Error**）。oxc 的 parser 与 semantic builder 都不报这一条，
    /// 所以在 lowering 之前补上 —— 否则 `return 1;` 在脚本顶层能跑通。
    function_depth: usize,
}

impl SemanticAnalyzer {
    pub fn new() -> Self {
        Self {
            scopes: vec![Scope::new()],
            errors: Vec::new(),
            function_depth: 0,
        }
    }

    /// Analyze a JavaScript program and return any semantic errors
    pub fn analyze(&mut self, program: &Program<'_>) -> Vec<CompileError> {
        self.visit_program(program);
        std::mem::take(&mut self.errors)
    }

    fn enter_scope(&mut self) {
        self.scopes.push(Scope::new());
    }

    fn leave_scope(&mut self) {
        self.scopes.pop();
    }

    fn lookup_binding(&self, name: &str) -> Option<BindingKind> {
        for scope in self.scopes.iter().rev() {
            if let Some(kind) = scope.lookup(name) {
                return Some(kind);
            }
        }
        None
    }

    fn current_scope(&mut self) -> &mut Scope {
        self.scopes.last_mut().unwrap()
    }

    fn add_error(&mut self, message: impl Into<String>, span: Span) {
        let location = self.span_to_location(span);
        self.errors.push(CompileError::SemanticError {
            message: message.into(),
            location: Some(location),
        });
    }

    fn span_to_location(&self, span: Span) -> SourceLocation {
        // For now, use byte offset as approximation
        SourceLocation::new(1, span.start)
    }

    fn visit_program(&mut self, program: &Program<'_>) {
        for stmt in &program.body {
            self.visit_statement(stmt);
        }
    }

    fn visit_statement(&mut self, stmt: &Statement<'_>) {
        match stmt {
            Statement::BlockStatement(block) => {
                self.enter_scope();
                for stmt in &block.body {
                    self.visit_statement(stmt);
                }
                self.leave_scope();
            }
            Statement::VariableDeclaration(decl) => {
                let kind = match decl.kind {
                    VariableDeclarationKind::Const => BindingKind::Const,
                    VariableDeclarationKind::Let => BindingKind::Let,
                    _ => BindingKind::Let,
                };

                for declarator in &decl.declarations {
                    self.collect_binding_names(&declarator.id, kind);
                    if let Some(init) = &declarator.init {
                        self.visit_expression(init);
                    }
                }
            }
            Statement::FunctionDeclaration(func) => {
                if let Some(id) = &func.id {
                    self.current_scope()
                        .insert(id.name.to_string(), BindingKind::Function);
                }

                self.enter_scope();
                self.function_depth += 1;

                if let Some(body) = &func.body {
                    for stmt in &body.statements {
                        self.visit_statement(stmt);
                    }
                }

                self.function_depth -= 1;
                self.leave_scope();
            }
            Statement::IfStatement(if_stmt) => {
                self.visit_expression(&if_stmt.test);
                self.visit_statement(&if_stmt.consequent);
                if let Some(alt) = &if_stmt.alternate {
                    self.visit_statement(alt);
                }
            }
            Statement::WhileStatement(while_stmt) => {
                self.visit_expression(&while_stmt.test);
                self.visit_statement(&while_stmt.body);
            }
            Statement::DoWhileStatement(do_while) => {
                self.visit_statement(&do_while.body);
                self.visit_expression(&do_while.test);
            }
            Statement::ForStatement(for_stmt) => {
                self.enter_scope();

                if let Some(init) = &for_stmt.init {
                    if let ForStatementInit::VariableDeclaration(decl) = init {
                        let kind = match decl.kind {
                            VariableDeclarationKind::Const => BindingKind::Const,
                            VariableDeclarationKind::Let => BindingKind::Let,
                            _ => BindingKind::Let,
                        };
                        for declarator in &decl.declarations {
                            self.collect_binding_names(&declarator.id, kind);
                            if let Some(init) = &declarator.init {
                                self.visit_expression(init);
                            }
                        }
                    }
                }

                if let Some(test) = &for_stmt.test {
                    self.visit_expression(test);
                }
                if let Some(update) = &for_stmt.update {
                    self.visit_expression(update);
                }

                self.visit_statement(&for_stmt.body);
                self.leave_scope();
            }
            Statement::ForOfStatement(for_of) => {
                // `for await (…)` 是 ES2018+，本项目只承诺 ES2015。以前 lowering
                // 只打一条 warn 就当普通 `for-of` 跑，属于静默降级（P2 §2.3）：
                // 语法看对了，语义却悄悄不同。改成编译期拒绝。
                if for_of.r#await {
                    self.add_error(
                        "SyntaxError: 'for await' is not supported (ES2018+)",
                        for_of.span,
                    );
                }
                self.visit_expression(&for_of.right);
                self.visit_statement(&for_of.body);
            }
            Statement::TryStatement(try_stmt) => {
                // Try block
                self.enter_scope();
                for stmt in &try_stmt.block.body {
                    self.visit_statement(stmt);
                }
                self.leave_scope();

                if let Some(catch) = &try_stmt.handler {
                    self.enter_scope();
                    for stmt in &catch.body.body {
                        self.visit_statement(stmt);
                    }
                    self.leave_scope();
                }

                if let Some(finally) = &try_stmt.finalizer {
                    self.enter_scope();
                    for stmt in &finally.body {
                        self.visit_statement(stmt);
                    }
                    self.leave_scope();
                }
            }
            Statement::ReturnStatement(ret) => {
                // ES 12.9：函数体之外的 `return` 是 Early Error（V8 的消息是
                // "Illegal return statement"）。oxc 不报，这就是 `S12.9_A1_T*`
                // 整组（`return;` 在顶层 / 块 / 循环里）一直通过不了的原因。
                if self.function_depth == 0 {
                    self.add_error("SyntaxError: Illegal return statement", ret.span);
                }
                if let Some(arg) = &ret.argument {
                    self.visit_expression(arg);
                }
            }
            Statement::ThrowStatement(throw) => {
                self.visit_expression(&throw.argument);
            }
            Statement::ExpressionStatement(expr) => {
                self.visit_expression(&expr.expression);
            }
            // `with` is out of scope for this engine (§1: 明确不做). Rejecting it
            // here — before lowering — is what stops sloppy `with ({x: 2}) { x }`
            // from compiling into something that quietly reads the wrong scope
            // (measured: the body compiled and `x` resolved to `undefined`).
            // oxc only rejects it under strict, so the sloppy shape needs this.
            Statement::WithStatement(with) => {
                self.add_error(
                    "SyntaxError: 'with' statements are not supported",
                    with.span,
                );
            }
            _ => {}
        }
    }

    fn visit_expression(&mut self, expr: &Expression<'_>) {
        match expr {
            // B7: 正则字面量必须做 Early Error 校验 —— 不支持的语法在编译期
            // 报 SyntaxError，而不是等运行时构造对象才失败。
            Expression::RegExpLiteral(lit) => {
                if let Err(message) = crate::vm::regex_translate::translate(
                    lit.regex.pattern.text.as_str(),
                    &lit.regex.flags.to_string(),
                ) {
                    self.add_error(format!("SyntaxError: {message}"), lit.span);
                }
            }
            Expression::AssignmentExpression(assign) => {
                // 常量赋值**不在编译期**报错：规范的失败是运行期 TypeError
                // （`assert.throws(TypeError, () => { c = 1 })`），而且 RHS 的副作用
                // 必须先发生。这里只继续遍历，判定交给 lowering 的
                // `throw_const_assignment` 与 `StoreEnv` 的运行期检查。
                self.visit_expression(&assign.right);
            }
            // ES 19.2.2.1：`new.target` 只能出现在函数体里。oxc 不报顶层
            // 用法，以前 quietly 求值为 undefined（P2 §2.2 早期错误）。
            Expression::MetaProperty(meta) => {
                if meta.meta.name == "new"
                    && meta.property.name == "target"
                    && self.function_depth == 0
                {
                    self.add_error(
                        "SyntaxError: 'new.target' is only allowed in functions",
                        meta.span,
                    );
                }
            }
            Expression::UpdateExpression(_) => {}
            Expression::BinaryExpression(bin) => {
                self.visit_expression(&bin.left);
                self.visit_expression(&bin.right);
            }
            Expression::UnaryExpression(unary) => {
                self.visit_expression(&unary.argument);
            }
            Expression::CallExpression(call) => {
                self.visit_expression(&call.callee);
            }
            Expression::ObjectExpression(obj) => {
                for prop in &obj.properties {
                    if let ObjectPropertyKind::ObjectProperty(prop) = prop {
                        self.visit_expression(&prop.value);
                    }
                }
            }
            // 函数表达式 / 箭头函数的体也是"函数体"：里面的 `return` 合法。
            // 不遍历它们的体会漏掉里面的 const 检查，但**不能**漏掉深度 ——
            // 否则 `var f = function () { return 1; }` 会被误报。
            Expression::FunctionExpression(func) => {
                self.enter_scope();
                self.function_depth += 1;
                if let Some(body) = &func.body {
                    for stmt in &body.statements {
                        self.visit_statement(stmt);
                    }
                }
                self.function_depth -= 1;
                self.leave_scope();
            }
            Expression::ArrowFunctionExpression(arrow) => {
                self.enter_scope();
                self.function_depth += 1;
                for stmt in &arrow.body.statements {
                    self.visit_statement(stmt);
                }
                self.function_depth -= 1;
                self.leave_scope();
            }
            // Member expressions and arrays need no recursion for const checks.
            _ => {}
        }
    }

    /// Check if an assignment target is a const variable
    fn check_assignment_target(&mut self, target: &AssignmentTarget<'_>, span: Span) {
        match target {
            AssignmentTarget::AssignmentTargetIdentifier(ident) => {
                if let Some(kind) = self.lookup_binding(&ident.name) {
                    if kind == BindingKind::Const {
                        self.add_error(
                            format!(
                                "TypeError: Assignment to constant variable '{}'",
                                ident.name
                            ),
                            span,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// Check if an update expression target is a const variable
    fn check_update_target(&mut self, target: &SimpleAssignmentTarget<'_>, span: Span) {
        match target {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(ident) => {
                if let Some(kind) = self.lookup_binding(&ident.name) {
                    if kind == BindingKind::Const {
                        self.add_error(
                            format!(
                                "TypeError: Assignment to constant variable '{}'",
                                ident.name
                            ),
                            span,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// Collect all binding names from a binding pattern
    fn collect_binding_names(&mut self, pattern: &BindingPattern<'_>, kind: BindingKind) {
        if let Some(name) = pattern.get_identifier_name() {
            self.current_scope().insert(name.to_string(), kind);
        }
        // Complex patterns (destructuring) are handled at runtime for now
    }
}
