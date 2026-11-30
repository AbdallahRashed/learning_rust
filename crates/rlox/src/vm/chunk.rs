//! Bytecode: the instruction set, a chunk of compiled code, and a
//! disassembler to read it.
//!
//! ```text
//! print 1 + 2 * 3;
//!
//! 0000    1 Constant           0 '1'
//! 0002    | Constant           1 '2'
//! 0004    | Constant           2 '3'
//! 0006    | Multiply
//! 0007    | Add
//! 0008    | Print
//! ```
//!
//! Instructions are one opcode byte, sometimes followed by operand bytes
//! (a constant index, a stack slot, a jump distance). Compact, contiguous
//! and cache-friendly, unlike the AST's tree of heap nodes.

use std::fmt::Write;

use super::value::Value;
use crate::diagnostic::{Span, line_col};

/// One byte per opcode. `#[repr(u8)]` fixes the representation so that
/// `op as u8` is free; going back from a byte needs [`OpCode::from_byte`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpCode {
    /// `Constant idx`: push `constants[idx]`.
    Constant,
    Nil,
    True,
    False,
    Pop,
    /// `GetLocal slot` / `SetLocal slot`: stack slot relative to the frame.
    GetLocal,
    SetLocal,
    /// `GetGlobal idx` etc.: `constants[idx]` is the variable's name.
    GetGlobal,
    DefineGlobal,
    SetGlobal,
    Equal,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
    Add,
    Subtract,
    Multiply,
    Divide,
    Not,
    Negate,
    Print,
    /// `Jump hi lo`: ip += distance (forward).
    Jump,
    /// `JumpIfFalse hi lo`: jump if the top of the stack is falsey (no pop).
    JumpIfFalse,
    /// `Loop hi lo`: ip -= distance (backward).
    Loop,
    /// `Call argc`: call the value below the `argc` arguments.
    Call,
    /// `Closure idx (is_local index)*`: wrap function `constants[idx]` in a
    /// closure, capturing `upvalue_count` variables. `is_local = 1`: a local
    /// slot of the enclosing function; `0`: one of its upvalues.
    Closure,
    GetUpvalue,
    SetUpvalue,
    /// Move the local on top of the stack into its upvalue, then pop it.
    CloseUpvalue,
    /// Return from the current function with the value on top of the stack.
    Return,
}

impl OpCode {
    /// Every opcode, in discriminant order (checked by a test).
    const ALL: [OpCode; 31] = {
        use OpCode::*;
        [
            Constant,
            Nil,
            True,
            False,
            Pop,
            GetLocal,
            SetLocal,
            GetGlobal,
            DefineGlobal,
            SetGlobal,
            Equal,
            Greater,
            GreaterEqual,
            Less,
            LessEqual,
            Add,
            Subtract,
            Multiply,
            Divide,
            Not,
            Negate,
            Print,
            Jump,
            JumpIfFalse,
            Loop,
            Call,
            Closure,
            GetUpvalue,
            SetUpvalue,
            CloseUpvalue,
            Return,
        ]
    };

    /// Decode a byte. Safe Rust can't just reinterpret a `u8` as an enum
    /// (bytes ≥ 31 would be invalid values: undefined behaviour), so we
    /// look it up in a table instead.
    pub fn from_byte(byte: u8) -> Option<OpCode> {
        Self::ALL.get(usize::from(byte)).copied()
    }
}

/// A unit of compiled code.
#[derive(Debug, Default)]
pub struct Chunk {
    pub code: Vec<u8>,
    pub constants: Vec<Value>,
    /// Source span of each byte in `code`, for runtime error messages.
    pub spans: Vec<Span>,
}

impl Chunk {
    pub fn write(&mut self, byte: u8, span: Span) {
        self.code.push(byte);
        self.spans.push(span);
    }

    pub fn write_op(&mut self, op: OpCode, span: Span) {
        self.write(op as u8, span);
    }

    /// Add a constant and return its index, or `None` if the chunk is full
    /// (indices are one byte).
    pub fn add_constant(&mut self, value: Value) -> Option<u8> {
        let index = u8::try_from(self.constants.len()).ok()?;
        self.constants.push(value);
        Some(index)
    }

    pub fn read_u16(&self, offset: usize) -> u16 {
        u16::from_be_bytes([self.code[offset], self.code[offset + 1]])
    }

    /// Human-readable listing (`rlox disasm`), followed by the listings of
    /// every function defined in this chunk. `source` is used to show line
    /// numbers.
    pub fn disassemble(&self, name: &str, source: &str) -> String {
        let mut out = format!("== {name} ==\n");
        let mut offset = 0;
        let mut last_line = 0;
        while offset < self.code.len() {
            let (line, _) = line_col(source, self.spans[offset].start);
            if line == last_line {
                let _ = write!(out, "{offset:04}    | ");
            } else {
                let _ = write!(out, "{offset:04} {line:>4} ");
                last_line = line;
            }
            let (text, next) = self.instruction(offset);
            let _ = writeln!(out, "{text}");
            offset = next;
        }
        for constant in &self.constants {
            if let Value::Function(function) = constant {
                out.push('\n');
                out.push_str(
                    &function
                        .chunk
                        .disassemble(&format!("<fn {}>", function.name), source),
                );
            }
        }
        out
    }

    /// One instruction as text, and the offset of the next one.
    pub fn instruction(&self, offset: usize) -> (String, usize) {
        let Some(op) = OpCode::from_byte(self.code[offset]) else {
            return (format!("<bad opcode {}>", self.code[offset]), offset + 1);
        };
        use OpCode::*;
        match op {
            Constant | GetGlobal | DefineGlobal | SetGlobal => {
                let index = self.code[offset + 1];
                let value = &self.constants[usize::from(index)];
                (
                    format!("{:<16} {index:>4} '{value}'", format!("{op:?}")),
                    offset + 2,
                )
            }
            GetLocal | SetLocal | GetUpvalue | SetUpvalue | Call => (
                format!("{:<16} {:>4}", format!("{op:?}"), self.code[offset + 1]),
                offset + 2,
            ),
            Closure => {
                let index = self.code[offset + 1];
                let value = &self.constants[usize::from(index)];
                let mut text = format!("{:<16} {index:>4} {value}", "Closure");
                let count = match value {
                    Value::Function(f) => f.upvalue_count,
                    _ => 0,
                };
                let mut next = offset + 2;
                for _ in 0..count {
                    let kind = if self.code[next] == 1 {
                        "local"
                    } else {
                        "upvalue"
                    };
                    let _ = write!(text, " [{kind} {}]", self.code[next + 1]);
                    next += 2;
                }
                (text, next)
            }
            Jump | JumpIfFalse | Loop => {
                let distance = usize::from(self.read_u16(offset + 1));
                let target = if op == Loop {
                    offset + 3 - distance
                } else {
                    offset + 3 + distance
                };
                (
                    format!("{:<16} {offset:>4} -> {target}", format!("{op:?}")),
                    offset + 3,
                )
            }
            _ => (format!("{op:?}"), offset + 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opcode_table_matches_discriminants() {
        for (i, op) in OpCode::ALL.iter().enumerate() {
            assert_eq!(*op as usize, i, "{op:?} is out of order in OpCode::ALL");
        }
        assert_eq!(
            OpCode::from_byte(OpCode::Return as u8),
            Some(OpCode::Return)
        );
        assert_eq!(OpCode::from_byte(200), None);
    }

    #[test]
    fn constant_pool_is_limited_to_one_byte() {
        let mut chunk = Chunk::default();
        for i in 0..256 {
            assert_eq!(
                chunk.add_constant(Value::Number(f64::from(i))),
                Some(i as u8)
            );
        }
        assert_eq!(chunk.add_constant(Value::Nil), None);
    }
}
