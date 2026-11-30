//! The compiler: AST → bytecode.
//!
//! The key difference from the tree-walker: **variables are resolved at
//! compile time**. A local becomes a stack slot number (`GetLocal 2`), so
//! at runtime there's no name lookup and no environment chain. Only
//! globals are still looked up by name.
//!
//! ```text
//! { var a = 1; var b = a + 2; print b; }
//!
//! Constant 0 '1'     stack: [a]          locals: a=slot 0
//! GetLocal 0         stack: [a, a]
//! Constant 1 '2'     stack: [a, a, 2]
//! Add                stack: [a, 3]       locals: a=0, b=1
//! GetLocal 1         stack: [a, b, b]
//! Print              stack: [a, b]
//! Pop                stack: [a]          end of block: pop the locals
//! Pop                stack: []
//! ```

use std::rc::Rc;

use super::chunk::{Chunk, OpCode};
use super::value::Value;
use crate::ast::{BinaryOp, Expr, ExprKind, Ident, Literal, LogicalOp, Stmt, UnaryOp};
use crate::diagnostic::{Diagnostic, Span};

/// Compile a whole program into one chunk.
pub fn compile(program: &[Stmt]) -> Result<Chunk, Vec<Diagnostic>> {
    let mut compiler = Compiler::default();
    for stmt in program {
        compiler.statement(stmt);
    }
    compiler.emit(OpCode::Return, Span::default());
    if compiler.errors.is_empty() {
        Ok(compiler.chunk)
    } else {
        Err(compiler.errors)
    }
}

#[derive(Debug)]
struct Local {
    name: Rc<str>,
    depth: usize,
}

#[derive(Debug, Default)]
struct Compiler {
    chunk: Chunk,
    /// Mirrors the runtime stack: `locals[i]` lives in stack slot `i`.
    locals: Vec<Local>,
    scope_depth: usize,
    errors: Vec<Diagnostic>,
}

impl Compiler {
    // ───────────────────────── emitting ─────────────────────────

    fn emit(&mut self, op: OpCode, span: Span) {
        self.chunk.write_op(op, span);
    }

    fn emit_with_operand(&mut self, op: OpCode, operand: u8, span: Span) {
        self.chunk.write_op(op, span);
        self.chunk.write(operand, span);
    }

    fn constant(&mut self, value: Value, span: Span) -> u8 {
        self.chunk.add_constant(value).unwrap_or_else(|| {
            self.errors
                .push(Diagnostic::new("Too many constants in one chunk.", span));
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
        self.chunk.write(0xff, span);
        self.chunk.write(0xff, span);
        self.chunk.code.len() - 2
    }

    fn patch_jump(&mut self, at: usize, span: Span) {
        // Distance from the byte after the operand to the current end.
        let distance = self.chunk.code.len() - at - 2;
        let Ok(distance) = u16::try_from(distance) else {
            self.errors
                .push(Diagnostic::new("Too much code to jump over.", span));
            return;
        };
        self.chunk.code[at..at + 2].copy_from_slice(&distance.to_be_bytes());
    }

    fn emit_loop(&mut self, loop_start: usize, span: Span) {
        self.emit(OpCode::Loop, span);
        let distance = self.chunk.code.len() - loop_start + 2;
        let distance = u16::try_from(distance).unwrap_or_else(|_| {
            self.errors
                .push(Diagnostic::new("Loop body too large.", span));
            0
        });
        for byte in distance.to_be_bytes() {
            self.chunk.write(byte, span);
        }
    }

    fn not_yet(&mut self, span: Span) {
        self.errors.push(Diagnostic::new(
            "Functions are not supported by the VM yet (step 6e).",
            span,
        ));
    }

    // ───────────────────────── scopes ─────────────────────────

    fn begin_scope(&mut self) {
        self.scope_depth += 1;
    }

    fn end_scope(&mut self, span: Span) {
        self.scope_depth -= 1;
        while self
            .locals
            .last()
            .is_some_and(|l| l.depth > self.scope_depth)
        {
            self.locals.pop();
            self.emit(OpCode::Pop, span);
        }
    }

    fn add_local(&mut self, name: &Ident) {
        if self.locals.len() == usize::from(u8::MAX) + 1 {
            self.errors.push(Diagnostic::new(
                "Too many local variables in function.",
                name.span,
            ));
            return;
        }
        self.locals.push(Local {
            name: Rc::clone(&name.name),
            depth: self.scope_depth,
        });
    }

    /// Search innermost-first, so shadowing works.
    fn resolve_local(&self, name: &Ident) -> Option<u8> {
        self.locals
            .iter()
            .rposition(|local| local.name == name.name)
            .map(|slot| slot as u8)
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
                if self.scope_depth == 0 {
                    let index = self.name_constant(name);
                    self.emit_with_operand(OpCode::DefineGlobal, index, name.span);
                } else {
                    // The value just computed is already on the stack, in
                    // exactly the slot this local gets. Declaring the local
                    // *after* compiling the initializer means `var a = a;`
                    // reads the outer `a`, as in the tree-walker.
                    self.add_local(name);
                }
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
                let loop_start = self.chunk.code.len();
                self.expression(cond);
                let to_exit = self.emit_jump(OpCode::JumpIfFalse, cond.span);
                self.emit(OpCode::Pop, cond.span);
                self.statement(body);
                self.emit_loop(loop_start, cond.span);
                self.patch_jump(to_exit, cond.span);
                self.emit(OpCode::Pop, cond.span);
            }
            Stmt::Function(decl) => self.not_yet(decl.name.span),
            Stmt::Return { span, .. } => self.not_yet(*span),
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
            ExprKind::Variable(name) => match self.resolve_local(name) {
                Some(slot) => self.emit_with_operand(OpCode::GetLocal, slot, span),
                None => {
                    let index = self.name_constant(name);
                    self.emit_with_operand(OpCode::GetGlobal, index, span);
                }
            },
            ExprKind::Assign { target, value } => {
                self.expression(value);
                match self.resolve_local(target) {
                    Some(slot) => self.emit_with_operand(OpCode::SetLocal, slot, span),
                    None => {
                        let index = self.name_constant(target);
                        self.emit_with_operand(OpCode::SetGlobal, index, span);
                    }
                }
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
            ExprKind::Call { .. } => self.not_yet(span),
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

    fn listing(src: &str) -> Vec<String> {
        let chunk = compile(&parse(src).unwrap()).unwrap();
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

    #[test]
    fn expressions_compile_to_postfix() {
        assert_eq!(
            listing("print 1 + 2 * 3;"),
            [
                "Constant 0 '1'",
                "Constant 1 '2'",
                "Constant 2 '3'",
                "Multiply",
                "Add",
                "Print",
                "Return"
            ]
        );
    }

    #[test]
    fn locals_are_stack_slots_and_globals_are_names() {
        assert_eq!(
            listing("var g = 1; { var a = g; var b = a; b = 2; }"),
            [
                "Constant 0 '1'",
                "DefineGlobal 1 'g'",
                "GetGlobal 2 'g'",
                "GetLocal 0",
                "Constant 3 '2'",
                "SetLocal 1",
                "Pop", // the assignment expression's value
                "Pop", // b
                "Pop", // a
                "Return"
            ]
        );
    }

    #[test]
    fn control_flow_uses_backpatched_jumps() {
        assert_eq!(
            listing("while (true) print 1;"),
            [
                "True",
                "JumpIfFalse 1 -> 11",
                "Pop",
                "Constant 0 '1'",
                "Print",
                "Loop 8 -> 0",
                "Pop",
                "Return"
            ]
        );
    }

    #[test]
    fn functions_are_rejected_for_now() {
        let errors = compile(&parse("fun f() {} f();").unwrap()).unwrap_err();
        assert_eq!(errors.len(), 2);
        assert!(errors[0].message.contains("step 6e"));
    }
}
