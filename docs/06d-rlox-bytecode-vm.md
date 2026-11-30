# Step 6d — Bytecode compiler and stack VM

## Goal

A second back end: compile the AST into compact **bytecode** and execute
it on a **stack-based virtual machine**, the design of CPython, Lua, the
JVM, clox and many others. This step covers expressions, global and local
variables, and control flow. Functions and closures come in 6e.

```sh
cargo run -q -p rlox -- disasm script.lox                # show the bytecode
cargo run -q -p rlox -- run --engine vm script.lox
cargo run -q -p rlox -- repl --engine vm
```

```text
{ var a = 1; var b = a + 2; if (b > 2) print b; }

0000    1 Constant            0 '1'      ← a lives in stack slot 0
0002    | GetLocal            0
0004    | Constant            1 '2'
0006    | Add                            ← result is b, in slot 1
0007    | GetLocal            1
0009    | Constant            2 '2'
0011    | Greater
0012    | JumpIfFalse        12 -> 22
0015    | Pop
0016    | GetLocal            1
0018    | Print
0019    | Jump               19 -> 23
0022    | Pop
0023    | Pop                            ← end of block: pop b
0024    | Pop                            ← pop a
0025    | Return
```

## Architecture

```text
src/vm/
  chunk.rs     OpCode (#[repr(u8)]), Chunk { code: Vec<u8>, constants, spans }, disassembler
  compiler.rs  AST → Chunk; resolves locals to stack slots; backpatches jumps
  value.rs     the VM's Value (separate from the tree-walker's)
  mod.rs       Vm { stack: Vec<Value>, globals: HashMap } and the dispatch loop
```

### Compile time vs run time

| | Tree-walker (6c) | VM (6d) |
|---|---|---|
| Local variable read | walk the binding list comparing names | `GetLocal 2` → `stack[2]` |
| `if`/`while` | recursive `execute` calls | conditional jumps over flat bytes |
| Program representation | heap tree of `Box`ed nodes | one `Vec<u8>` + constant pool |
| When names are resolved | every access, at run time | once, at compile time (locals) |

The compiler keeps a `locals: Vec<Local>` that **mirrors the runtime
stack**: `locals[i]` is in slot `i`. Declaring a local emits nothing extra,
because the initializer's value is already on the stack in the right
slot. Ending a scope emits one `Pop` per local.

### Jumps and backpatching

When the compiler reaches `if`, it doesn't yet know how long the
then-branch is. It emits `JumpIfFalse 0xffff`, remembers the operand's
position, compiles the branch, then **patches** the real distance in.
`while` loops jump backwards with `Loop`.

## A bug found by differential testing: NaN

The obvious way to compile `a <= b` is `!(a > b)`, which needs one opcode
less, and it's what clox does. Running the shared test suite with that
version:

```text
nan.lox on Vm:
  expected [..., "false", "false", "false", "false"]   ← tree-walker / IEEE 754
       got [..., "false", "true",  "false", "true"]
```

With NaN, **every** ordered comparison is false, so `NaN <= 1` is false but
`!(NaN > 1)` is true. The two engines disagreed, and the test found it.
The VM now has `LessEqual` and `GreaterEqual` opcodes. (`!=` *can* safely
be `!(==)`.) This is the value of having two implementations and one test
suite: each checks the other.

Until 6e, programs using functions are reported as **skipped** on the VM
(8 of 16); the other 8 run on both engines.

## Performance (first look)

`examples/loop.lox`, 10 million iterations over block locals, release
build, timed with `/usr/bin/time` (`clock()` is a call, so the VM can't
run it until 6e):

| Engine | Time |
|--------|------|
| tree | 1.04 s |
| vm | **0.69 s** |

Only 1.5×: both engines still pay for `Value` clones and enum matching
per operation, and this loop has no function calls (the tree-walker's
slowest part). Step 6e measures `fib(30)`.

## Rust concepts in this step

### 1. `#[repr(u8)]` enums and safe decoding

`op as u8` is free. The other direction is not automatic: a byte like
`200` isn't a valid `OpCode`, and creating an invalid enum value is
**undefined behaviour**. So `OpCode::from_byte` looks the byte up in a
table (`ALL.get(byte as usize)`), and a test checks the table matches the
discriminants. (`unsafe { mem::transmute(byte) }` would skip the check;
not worth it here.)

### 2. `Vec<u8>` as code

Code is a flat byte vector. Operands are read with
`u16::from_be_bytes([code[i], code[i+1]])` and written with
`.to_be_bytes()`, so there are no pointer casts or alignment concerns.
`spans: Vec<Span>` runs parallel to `code`, so runtime errors still point
at source text.

### 3. Fallible conversions: `TryFrom`

`u8::try_from(index)` and `u16::try_from(distance)` turn "too many
constants" and "jump too far" into compile errors instead of silent
truncation (`as u8` would wrap 256 to 0 and corrupt the program).

### 4. `let`-`else` with slice patterns

```rust
let (Value::Number(a), Value::Number(b)) = (self.peek(1), self.peek(0)) else {
    return Err(error("Operands must be numbers."));
};
```

The type check and the extraction happen in one pattern, before anything
is popped.

### 5. Module directories

`src/vm/mod.rs` declares `pub mod chunk; pub mod compiler; pub mod value;`
and re-exports `compile` (`pub use compiler::compile`). Callers write
`rlox::vm::compile`, not the full path.

## C++ comparison

| | C++ | Rust |
|---|---|---|
| Opcode enum ↔ byte | `static_cast<OpCode>(byte)`: invalid values silently allowed | table lookup → `Option<OpCode>` |
| Dispatch loop | `switch` (or computed goto, a GCC extension) | `match`, exhaustive |
| Narrowing operands | implicit, silent | `try_from` → explicit error |
| Value stack | `std::vector<Value>` + manual refcounts / GC | `Vec<Value>`, `Rc` drops automatically on `pop` |

## Exercises

1. Add `ConstantLong` with a 3-byte index so chunks can hold more than 256
   constants.
2. Fold constant expressions at compile time (`1 + 2` → `Constant 3`).
   Which test proves you didn't break `"a" + 1` errors?
3. Store `Number` constants inline in the bytecode (`Number f64`, 8
   operand bytes) and measure the loop benchmark again.
