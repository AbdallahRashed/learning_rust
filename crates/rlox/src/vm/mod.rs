//! The bytecode virtual machine: a **stack machine**.
//!
//! Operands are pushed onto a value stack; instructions pop their inputs and
//! push their result. `1 + 2 * 3` runs as:
//!
//! ```text
//! Constant 1   [1]
//! Constant 2   [1, 2]
//! Constant 3   [1, 2, 3]
//! Multiply     [1, 6]
//! Add          [7]
//! ```
//!
//! Local variables are just stack slots (see the compiler), so reading one
//! is an index into a `Vec`, not a walk along an environment chain.

pub mod chunk;
pub mod compiler;
pub mod value;

use std::collections::HashMap;
use std::fmt;
use std::io::Write;
use std::rc::Rc;

use chunk::{Chunk, OpCode};
pub use compiler::compile;
use value::Value;

use crate::diagnostic::Diagnostic;

/// Executes chunks. Globals persist across `run` calls (for the REPL).
pub struct Vm<W: Write> {
    stack: Vec<Value>,
    globals: HashMap<Rc<str>, Value>,
    out: W,
}

impl<W: Write> fmt::Debug for Vm<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vm")
            .field("stack", &self.stack)
            .field("globals", &self.globals.len())
            .finish_non_exhaustive()
    }
}

impl<W: Write> Vm<W> {
    pub fn new(out: W) -> Self {
        Self {
            stack: Vec::with_capacity(256),
            globals: HashMap::new(),
            out,
        }
    }

    /// Execute a chunk until `Return`, or until a runtime error.
    pub fn run(&mut self, chunk: &Chunk) -> Result<(), Diagnostic> {
        let result = self.execute(chunk);
        if result.is_err() {
            self.stack.clear(); // leave a clean VM for the REPL
        }
        result
    }

    fn pop(&mut self) -> Value {
        self.stack.pop().expect("compiler bug: stack underflow")
    }

    fn peek(&self, distance: usize) -> &Value {
        &self.stack[self.stack.len() - 1 - distance]
    }

    fn execute(&mut self, chunk: &Chunk) -> Result<(), Diagnostic> {
        let mut ip = 0;
        loop {
            let at = ip; // where this instruction starts, for error spans
            let error = |message: &str| Diagnostic::new(message, chunk.spans[at]);
            let op = OpCode::from_byte(chunk.code[ip]).expect("compiler bug: bad opcode");
            ip += 1;

            match op {
                OpCode::Constant => {
                    let index = chunk.code[ip];
                    ip += 1;
                    self.stack.push(chunk.constants[usize::from(index)].clone());
                }
                OpCode::Nil => self.stack.push(Value::Nil),
                OpCode::True => self.stack.push(Value::Bool(true)),
                OpCode::False => self.stack.push(Value::Bool(false)),
                OpCode::Pop => {
                    self.pop();
                }
                OpCode::GetLocal => {
                    let slot = usize::from(chunk.code[ip]);
                    ip += 1;
                    self.stack.push(self.stack[slot].clone());
                }
                OpCode::SetLocal => {
                    let slot = usize::from(chunk.code[ip]);
                    ip += 1;
                    // Assignment is an expression: the value stays on the stack.
                    self.stack[slot] = self.peek(0).clone();
                }
                OpCode::GetGlobal | OpCode::DefineGlobal | OpCode::SetGlobal => {
                    let Value::Str(name) = &chunk.constants[usize::from(chunk.code[ip])] else {
                        unreachable!("compiler bug: global name is not a string");
                    };
                    ip += 1;
                    match op {
                        OpCode::GetGlobal => match self.globals.get(name) {
                            Some(value) => self.stack.push(value.clone()),
                            None => return Err(error(&format!("Undefined variable '{name}'."))),
                        },
                        OpCode::DefineGlobal => {
                            let value = self.pop();
                            self.globals.insert(Rc::clone(name), value);
                        }
                        _ => {
                            let value = self.peek(0).clone();
                            match self.globals.get_mut(name) {
                                Some(slot) => *slot = value,
                                None => {
                                    return Err(error(&format!("Undefined variable '{name}'.")));
                                }
                            }
                        }
                    }
                }
                OpCode::Equal => {
                    let b = self.pop();
                    let a = self.pop();
                    self.stack.push(Value::Bool(a == b));
                }
                OpCode::Greater
                | OpCode::GreaterEqual
                | OpCode::Less
                | OpCode::LessEqual
                | OpCode::Subtract
                | OpCode::Multiply
                | OpCode::Divide => {
                    let (Value::Number(a), Value::Number(b)) = (self.peek(1), self.peek(0)) else {
                        return Err(error("Operands must be numbers."));
                    };
                    let (a, b) = (*a, *b);
                    self.stack.truncate(self.stack.len() - 2);
                    self.stack.push(match op {
                        OpCode::Greater => Value::Bool(a > b),
                        OpCode::GreaterEqual => Value::Bool(a >= b),
                        OpCode::Less => Value::Bool(a < b),
                        OpCode::LessEqual => Value::Bool(a <= b),
                        OpCode::Subtract => Value::Number(a - b),
                        OpCode::Multiply => Value::Number(a * b),
                        _ => Value::Number(a / b),
                    });
                }
                OpCode::Add => {
                    let b = self.pop();
                    let a = self.pop();
                    let sum = match (a, b) {
                        (Value::Number(a), Value::Number(b)) => Value::Number(a + b),
                        (Value::Str(a), Value::Str(b)) => Value::Str(format!("{a}{b}").into()),
                        _ => return Err(error("Operands must be two numbers or two strings.")),
                    };
                    self.stack.push(sum);
                }
                OpCode::Not => {
                    let value = self.pop();
                    self.stack.push(Value::Bool(!value.is_truthy()));
                }
                OpCode::Negate => match self.pop() {
                    Value::Number(n) => self.stack.push(Value::Number(-n)),
                    _ => return Err(error("Operand must be a number.")),
                },
                OpCode::Print => {
                    let value = self.pop();
                    writeln!(self.out, "{value}")
                        .map_err(|e| error(&format!("Cannot write output: {e}")))?;
                }
                OpCode::Jump => {
                    ip += 2 + usize::from(chunk.read_u16(ip));
                }
                OpCode::JumpIfFalse => {
                    let distance = usize::from(chunk.read_u16(ip));
                    ip += 2;
                    if !self.peek(0).is_truthy() {
                        ip += distance;
                    }
                }
                OpCode::Loop => {
                    let distance = usize::from(chunk.read_u16(ip));
                    ip = ip + 2 - distance;
                }
                OpCode::Return => return Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    fn run(src: &str) -> Result<String, String> {
        let chunk = compile(&parse(src).unwrap()).map_err(|e| format!("{e:?}"))?;
        let mut out = Vec::new();
        let mut vm = Vm::new(&mut out);
        let result = vm.run(&chunk);
        assert!(
            result.is_err() || vm.stack.is_empty(),
            "stack not balanced: {:?}",
            vm.stack
        );
        drop(vm);
        result
            .map(|()| String::from_utf8(out).unwrap())
            .map_err(|e| e.message)
    }

    #[test]
    fn arithmetic_and_strings() {
        assert_eq!(run("print 1 + 2 * 3 - -4;").unwrap(), "11\n");
        assert_eq!(run("print \"a\" + \"b\" == \"ab\";").unwrap(), "true\n");
    }

    #[test]
    fn locals_globals_and_control_flow() {
        let src = "
            var total = 0;
            { var i = 0; while (i < 5) { var sq = i * i; total = total + sq; i = i + 1; } }
            if (total > 10 and !nil) print total; else print \"small\";";
        assert_eq!(run(src).unwrap(), "30\n");
    }

    #[test]
    fn runtime_errors_point_at_the_instruction() {
        let src = "var x = 1;\nprint x - \"s\";";
        let chunk = compile(&parse(src).unwrap()).unwrap();
        let err = Vm::new(Vec::new()).run(&chunk).unwrap_err();
        assert_eq!(err.message, "Operands must be numbers.");
        assert_eq!(&src[err.span.start..err.span.end], "x - \"s\"");
    }
}
