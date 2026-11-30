//! The tree-walking interpreter: executes the AST directly.
//!
//! ```text
//! interpret(&[Stmt]) ─► execute(stmt) ─► evaluate(expr) ─► Value
//!                          │ recursion follows the shape of the tree
//! ```
//!
//! Simple and close to the language's definition, but slow: every
//! evaluation walks pointers between heap nodes, matches on enums, and
//! looks variables up by name. Step 6d compiles to bytecode instead.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::io::Write;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ast::{
    BinaryOp, Expr, ExprKind, FunctionDecl, Ident, Literal, LogicalOp, Stmt, UnaryOp, format_number,
};
use crate::diagnostic::{Diagnostic, Span};

/// Calls nested deeper than this are a Lox "Stack overflow." error,
/// instead of overflowing the Rust stack and crashing the process.
pub const MAX_CALL_DEPTH: usize = 256;

/// A Lox value.
///
/// `Clone` is cheap: numbers and booleans are copied, strings and functions
/// are `Rc`s (a reference-count increment).
#[derive(Clone)]
pub enum Value {
    Nil,
    Bool(bool),
    Number(f64),
    Str(Rc<str>),
    Function(Rc<Closure>),
    Native(NativeFn),
}

/// A user-defined function plus the environment it was created in.
pub struct Closure {
    decl: Rc<FunctionDecl>,
    env: Env,
}

/// A function implemented in Rust, e.g. `clock()`.
#[derive(Debug, Clone, Copy)]
pub struct NativeFn {
    pub name: &'static str,
    pub arity: usize,
    pub func: fn(&[Value]) -> Value,
}

impl Value {
    /// Lox truthiness: only `nil` and `false` are falsey.
    pub fn is_truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false))
    }
}

/// Hand-written for the same reason as `Value`'s `Debug`: never print the
/// captured environment.
impl fmt::Debug for Closure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<fn {}>", self.decl.name.name)
    }
}

/// Lox equality: values of different types are never equal; functions are
/// equal only to themselves (pointer equality).
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Nil, Value::Nil) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Function(a), Value::Function(b)) => Rc::ptr_eq(a, b),
            (Value::Native(a), Value::Native(b)) => a.name == b.name,
            _ => false,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Nil => f.write_str("nil"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Number(n) => f.write_str(&format_number(*n)),
            Value::Str(s) => f.write_str(s),
            Value::Function(c) => write!(f, "<fn {}>", c.decl.name.name),
            Value::Native(_) => f.write_str("<native fn>"),
        }
    }
}

/// Written by hand on purpose: `#[derive(Debug)]` would print a closure's
/// environment, which can contain the closure itself (recursion), and
/// recurse forever.
impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Str(s) => write!(f, "{s:?}"),
            other => write!(f, "{other}"),
        }
    }
}

/// One local variable. Environments are **persistent linked lists**:
///
/// ```text
/// { var a = 1; fun f() { print a; } var b = 2; }
///
///   env after `b`:  b ──► f ──► a ──► (globals)
///                         ▲
///   f's closure captured ─┘   (it can never see `b`)
/// ```
///
/// Declaring a variable pushes a new node; nodes are shared with `Rc`
/// and never change shape, so a closure keeps exactly the variables that
/// existed when it was created. A variable's *value* can change
/// (`RefCell`), and every closure sharing the node sees the change.
struct Binding {
    name: Rc<str>,
    value: RefCell<Value>,
    parent: Env,
}

/// `None` = no locals; lookups fall through to the globals table.
type Env = Option<Rc<Binding>>;

/// Why execution is unwinding: a `return` or an error. Using `Result` for
/// `return` means every statement in between unwinds with plain `?`, with
/// no exceptions needed.
enum Unwind {
    Return(Value),
    Error(Diagnostic),
}

impl From<Diagnostic> for Unwind {
    fn from(d: Diagnostic) -> Self {
        Unwind::Error(d)
    }
}

/// Executes programs, keeping global state between calls to `interpret`
/// (so the REPL remembers definitions).
///
/// Generic over the output, so tests can capture `print` into a `Vec<u8>`.
pub struct Interpreter<W: Write> {
    globals: HashMap<Rc<str>, Value>,
    env: Env,
    /// 0 = top level: `var` defines a global. Inside any block or function
    /// body, `var` defines a local.
    scope_depth: usize,
    call_depth: usize,
    out: W,
}

impl<W: Write> fmt::Debug for Interpreter<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interpreter")
            .field("globals", &self.globals.len())
            .field("scope_depth", &self.scope_depth)
            .field("call_depth", &self.call_depth)
            .finish_non_exhaustive()
    }
}

impl<W: Write> Interpreter<W> {
    pub fn new(out: W) -> Self {
        let mut globals = HashMap::new();
        let clock = NativeFn {
            name: "clock",
            arity: 0,
            func: |_| {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                Value::Number(now.as_secs_f64())
            },
        };
        globals.insert(Rc::from("clock"), Value::Native(clock));
        Self {
            globals,
            env: None,
            scope_depth: 0,
            call_depth: 0,
            out,
        }
    }

    /// Run a program. Stops at the first runtime error.
    pub fn interpret(&mut self, program: &[Stmt]) -> Result<(), Diagnostic> {
        for stmt in program {
            match self.execute(stmt) {
                Ok(()) => {}
                Err(Unwind::Error(err)) => {
                    // Reset to top level, so the REPL can continue.
                    self.env = None;
                    self.scope_depth = 0;
                    self.call_depth = 0;
                    return Err(err);
                }
                Err(Unwind::Return(_)) => unreachable!("the parser rejects top-level return"),
            }
        }
        Ok(())
    }

    // ───────────────────────── statements ─────────────────────────

    fn execute(&mut self, stmt: &Stmt) -> Result<(), Unwind> {
        match stmt {
            Stmt::Expression(expr) => {
                self.evaluate(expr)?;
            }
            Stmt::Print(expr) => {
                let value = self.evaluate(expr)?;
                writeln!(self.out, "{value}")
                    .map_err(|e| Diagnostic::new(format!("Cannot write output: {e}"), expr.span))?;
            }
            Stmt::Var { name, init } => {
                let value = match init {
                    Some(expr) => self.evaluate(expr)?,
                    None => Value::Nil,
                };
                self.define(name, value);
            }
            Stmt::Block(stmts) => self.execute_block(stmts)?,
            Stmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                if self.evaluate(cond)?.is_truthy() {
                    self.execute(then_branch)?;
                } else if let Some(else_branch) = else_branch {
                    self.execute(else_branch)?;
                }
            }
            Stmt::While { cond, body } => {
                while self.evaluate(cond)?.is_truthy() {
                    self.execute(body)?;
                }
            }
            Stmt::Function(decl) => self.define_function(decl),
            Stmt::Return { value, .. } => {
                let value = match value {
                    Some(expr) => self.evaluate(expr)?,
                    None => Value::Nil,
                };
                return Err(Unwind::Return(value));
            }
        }
        Ok(())
    }

    /// Run statements in a nested scope. Variables declared inside are
    /// dropped afterwards by restoring the saved environment, on every
    /// exit path (including `return` and errors).
    fn execute_block(&mut self, stmts: &[Stmt]) -> Result<(), Unwind> {
        let saved = self.env.clone();
        self.scope_depth += 1;
        let result = stmts.iter().try_for_each(|s| self.execute(s));
        self.scope_depth -= 1;
        self.env = saved;
        result
    }

    fn define(&mut self, name: &Ident, value: Value) {
        if self.scope_depth == 0 {
            self.globals.insert(name.name.clone(), value);
        } else {
            self.env = Some(Rc::new(Binding {
                name: name.name.clone(),
                value: RefCell::new(value),
                parent: self.env.take(),
            }));
        }
    }

    fn define_function(&mut self, decl: &Rc<FunctionDecl>) {
        if self.scope_depth == 0 {
            let closure = Closure {
                decl: Rc::clone(decl),
                env: None,
            };
            self.globals
                .insert(decl.name.name.clone(), Value::Function(Rc::new(closure)));
            return;
        }
        // A local function must see itself (recursion), so bind the name
        // first, then create the closure over an environment that includes
        // that binding, then store the closure in it.
        //
        // That is a reference cycle: closure → env → binding → closure.
        // `Rc` can't free cycles, so such functions leak. Real
        // implementations use a garbage collector (clox has a mark-sweep GC).
        self.define(&decl.name, Value::Nil);
        let closure = Value::Function(Rc::new(Closure {
            decl: Rc::clone(decl),
            env: self.env.clone(),
        }));
        let binding = self.env.as_ref().expect("just defined");
        *binding.value.borrow_mut() = closure;
    }

    // ───────────────────────── expressions ─────────────────────────

    fn evaluate(&mut self, expr: &Expr) -> Result<Value, Diagnostic> {
        match &expr.kind {
            ExprKind::Literal(lit) => Ok(match lit {
                Literal::Nil => Value::Nil,
                Literal::Bool(b) => Value::Bool(*b),
                Literal::Number(n) => Value::Number(*n),
                Literal::Str(s) => Value::Str(Rc::clone(s)),
            }),
            ExprKind::Grouping(inner) => self.evaluate(inner),
            ExprKind::Variable(name) => self.lookup(name),
            ExprKind::Assign { target, value } => {
                let value = self.evaluate(value)?;
                self.assign(target, value.clone())?;
                Ok(value)
            }
            ExprKind::Unary { op, operand } => {
                let value = self.evaluate(operand)?;
                match (op, value) {
                    (UnaryOp::Not, v) => Ok(Value::Bool(!v.is_truthy())),
                    (UnaryOp::Negate, Value::Number(n)) => Ok(Value::Number(-n)),
                    (UnaryOp::Negate, _) => {
                        Err(Diagnostic::new("Operand must be a number.", expr.span))
                    }
                }
            }
            ExprKind::Logical { op, left, right } => {
                let left = self.evaluate(left)?;
                // Short-circuit: return the deciding operand itself (Lox's
                // `or`/`and` return values, not just booleans).
                let decided = match op {
                    LogicalOp::Or => left.is_truthy(),
                    LogicalOp::And => !left.is_truthy(),
                };
                if decided {
                    Ok(left)
                } else {
                    self.evaluate(right)
                }
            }
            ExprKind::Binary { op, left, right } => {
                let left = self.evaluate(left)?;
                let right = self.evaluate(right)?;
                binary(*op, left, right, expr.span)
            }
            ExprKind::Call { callee, args } => {
                let callee = self.evaluate(callee)?;
                let args = args
                    .iter()
                    .map(|a| self.evaluate(a))
                    .collect::<Result<Vec<_>, _>>()?;
                self.call(callee, args, expr.span)
            }
        }
    }

    fn lookup(&self, name: &Ident) -> Result<Value, Diagnostic> {
        let mut env = &self.env;
        while let Some(binding) = env {
            if binding.name == name.name {
                return Ok(binding.value.borrow().clone());
            }
            env = &binding.parent;
        }
        self.globals.get(&name.name).cloned().ok_or_else(|| {
            Diagnostic::new(format!("Undefined variable '{}'.", name.name), name.span)
        })
    }

    fn assign(&mut self, name: &Ident, value: Value) -> Result<(), Diagnostic> {
        let mut env = &self.env;
        while let Some(binding) = env {
            if binding.name == name.name {
                *binding.value.borrow_mut() = value;
                return Ok(());
            }
            env = &binding.parent;
        }
        match self.globals.get_mut(&name.name) {
            Some(slot) => {
                *slot = value;
                Ok(())
            }
            None => Err(Diagnostic::new(
                format!("Undefined variable '{}'.", name.name),
                name.span,
            )),
        }
    }

    fn call(&mut self, callee: Value, args: Vec<Value>, span: Span) -> Result<Value, Diagnostic> {
        let check_arity = |arity: usize| {
            if args.len() == arity {
                Ok(())
            } else {
                Err(Diagnostic::new(
                    format!("Expected {arity} arguments but got {}.", args.len()),
                    span,
                ))
            }
        };
        match callee {
            Value::Native(native) => {
                check_arity(native.arity)?;
                Ok((native.func)(&args))
            }
            Value::Function(closure) => {
                check_arity(closure.decl.params.len())?;
                if self.call_depth == MAX_CALL_DEPTH {
                    return Err(Diagnostic::new("Stack overflow.", span));
                }

                // The body runs in the *closure's* environment (where the
                // function was defined), plus the parameters. Not in the
                // caller's: that's lexical scoping.
                let saved_env = std::mem::replace(&mut self.env, closure.env.clone());
                let saved_depth = std::mem::replace(&mut self.scope_depth, 1);
                self.call_depth += 1;
                for (param, arg) in closure.decl.params.iter().zip(args) {
                    self.define(param, arg);
                }
                let result = closure.decl.body.iter().try_for_each(|s| self.execute(s));
                self.call_depth -= 1;
                self.scope_depth = saved_depth;
                self.env = saved_env;

                match result {
                    Ok(()) => Ok(Value::Nil),
                    Err(Unwind::Return(value)) => Ok(value),
                    Err(Unwind::Error(err)) => Err(err),
                }
            }
            _ => Err(Diagnostic::new("Can only call functions.", span)),
        }
    }
}

fn binary(op: BinaryOp, left: Value, right: Value, span: Span) -> Result<Value, Diagnostic> {
    use Value::{Bool, Number, Str};
    let numbers = || Diagnostic::new("Operands must be numbers.", span);
    Ok(match (op, left, right) {
        (BinaryOp::Equal, l, r) => Bool(l == r),
        (BinaryOp::NotEqual, l, r) => Bool(l != r),
        (BinaryOp::Add, Number(a), Number(b)) => Number(a + b),
        (BinaryOp::Add, Str(a), Str(b)) => Str(format!("{a}{b}").into()),
        (BinaryOp::Add, _, _) => {
            return Err(Diagnostic::new(
                "Operands must be two numbers or two strings.",
                span,
            ));
        }
        (op, Number(a), Number(b)) => match op {
            BinaryOp::Subtract => Number(a - b),
            BinaryOp::Multiply => Number(a * b),
            BinaryOp::Divide => Number(a / b),
            BinaryOp::Less => Bool(a < b),
            BinaryOp::LessEqual => Bool(a <= b),
            BinaryOp::Greater => Bool(a > b),
            BinaryOp::GreaterEqual => Bool(a >= b),
            BinaryOp::Add | BinaryOp::Equal | BinaryOp::NotEqual => unreachable!("handled above"),
        },
        _ => return Err(numbers()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    fn run(src: &str) -> Result<String, String> {
        let program = parse(src).map_err(|e| format!("{e:?}"))?;
        let mut out = Vec::new();
        let result = Interpreter::new(&mut out).interpret(&program);
        let out = String::from_utf8(out).unwrap();
        result.map(|()| out).map_err(|e| e.message)
    }

    #[test]
    fn expressions() {
        assert_eq!(
            run("print 1 + 2 * 3; print (1 + 2) * 3; print -4 / 8;").unwrap(),
            "7\n9\n-0.5\n"
        );
        assert_eq!(
            run("print \"a\" + \"b\"; print 1 < 2; print nil == false;").unwrap(),
            "ab\ntrue\nfalse\n"
        );
        assert_eq!(
            run("print nil or \"default\"; print 0 and \"yes\";").unwrap(),
            "default\nyes\n",
            "0 is truthy"
        );
    }

    #[test]
    fn variables_and_scope() {
        let src = "var a = 1; { var a = 2; print a; a = 3; print a; } print a;";
        assert_eq!(run(src).unwrap(), "2\n3\n1\n");
    }

    #[test]
    fn closures_capture_variables_not_values() {
        let src = "
            fun makeCounter() { var n = 0; fun inc() { n = n + 1; return n; } return inc; }
            var c = makeCounter(); c(); print c();
            var d = makeCounter(); print d();";
        assert_eq!(run(src).unwrap(), "2\n1\n");
    }

    #[test]
    fn closures_are_lexically_scoped() {
        // The classic trap from Crafting Interpreters ch. 11: `show` must
        // keep printing the *outer* `a` even after a new `a` is declared
        // in the same block.
        let src = r#"
            var a = "global";
            { fun show() { print a; } show(); var a = "block"; show(); }"#;
        assert_eq!(run(src).unwrap(), "global\nglobal\n");
    }

    #[test]
    fn recursion() {
        let src =
            "fun fib(n) { if (n < 2) return n; return fib(n - 1) + fib(n - 2); } print fib(15);";
        assert_eq!(run(src).unwrap(), "610\n");
    }

    #[test]
    fn runtime_errors() {
        assert_eq!(
            run("print 1 + nil;").unwrap_err(),
            "Operands must be two numbers or two strings."
        );
        assert_eq!(
            run("print -\"x\";").unwrap_err(),
            "Operand must be a number."
        );
        assert_eq!(run("print x;").unwrap_err(), "Undefined variable 'x'.");
        assert_eq!(run("\"f\"();").unwrap_err(), "Can only call functions.");
        assert_eq!(
            run("fun f(a) {} f();").unwrap_err(),
            "Expected 1 arguments but got 0."
        );
    }

    #[test]
    fn deep_recursion_is_a_lox_error_not_a_crash() {
        // Run on a thread with a big stack: the default 2 MiB test-thread
        // stack is too small for 256 nested calls in a debug build.
        let result = std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(|| run("fun f() { f(); } f();"))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(result.unwrap_err(), "Stack overflow.");
    }
}
