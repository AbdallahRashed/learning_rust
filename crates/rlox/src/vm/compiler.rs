//! The compiler: AST → bytecode.
//!
//! The key difference from the tree-walker: **variables are resolved at
//! compile time**. Each variable access becomes one of three instructions:
//!
//! ```text
//! GetLocal slot     a local of the current function: an index into its stack window
//! GetUpvalue index  a local of an *enclosing* function, captured by this closure
//! GetGlobal name    anything else: looked up by name at run time
//! ```
//!
//! ```text
//! { var a = 1; var b = a + 2; print b; }
//!
//! Constant 0 '1'     stack: [a]          locals: a=slot 1 (slot 0 = the function itself)
//! GetLocal 1         stack: [a, a]
//! Constant 1 '2'     stack: [a, a, 2]
//! Add                stack: [a, 3]       locals: a=1, b=2
//! GetLocal 2         stack: [a, b, b]
//! Print              stack: [a, b]
//! Pop                stack: [a]          end of block: pop the locals
//! Pop                stack: []
//! ```
//!
//! Functions nest, so the compiler keeps a **stack of per-function states**
//! (`FnState`): compiling a `fun` pushes one, and finishing it pops it and
//! produces a [`Function`].

use std::rc::Rc;

use super::chunk::{Chunk, OpCode};
use super::value::{Function, Value};
use crate::ast::{
    BinaryOp, Expr, ExprKind, FunctionDecl, Ident, Literal, LogicalOp, Stmt, UnaryOp,
};
use crate::diagnostic::{Diagnostic, Span};

/// Compile a whole program into the top-level "script" function.
pub fn compile(program: &[Stmt]) -> Result<Rc<Function>, Vec<Diagnostic>> {
    let mut compiler = Compiler {
        states: vec![FnState::new("<script>".into(), 0)],
        errors: Vec::new(),
    };
    for stmt in program {
        compiler.statement(stmt);
    }
    let script = compiler.finish_function(Span::default());
    if compiler.errors.is_empty() {
        Ok(Rc::new(script))
    } else {
        Err(compiler.errors)
    }
}

#[derive(Debug)]
struct Local {
    name: Rc<str>,
    depth: usize,
    /// Captured by a closure: must be moved to the heap (closed) when it
    /// goes out of scope, instead of just popped.
    captured: bool,
}

/// How a closure finds one captured variable when it is created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UpvalueRef {
    /// `true`: a local slot of the directly enclosing function.
    /// `false`: one of the enclosing function's own upvalues.
    is_local: bool,
    index: u8,
}

/// Everything the compiler tracks for one function being compiled.
#[derive(Debug)]
struct FnState {
    name: Rc<str>,
    arity: usize,
    chunk: Chunk,
    /// Mirrors this function's stack window: `locals[i]` is in slot `i`.
    /// Slot 0 holds the function being called itself.
    locals: Vec<Local>,
    upvalues: Vec<UpvalueRef>,
    scope_depth: usize,
}

impl FnState {
    fn new(name: Rc<str>, scope_depth: usize) -> Self {
        Self {
            name,
            arity: 0,
            chunk: Chunk::default(),
            locals: vec![Local {
                name: "".into(), // unnamed: user code can't refer to it
                depth: 0,
                captured: false,
            }],
            upvalues: Vec::new(),
            scope_depth,
        }
    }
}

#[derive(Debug)]
struct Compiler {
    /// `states.last()` is the function currently being compiled;
    /// `states[0]` is the top-level script.
    states: Vec<FnState>,
    errors: Vec<Diagnostic>,
}

impl Compiler {
    fn state(&mut self) -> &mut FnState {
        self.states
            .last_mut()
            .expect("there is always a script state")
    }

    fn chunk(&mut self) -> &mut Chunk {
        &mut self.state().chunk
    }

    fn error(&mut self, message: &str, span: Span) {
        self.errors.push(Diagnostic::new(message, span));
    }

    // ───────────────────────── emitting ─────────────────────────

    fn emit(&mut self, op: OpCode, span: Span) {
        self.chunk().write_op(op, span);
    }

    fn emit_with_operand(&mut self, op: OpCode, operand: u8, span: Span) {
        self.chunk().write_op(op, span);
        self.chunk().write(operand, span);
    }

    fn constant(&mut self, value: Value, span: Span) -> u8 {
        self.chunk().add_constant(value).unwrap_or_else(|| {
            self.error("Too many constants in one chunk.", span);
            0
        })
    }

    fn name_constant(&mut self, name: &Ident) -> u8 {
        self.constant(Value::Str(Rc::clone(&name.name)), name.span)
    }

    /// Emit a forward jump with a placeholder distance; returns where to
    /// patch it once the target is known ("backpatching").
    fn emit_jump(&mut self, op: OpCode, span: Span) -> usize {
        self.emit(op, span);
        self.chunk().write(0xff, span);
        self.chunk().write(0xff, span);
        self.chunk().code.len() - 2
    }

    fn patch_jump(&mut self, at: usize, span: Span) {
        // Distance from the byte after the operand to the current end.
        let distance = self.chunk().code.len() - at - 2;
        let Ok(distance) = u16::try_from(distance) else {
            self.error("Too much code to jump over.", span);
            return;
        };
        self.chunk().code[at..at + 2].copy_from_slice(&distance.to_be_bytes());
    }

    fn emit_loop(&mut self, loop_start: usize, span: Span) {
        self.emit(OpCode::Loop, span);
        let distance = self.chunk().code.len() - loop_start + 2;
        let distance = u16::try_from(distance).unwrap_or_else(|_| {
            self.error("Loop body too large.", span);
            0
        });
        for byte in distance.to_be_bytes() {
            self.chunk().write(byte, span);
        }
    }

    // ───────────────────────── scopes and variables ─────────────────────────

    fn begin_scope(&mut self) {
        self.state().scope_depth += 1;
    }

    fn end_scope(&mut self, span: Span) {
        self.state().scope_depth -= 1;
        loop {
            let state = self.state();
            let Some(local) = state.locals.last() else {
                break;
            };
            if local.depth <= state.scope_depth {
                break;
            }
            // A captured local moves into its upvalue; others just vanish.
            let op = if local.captured {
                OpCode::CloseUpvalue
            } else {
                OpCode::Pop
            };
            state.locals.pop();
            self.emit(op, span);
        }
    }

    fn add_local(&mut self, name: &Ident) {
        let state = self.state();
        if state.locals.len() == usize::from(u8::MAX) + 1 {
            self.error("Too many local variables in function.", name.span);
            return;
        }
        let depth = state.scope_depth;
        state.locals.push(Local {
            name: Rc::clone(&name.name),
            depth,
            captured: false,
        });
    }

    /// Find `name` among the locals of function `level` (innermost scope
    /// first, so shadowing works).
    fn resolve_local(&self, level: usize, name: &Ident) -> Option<u8> {
        self.states[level]
            .locals
            .iter()
            .rposition(|local| local.name == name.name)
            .map(|slot| slot as u8)
    }

    /// Find `name` in an *enclosing* function and capture it.
    ///
    /// Recursive: if the variable is two functions out, the middle function
    /// captures it too, and the inner one captures the middle one's upvalue.
    /// Each link in the chain is one `UpvalueRef`.
    fn resolve_upvalue(&mut self, level: usize, name: &Ident) -> Option<u8> {
        if level == 0 {
            return None; // the script has no enclosing function
        }
        if let Some(slot) = self.resolve_local(level - 1, name) {
            self.states[level - 1].locals[usize::from(slot)].captured = true;
            return Some(self.add_upvalue(
                level,
                UpvalueRef {
                    is_local: true,
                    index: slot,
                },
                name.span,
            ));
        }
        let outer = self.resolve_upvalue(level - 1, name)?;
        Some(self.add_upvalue(
            level,
            UpvalueRef {
                is_local: false,
                index: outer,
            },
            name.span,
        ))
    }

    fn add_upvalue(&mut self, level: usize, upvalue: UpvalueRef, span: Span) -> u8 {
        let upvalues = &mut self.states[level].upvalues;
        if let Some(existing) = upvalues.iter().position(|u| *u == upvalue) {
            return existing as u8; // capture each variable only once
        }
        if upvalues.len() == usize::from(u8::MAX) + 1 {
            self.error("Too many closure variables in function.", span);
            return 0;
        }
        upvalues.push(upvalue);
        (upvalues.len() - 1) as u8
    }

    /// Emit a read or write of a variable: local, upvalue or global.
    fn variable(&mut self, name: &Ident, set: bool, span: Span) {
        let level = self.states.len() - 1;
        let (get, put, operand) = if let Some(slot) = self.resolve_local(level, name) {
            (OpCode::GetLocal, OpCode::SetLocal, slot)
        } else if let Some(index) = self.resolve_upvalue(level, name) {
            (OpCode::GetUpvalue, OpCode::SetUpvalue, index)
        } else {
            (
                OpCode::GetGlobal,
                OpCode::SetGlobal,
                self.name_constant(name),
            )
        };
        self.emit_with_operand(if set { put } else { get }, operand, span);
    }

    // ───────────────────────── functions ─────────────────────────

    /// Compile a function body in a fresh `FnState`, then emit a `Closure`
    /// instruction in the enclosing function that creates it at run time.
    fn function(&mut self, decl: &FunctionDecl) {
        self.states
            .push(FnState::new(Rc::clone(&decl.name.name), 1));
        self.state().arity = decl.params.len();
        for param in &decl.params {
            self.add_local(param);
        }
        for stmt in &decl.body {
            self.statement(stmt);
        }
        let upvalues = self.state().upvalues.clone();
        let function = self.finish_function(decl.name.span);

        let span = decl.name.span;
        let index = self.constant(Value::Function(Rc::new(function)), span);
        self.emit_with_operand(OpCode::Closure, index, span);
        for upvalue in upvalues {
            self.chunk().write(u8::from(upvalue.is_local), span);
            self.chunk().write(upvalue.index, span);
        }
    }

    /// Add the implicit `return nil;` and pop the function's state.
    fn finish_function(&mut self, span: Span) -> Function {
        self.emit(OpCode::Nil, span);
        self.emit(OpCode::Return, span);
        let state = self.states.pop().expect("a function is being compiled");
        Function {
            name: state.name,
            arity: state.arity,
            chunk: state.chunk,
            upvalue_count: state.upvalues.len(),
        }
    }

    // ───────────────────────── statements ─────────────────────────

    fn statement(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Expression(expr) => {
                self.expression(expr);
                self.emit(OpCode::Pop, expr.span);
            }
            Stmt::Print(expr) => {
                self.expression(expr);
                self.emit(OpCode::Print, expr.span);
            }
            Stmt::Var { name, init } => {
                match init {
                    Some(expr) => self.expression(expr),
                    None => self.emit(OpCode::Nil, name.span),
                }
                self.define(name);
            }
            Stmt::Function(decl) => {
                // A local function is declared *before* its body is
                // compiled, so the body can call itself recursively.
                let global = self.state().scope_depth == 0;
                if !global {
                    self.add_local(&decl.name);
                }
                self.function(decl);
                if global {
                    let index = self.name_constant(&decl.name);
                    self.emit_with_operand(OpCode::DefineGlobal, index, decl.name.span);
                }
            }
            Stmt::Return { value, span } => {
                match value {
                    Some(expr) => self.expression(expr),
                    None => self.emit(OpCode::Nil, *span),
                }
                self.emit(OpCode::Return, *span);
            }
            Stmt::Block(stmts) => {
                self.begin_scope();
                for s in stmts {
                    self.statement(s);
                }
                let end = stmts.last().map_or(Span::default(), stmt_span);
                self.end_scope(end);
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.expression(cond);
                let to_else = self.emit_jump(OpCode::JumpIfFalse, cond.span);
                self.emit(OpCode::Pop, cond.span); // pop the condition (then path)
                self.statement(then_branch);
                let to_end = self.emit_jump(OpCode::Jump, cond.span);
                self.patch_jump(to_else, cond.span);
                self.emit(OpCode::Pop, cond.span); // pop the condition (else path)
                if let Some(else_branch) = else_branch {
                    self.statement(else_branch);
                }
                self.patch_jump(to_end, cond.span);
            }
            Stmt::While { cond, body } => {
                let loop_start = self.chunk().code.len();
                self.expression(cond);
                let to_exit = self.emit_jump(OpCode::JumpIfFalse, cond.span);
                self.emit(OpCode::Pop, cond.span);
                self.statement(body);
                self.emit_loop(loop_start, cond.span);
                self.patch_jump(to_exit, cond.span);
                self.emit(OpCode::Pop, cond.span);
            }
        }
    }

    /// The value to store is on top of the stack.
    fn define(&mut self, name: &Ident) {
        if self.state().scope_depth == 0 {
            let index = self.name_constant(name);
            self.emit_with_operand(OpCode::DefineGlobal, index, name.span);
        } else {
            // The value is already on the stack, in exactly the slot this
            // local gets. Declaring it *after* compiling the initializer
            // means `var a = a;` reads the outer `a`, as in the tree-walker.
            self.add_local(name);
        }
    }

    // ───────────────────────── expressions ─────────────────────────

    fn expression(&mut self, expr: &Expr) {
        let span = expr.span;
        match &expr.kind {
            ExprKind::Literal(lit) => match lit {
                Literal::Nil => self.emit(OpCode::Nil, span),
                Literal::Bool(true) => self.emit(OpCode::True, span),
                Literal::Bool(false) => self.emit(OpCode::False, span),
                Literal::Number(n) => {
                    let index = self.constant(Value::Number(*n), span);
                    self.emit_with_operand(OpCode::Constant, index, span);
                }
                Literal::Str(s) => {
                    let index = self.constant(Value::Str(Rc::clone(s)), span);
                    self.emit_with_operand(OpCode::Constant, index, span);
                }
            },
            ExprKind::Grouping(inner) => self.expression(inner),
            ExprKind::Variable(name) => self.variable(name, false, span),
            ExprKind::Assign { target, value } => {
                self.expression(value);
                self.variable(target, true, span);
            }
            ExprKind::Unary { op, operand } => {
                self.expression(operand);
                let op = match op {
                    UnaryOp::Negate => OpCode::Negate,
                    UnaryOp::Not => OpCode::Not,
                };
                self.emit(op, span);
            }
            ExprKind::Binary { op, left, right } => {
                self.expression(left);
                self.expression(right);
                match op {
                    BinaryOp::Add => self.emit(OpCode::Add, span),
                    BinaryOp::Subtract => self.emit(OpCode::Subtract, span),
                    BinaryOp::Multiply => self.emit(OpCode::Multiply, span),
                    BinaryOp::Divide => self.emit(OpCode::Divide, span),
                    BinaryOp::Equal => self.emit(OpCode::Equal, span),
                    // `a != b` is exactly `!(a == b)`, even for NaN.
                    BinaryOp::NotEqual => {
                        self.emit(OpCode::Equal, span);
                        self.emit(OpCode::Not, span);
                    }
                    BinaryOp::Less => self.emit(OpCode::Less, span),
                    BinaryOp::Greater => self.emit(OpCode::Greater, span),
                    // But `a <= b` is NOT `!(a > b)`: with NaN both
                    // comparisons are false. clox uses the shortcut; our
                    // differential tests caught the mismatch with the
                    // tree-walker, so these get their own opcodes.
                    BinaryOp::LessEqual => self.emit(OpCode::LessEqual, span),
                    BinaryOp::GreaterEqual => self.emit(OpCode::GreaterEqual, span),
                }
            }
            ExprKind::Logical { op, left, right } => {
                self.expression(left);
                match op {
                    // If left is falsey, it's the result: skip the right side.
                    LogicalOp::And => {
                        let to_end = self.emit_jump(OpCode::JumpIfFalse, span);
                        self.emit(OpCode::Pop, span);
                        self.expression(right);
                        self.patch_jump(to_end, span);
                    }
                    // If left is truthy, it's the result.
                    LogicalOp::Or => {
                        let to_right = self.emit_jump(OpCode::JumpIfFalse, span);
                        let to_end = self.emit_jump(OpCode::Jump, span);
                        self.patch_jump(to_right, span);
                        self.emit(OpCode::Pop, span);
                        self.expression(right);
                        self.patch_jump(to_end, span);
                    }
                }
            }
            ExprKind::Call { callee, args } => {
                self.expression(callee);
                for arg in args {
                    self.expression(arg);
                }
                // The parser limits calls to 255 arguments.
                self.emit_with_operand(OpCode::Call, args.len() as u8, span);
            }
        }
    }
}

/// A span for a statement, for the `Pop`s emitted at the end of a block.
fn stmt_span(stmt: &Stmt) -> Span {
    match stmt {
        Stmt::Expression(e) | Stmt::Print(e) => e.span,
        Stmt::Var { name, .. } => name.span,
        Stmt::Block(stmts) => stmts.last().map_or(Span::default(), stmt_span),
        Stmt::If { cond, .. } | Stmt::While { cond, .. } => cond.span,
        Stmt::Function(decl) => decl.name.span,
        Stmt::Return { span, .. } => *span,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    fn listing(chunk: &Chunk) -> Vec<String> {
        let mut ops = Vec::new();
        let mut offset = 0;
        while offset < chunk.code.len() {
            let (text, next) = chunk.instruction(offset);
            // Collapse padding so assertions are easy to read.
            ops.push(text.split_whitespace().collect::<Vec<_>>().join(" "));
            offset = next;
        }
        ops
    }

    fn script(src: &str) -> Rc<Function> {
        compile(&parse(src).unwrap()).unwrap()
    }

    /// The compiled function stored as constant `index` of `chunk`.
    fn nested(chunk: &Chunk, index: usize) -> &Function {
        match &chunk.constants[index] {
            Value::Function(f) => f,
            other => panic!("constant {index} is {other:?}"),
        }
    }

    #[test]
    fn expressions_compile_to_postfix() {
        assert_eq!(
            listing(&script("print 1 + 2 * 3;").chunk),
            [
                "Constant 0 '1'",
                "Constant 1 '2'",
                "Constant 2 '3'",
                "Multiply",
                "Add",
                "Print",
                "Nil",
                "Return"
            ]
        );
    }

    #[test]
    fn locals_are_stack_slots_and_globals_are_names() {
        assert_eq!(
            listing(&script("var g = 1; { var a = g; var b = a; b = 2; }").chunk),
            [
                "Constant 0 '1'",
                "DefineGlobal 1 'g'",
                "GetGlobal 2 'g'",
                "GetLocal 1", // slot 0 is the script itself
                "Constant 3 '2'",
                "SetLocal 2",
                "Pop", // the assignment expression's value
                "Pop", // b
                "Pop", // a
                "Nil",
                "Return"
            ]
        );
    }

    #[test]
    fn control_flow_uses_backpatched_jumps() {
        assert_eq!(
            listing(&script("while (true) print 1;").chunk),
            [
                "True",
                "JumpIfFalse 1 -> 11",
                "Pop",
                "Constant 0 '1'",
                "Print",
                "Loop 8 -> 0",
                "Pop",
                "Nil",
                "Return"
            ]
        );
    }

    #[test]
    fn closures_capture_through_upvalue_chains() {
        let src = "fun outer() { var x = 1; fun middle() { fun inner() { return x; } return inner; } return middle; }";
        let script = script(src);
        let outer = nested(&script.chunk, 0);
        // `x` is captured, so leaving `outer` must close it, not pop it...
        // (Return closes all upvalues of the frame; no explicit op needed.)
        let middle = nested(&outer.chunk, 1);
        let inner = nested(&middle.chunk, 0);

        // middle captures outer's local slot 1 (x); inner captures
        // middle's upvalue 0. Two links in the chain.
        assert_eq!(listing(&outer.chunk)[1], "Closure 1 <fn middle> [local 1]");
        assert_eq!(
            listing(&middle.chunk)[0],
            "Closure 0 <fn inner> [upvalue 0]"
        );
        assert_eq!(listing(&inner.chunk)[0], "GetUpvalue 0");
        assert_eq!((middle.upvalue_count, inner.upvalue_count), (1, 1));
    }

    #[test]
    fn captured_block_locals_are_closed_at_scope_end() {
        let ops = listing(&script("{ var a = 1; var b = 2; fun f() { return a; } }").chunk);
        // Leaving the block: f (plain pop), b (plain pop), a (captured → close).
        assert_eq!(
            ops[ops.len() - 5..],
            ["Pop", "Pop", "CloseUpvalue", "Nil", "Return"]
        );
    }
}
