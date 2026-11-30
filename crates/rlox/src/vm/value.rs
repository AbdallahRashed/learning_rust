//! Runtime values of the bytecode VM.
//!
//! Separate from the tree-walker's `Value`: the two engines represent
//! functions differently. Here a function is compiled code (`Function`),
//! and a `Closure` pairs it with the variables it captured (`Upvalue`s).

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use super::chunk::Chunk;
use crate::ast::format_number;

#[derive(Clone)]
pub enum Value {
    Nil,
    Bool(bool),
    Number(f64),
    Str(Rc<str>),
    /// Compiled code. Only appears in constant pools: the `Closure`
    /// instruction wraps it into a `Closure` at run time.
    Function(Rc<Function>),
    Closure(Rc<Closure>),
    Native(NativeFn),
}

/// A compiled function: its bytecode and how to call it.
#[derive(Debug)]
pub struct Function {
    pub name: Rc<str>,
    pub arity: usize,
    pub chunk: Chunk,
    /// How many variables it captures from enclosing functions.
    pub upvalue_count: usize,
}

/// A function plus the captured variables it can access.
#[derive(Debug)]
pub struct Closure {
    pub function: Rc<Function>,
    pub upvalues: Vec<Rc<RefCell<Upvalue>>>,
}

/// A captured variable.
///
/// While the variable's function is running, the variable still lives on
/// the VM stack: the upvalue just points at the slot (`Open`), so the
/// function and the closure see the same storage. When the variable goes
/// out of scope, its value moves into the upvalue (`Closed`), and the
/// closure keeps it alive. Every closure sharing the `Rc` sees the change.
#[derive(Debug)]
pub enum Upvalue {
    Open(usize),
    Closed(Value),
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

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Nil, Value::Nil) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Function(a), Value::Function(b)) => Rc::ptr_eq(a, b),
            (Value::Closure(a), Value::Closure(b)) => Rc::ptr_eq(a, b),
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
            Value::Function(func) => write!(f, "<fn {}>", func.name),
            Value::Closure(c) => write!(f, "<fn {}>", c.function.name),
            Value::Native(_) => f.write_str("<native fn>"),
        }
    }
}

/// Hand-written: a derived `Debug` would print closures' captured values,
/// which can contain the closure itself (recursion), and never finish.
impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Str(s) => write!(f, "{s:?}"),
            other => write!(f, "{other}"),
        }
    }
}
