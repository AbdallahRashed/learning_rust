//! The bytecode virtual machine: a **stack machine** with call frames.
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
//! A function call doesn't recurse in Rust. It pushes a [`CallFrame`]: a
//! window onto the same value stack, starting at the callee.
//!
//! ```text
//! fib(3) calling fib(2):
//!
//! stack:  [<script>] [fib, 3, ...temps] [fib, 2, ...]
//!          frame 0    frame 1 (base=1)   frame 2 (base=k)
//!                     slot 0 = fib, slot 1 = n
//! ```

pub mod chunk;
pub mod compiler;
pub mod value;

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::io::Write;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use chunk::OpCode;
pub use compiler::compile;
use value::{Closure, Function, NativeFn, Upvalue, Value};

use crate::diagnostic::{Diagnostic, Span};
use crate::tree::MAX_CALL_DEPTH;

/// One active function call.
#[derive(Debug)]
struct CallFrame {
    closure: Rc<Closure>,
    /// Index of the next instruction in `closure.function.chunk`.
    ip: usize,
    /// Stack index of slot 0 (the callee); locals are `base + slot`.
    base: usize,
}

/// Executes compiled scripts. Globals persist across `run` calls (for the
/// REPL).
pub struct Vm<W: Write> {
    stack: Vec<Value>,
    frames: Vec<CallFrame>,
    globals: HashMap<Rc<str>, Value>,
    /// Upvalues still pointing into the stack, so that closures capturing
    /// the same variable share one upvalue.
    open_upvalues: Vec<Rc<RefCell<Upvalue>>>,
    out: W,
}

impl<W: Write> fmt::Debug for Vm<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vm")
            .field("stack", &self.stack)
            .field("frames", &self.frames.len())
            .field("globals", &self.globals.len())
            .finish_non_exhaustive()
    }
}

impl<W: Write> Vm<W> {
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
            stack: Vec::with_capacity(1024),
            frames: Vec::with_capacity(64),
            globals,
            open_upvalues: Vec::new(),
            out,
        }
    }

    /// Execute a compiled script until it returns, or until a runtime error.
    pub fn run(&mut self, script: Rc<Function>) -> Result<(), Diagnostic> {
        let closure = Rc::new(Closure {
            function: script,
            upvalues: Vec::new(),
        });
        self.stack.push(Value::Closure(Rc::clone(&closure)));
        self.frames.push(CallFrame {
            closure,
            ip: 0,
            base: self.stack.len() - 1,
        });
        let result = self.execute();
        if result.is_err() {
            // Leave a clean VM for the REPL. Close upvalues *first*: a
            // closure that escaped (e.g. into a global) may still point at
            // stack slots that the next run will reuse. Closing copies the
            // values out while the stack still holds them, and empties
            // `open_upvalues`.
            self.close_upvalues(0);
            self.stack.clear();
            self.frames.clear();
        }
        result
    }

    fn pop(&mut self) -> Value {
        self.stack.pop().expect("compiler bug: stack underflow")
    }

    fn peek(&self, distance: usize) -> &Value {
        &self.stack[self.stack.len() - 1 - distance]
    }

    /// The dispatch loop.
    ///
    /// The outer loop runs once per frame switch (call or return): it
    /// loads the current frame's code and `ip` into locals. The inner loop
    /// executes instructions using only those locals, which is fast and
    /// keeps the borrow checker happy (the code is borrowed from a local
    /// `Rc`, not from `self.frames`, so `self` stays free to mutate).
    fn execute(&mut self) -> Result<(), Diagnostic> {
        'frames: loop {
            let frame = self.frames.last().expect("a frame is running");
            let closure = Rc::clone(&frame.closure);
            let chunk = &closure.function.chunk;
            let base = frame.base;
            let mut ip = frame.ip;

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
                        let slot = base + usize::from(chunk.code[ip]);
                        ip += 1;
                        self.stack.push(self.stack[slot].clone());
                    }
                    OpCode::SetLocal => {
                        let slot = base + usize::from(chunk.code[ip]);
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
                                None => {
                                    return Err(error(&format!("Undefined variable '{name}'.")));
                                }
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
                                        return Err(error(&format!(
                                            "Undefined variable '{name}'."
                                        )));
                                    }
                                }
                            }
                        }
                    }
                    OpCode::GetUpvalue => {
                        let index = usize::from(chunk.code[ip]);
                        ip += 1;
                        let value = match &*closure.upvalues[index].borrow() {
                            Upvalue::Open(slot) => self.stack[*slot].clone(),
                            Upvalue::Closed(value) => value.clone(),
                        };
                        self.stack.push(value);
                    }
                    OpCode::SetUpvalue => {
                        let index = usize::from(chunk.code[ip]);
                        ip += 1;
                        let value = self.peek(0).clone();
                        match &mut *closure.upvalues[index].borrow_mut() {
                            Upvalue::Open(slot) => self.stack[*slot] = value,
                            Upvalue::Closed(stored) => *stored = value,
                        }
                    }
                    OpCode::CloseUpvalue => {
                        self.close_upvalues(self.stack.len() - 1);
                        self.pop();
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
                        let (Value::Number(a), Value::Number(b)) = (self.peek(1), self.peek(0))
                        else {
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
                    OpCode::Closure => {
                        let Value::Function(function) =
                            &chunk.constants[usize::from(chunk.code[ip])]
                        else {
                            unreachable!("compiler bug: Closure operand is not a function");
                        };
                        ip += 1;
                        let mut upvalues = Vec::with_capacity(function.upvalue_count);
                        for _ in 0..function.upvalue_count {
                            let is_local = chunk.code[ip] == 1;
                            let index = usize::from(chunk.code[ip + 1]);
                            ip += 2;
                            upvalues.push(if is_local {
                                self.capture_upvalue(base + index)
                            } else {
                                Rc::clone(&closure.upvalues[index])
                            });
                        }
                        let function = Rc::clone(function);
                        self.stack
                            .push(Value::Closure(Rc::new(Closure { function, upvalues })));
                    }
                    OpCode::Call => {
                        let argc = usize::from(chunk.code[ip]);
                        ip += 1;
                        // Save where to continue in *this* frame.
                        self.frames.last_mut().expect("a frame is running").ip = ip;
                        if self.call(argc, chunk.spans[at])? {
                            continue 'frames; // a Lox function: switch to its frame
                        }
                    }
                    OpCode::Return => {
                        let result = self.pop();
                        // Locals of this frame captured by closures move to the heap.
                        self.close_upvalues(base);
                        self.frames.pop();
                        self.stack.truncate(base);
                        if self.frames.is_empty() {
                            return Ok(()); // the script itself returned
                        }
                        self.stack.push(result);
                        continue 'frames;
                    }
                }
            }
        }
    }

    /// Call the value below the top `argc` stack values. Returns `true` if a
    /// new frame was pushed (a Lox function), `false` if the call already
    /// finished (a native function).
    fn call(&mut self, argc: usize, span: Span) -> Result<bool, Diagnostic> {
        let callee = self.peek(argc).clone();
        let arity_error = |arity: usize| {
            Diagnostic::new(format!("Expected {arity} arguments but got {argc}."), span)
        };
        match callee {
            Value::Closure(closure) => {
                if closure.function.arity != argc {
                    return Err(arity_error(closure.function.arity));
                }
                // Same limit as the tree-walker (+1: the script's own frame).
                if self.frames.len() > MAX_CALL_DEPTH {
                    return Err(Diagnostic::new("Stack overflow.", span));
                }
                self.frames.push(CallFrame {
                    closure,
                    ip: 0,
                    base: self.stack.len() - argc - 1,
                });
                Ok(true)
            }
            Value::Native(native) => {
                if native.arity != argc {
                    return Err(arity_error(native.arity));
                }
                let args_start = self.stack.len() - argc;
                let result = (native.func)(&self.stack[args_start..]);
                self.stack.truncate(args_start - 1); // args and the callee
                self.stack.push(result);
                Ok(false)
            }
            _ => Err(Diagnostic::new("Can only call functions.", span)),
        }
    }

    /// Get the upvalue for stack `slot`, reusing an open one if another
    /// closure already captured the same variable: closures that capture
    /// the same variable must share it.
    fn capture_upvalue(&mut self, slot: usize) -> Rc<RefCell<Upvalue>> {
        let existing = self
            .open_upvalues
            .iter()
            .find(|upvalue| matches!(*upvalue.borrow(), Upvalue::Open(s) if s == slot));
        if let Some(upvalue) = existing {
            return Rc::clone(upvalue);
        }
        let upvalue = Rc::new(RefCell::new(Upvalue::Open(slot)));
        self.open_upvalues.push(Rc::clone(&upvalue));
        upvalue
    }

    /// Close every open upvalue at or above stack index `from`: copy the
    /// variable's current value out of the stack into the upvalue.
    fn close_upvalues(&mut self, from: usize) {
        let stack = &self.stack;
        self.open_upvalues.retain(|upvalue| {
            let mut upvalue = upvalue.borrow_mut();
            match *upvalue {
                Upvalue::Open(slot) if slot >= from => {
                    *upvalue = Upvalue::Closed(stack[slot].clone());
                    false // no longer open: remove from the list
                }
                _ => true,
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    fn run(src: &str) -> Result<String, String> {
        let script = compile(&parse(src).unwrap()).map_err(|e| format!("{e:?}"))?;
        let mut out = Vec::new();
        let mut vm = Vm::new(&mut out);
        let result = vm.run(script);
        assert!(
            vm.stack.is_empty() && vm.frames.is_empty(),
            "VM not reset: {vm:?}"
        );
        assert!(vm.open_upvalues.is_empty(), "upvalues left open");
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
    fn calls_and_recursion() {
        let src =
            "fun fib(n) { if (n < 2) return n; return fib(n - 1) + fib(n - 2); } print fib(15);";
        assert_eq!(run(src).unwrap(), "610\n");
        assert_eq!(run("print clock() > 0;").unwrap(), "true\n");
    }

    #[test]
    fn closures_share_and_outlive_captured_variables() {
        let src = "
            fun pair() {
              var n = 0;
              fun inc() { n = n + 1; return n; }
              fun get() { return n; }
              inc(); inc();
              print get();      // both closures share one upvalue (still open)
              return inc;
            }
            var inc = pair();   // n is now closed, owned by the closures
            print inc();";
        assert_eq!(run(src).unwrap(), "2\n3\n");
    }

    #[test]
    fn deep_recursion_needs_no_big_rust_stack() {
        // Unlike the tree-walker, VM calls don't recurse in Rust, so this
        // runs fine on the normal 2 MiB test thread.
        assert_eq!(run("fun f() { f(); } f();").unwrap_err(), "Stack overflow.");
    }

    #[test]
    fn closures_survive_a_runtime_error_in_the_repl() {
        // REPL scenario (found in code review): a closure escapes into a
        // global, then the same line fails at runtime. The closure's
        // upvalue was still *open* (pointing at a stack slot). The next
        // line reuses those slots, so the closure must not see them.
        let mut out = Vec::new();
        let mut vm = Vm::new(&mut out);
        let line = |src: &str| compile(&parse(src).unwrap()).unwrap();
        vm.run(line("var f;")).unwrap();
        let err = vm
            .run(line(r#"{ var a = 1; var b = 2; var x = "captured"; fun g() { print x; } f = g; nil + 1; }"#))
            .unwrap_err();
        assert_eq!(err.message, "Operands must be two numbers or two strings.");
        vm.run(line(
            r#"{ var p = "p"; var q = "q"; var r = "wrong"; f(); }"#,
        ))
        .unwrap();
        drop(vm);
        assert_eq!(String::from_utf8(out).unwrap(), "captured\n");
    }

    #[test]
    fn runtime_errors_point_at_the_instruction() {
        let src = "var x = 1;\nprint x - \"s\";";
        let script = compile(&parse(src).unwrap()).unwrap();
        let err = Vm::new(Vec::new()).run(script).unwrap_err();
        assert_eq!(err.message, "Operands must be numbers.");
        assert_eq!(&src[err.span.start..err.span.end], "x - \"s\"");
    }
}
