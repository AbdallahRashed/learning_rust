# Step 6e — Functions and closures in the VM, differential testing, benchmarks

## Goal

Complete the bytecode VM: function calls with **call frames**, native
functions, and **closures** using clox's *upvalue* design. Then run the
whole test suite on both engines with nothing skipped, and compare their
performance.

```sh
cargo run -q -p rlox -- disasm closure.lox
cargo run -q -p rlox --release -- run --engine vm crates/rlox/examples/fib.lox
```

```text
== <fn makeCounter> ==
0000    2 Constant            0 '0'                       var count = 0  (slot 1)
0002    3 Closure             1 <fn increment> [local 1]  capture slot 1
0006    7 GetLocal            2                           increment (slot 2)
0008    | Return                                          closes the upvalue for count

== <fn increment> ==
0000    4 GetUpvalue          0                           count
0002    | Constant            0 '1'
0004    | Add
0005    | SetUpvalue          0                           count = count + 1
0007    | Pop
0008    5 GetUpvalue          0
0010    | Return
```

## Call frames

```text
fib(3) calling fib(2):

stack:  [<script>] [fib, 3, ...temps] [fib, 2, ...]
         frame 0    frame 1 (base=1)   frame 2 (base=k)
                    slot 0 = fib, slot 1 = n
```

- `Call argc` checks the callee and arity, then pushes
  `CallFrame { closure, ip: 0, base }`. The arguments are **already in
  place** as the callee's first locals, so nothing is copied.
- `Return` pops the result, closes upvalues of the frame, truncates the
  stack to `base`, pops the frame and pushes the result.
- **No Rust recursion**: a Lox call is a `Vec::push`. The VM's
  stack-overflow test runs on a normal 2 MiB test thread. The tree-walker
  needs a 256 MiB thread for the same program.

### The dispatch loop and the borrow checker

```rust
'frames: loop {
    let closure = Rc::clone(&self.frames.last().unwrap().closure);
    let chunk = &closure.function.chunk;     // borrowed from a *local* Rc
    let mut ip = frame.ip;
    loop {
        match op {
            Call   => { save ip; push frame;  continue 'frames; }
            Return => { pop frame;            continue 'frames; }
            ...    // everything else uses `chunk` and `ip` directly
        }
    }
}
```

If `chunk` were borrowed from `self.frames`, the loop couldn't push to
`self.stack` (one `&mut self` and one `&self` at the same time). Cloning the
`Rc` once per **frame switch** gives an independent borrow, and labelled
`continue 'frames` reloads it after a call or return. Here the borrow
checker effectively chose the design, and it's also the fast design: the
hot loop works on locals.

## Closures and upvalues

A local captured by a closure can't stay on the stack forever, because
the function returns and its stack window is reused. clox's solution:

```text
while makeCounter runs:      after makeCounter returns:

stack: [.. count=0 ..]        stack: [..]
              ▲
  Upvalue::Open(slot) ──┘      Upvalue::Closed(0)   ← value moved into the upvalue
              ▲                       ▲
  increment.upvalues[0]        increment.upvalues[0]   (Rc<RefCell<Upvalue>>)
```

- **Open** while the variable's function is running: reads and writes go to
  the stack slot, so the function and its closures share it.
- **Closed** (`CloseUpvalue` at block end, or `Return`): the value moves
  into the upvalue, which the closures keep alive through `Rc`.
- `open_upvalues` ensures two closures capturing the same variable get
  **the same** upvalue (`upvalues.lox`: siblings at different nesting levels).

### Resolving upvalues at compile time

The compiler keeps a **stack of `FnState`s**, one per function being
compiled. A variable that isn't local is looked up in the enclosing
function, recursively:

```text
fun outer() { var x; fun middle() { fun inner() { return x; } } }

inner: not local → middle? not local → outer: local slot 1
  middle.upvalues = [local 1]       (Closure … [local 1])
  inner.upvalues  = [upvalue 0]     (Closure … [upvalue 0])  ← a chain
```

Locals that are captured are marked, and `end_scope` emits
`CloseUpvalue` instead of `Pop` for them. Both cases are unit-tested
against exact bytecode.

## Differential testing: both engines, every program

`tests/programs/` now has **17 programs**, and all run on both engines,
with the "skipped" mechanism from 6d removed. The new `upvalues.lox`
covers the VM-specific edge cases: self-recursive local functions
(captured as an upvalue of themselves), captured parameters, assignment
after closing, sharing across nesting levels, a fresh closed variable per
loop iteration, and mutual recursion through late-bound globals. The two
engines use completely different mechanisms (persistent environment
lists vs stack slots + upvalues) and must print identical output.

## Benchmarks

Release build, same machine, best of 3 (`examples/`):

| Program | tree-walker | VM | VM speed-up | CPython 3.12 |
|---------|-------------|-----|-------------|--------------|
| `fib(30)` (1.3 M calls) | 0.45 s | **0.26 s** | 1.7× | 0.08 s |
| `loop` (10 M iterations) | 1.01 s | **0.72 s** | 1.4× | 0.74 s |

**Where does the VM lose to CPython on `fib`?** `perf` isn't available
unprivileged here, so I tested the obvious suspect instead: globals are
looked up by name on every call (`fib` twice per call) in a `HashMap` with
std's SipHash (a DoS-resistant, deliberately slow hash). Swapping in a
hand-written FxHash took `fib` from 0.26 s to 0.24 s, only **9%**, so
hashing isn't the main cost and the change wasn't kept. The remaining
costs are structural: every `Value` clone and drop of a closure touches
an `Rc` count, each call clones the callee and allocates nothing but
checks a lot, and CPython 3.12 has a *specializing adaptive interpreter*
with years of tuning. See the exercises.

## A bug found in code review: open upvalues after a runtime error

The VM is reused across REPL lines, so after a runtime error it resets
itself. The first version did:

```rust
self.stack.clear();
self.open_upvalues.clear();   // forgets the list... but the upvalues stay Open(slot)
```

A closure that had already escaped (stored in a global) still held
`Upvalue::Open(3)`. On the next line, slot 3 belonged to a *different*
local, so the closure silently read the wrong variable:

```text
> var f;
> { var a = 1; var b = 2; var x = "captured"; fun g() { print x; } f = g; nil + 1; }
error: Operands must be two numbers or two strings.
> { var p = "p"; var q = "q"; var r = "wrong"; f(); }
wrong                  ← should be "captured" (the tree-walker gets it right)
```

The fix is `self.close_upvalues(0)` **before** clearing the stack, which
copies every captured value out while it's still there. A regression test
(`closures_survive_a_runtime_error_in_the_repl`) reproduces the exact
session. The differential suite couldn't find this: it runs each program
on a fresh engine and stops at the first error. Index-based upvalues
meant the result was a wrong value rather than memory corruption. With
clox's raw `Value*` pointers, the same mistake is a dangling pointer.

## Rust concepts in this step

### 1. `Rc<RefCell<Upvalue>>`: shared, mutable, single-threaded

The upvalue is shared by every closure that captures the variable (`Rc`)
and is mutated when closed or assigned (`RefCell`). `borrow()` /
`borrow_mut()` are runtime-checked, and holding a `borrow()` while calling
`borrow_mut()` would panic, so the VM keeps borrows to single expressions.

### 2. `Vec::retain` with a mutating closure

```rust
self.open_upvalues.retain(|upvalue| {
    let mut upvalue = upvalue.borrow_mut();
    match *upvalue {
        Upvalue::Open(slot) if slot >= from => { *upvalue = Upvalue::Closed(stack[slot].clone()); false }
        _ => true,
    }
});
```

Closing and removing happens in one pass. The closure borrows `stack`
immutably while `self.open_upvalues` is borrowed mutably. That works
because they're **different fields**: `let stack = &self.stack;` first,
then a disjoint borrow.

### 3. Labelled loops

`continue 'frames` jumps to the next iteration of the *outer* loop from
inside a `match` inside the inner loop, with no flags.

### 4. Recursion in the compiler, iteration in the VM

`resolve_upvalue` is naturally recursive (one level per enclosing
function, so shallow). The VM's execution of Lox calls is iterative, so
deep Lox recursion can't overflow the Rust stack. Choosing where
recursion is safe is a design decision.

## C++ comparison

| | C++ (clox is C) | Rust |
|---|---|---|
| Upvalue pointing into the stack | `Value* location` raw pointer; dangles if the stack reallocates (clox uses a fixed-size array to avoid that) | `Open(usize)` index into a growable `Vec`, can't dangle |
| Shared ownership of closed values | manual GC (clox: mark-sweep) | `Rc` (but cycles leak; see 6c) |
| Frame switch | pointer to current frame, raw `ip` pointer | locals reloaded per `'frames` iteration; borrow checker enforces separation |
| Native functions | function pointers | `fn(&[Value]) -> Value` pointers, same cost |

## Exercises

1. **Faster globals**: resolve global names to indices at compile time
   (`GetGlobal slot` into a `Vec<Value>`), and measure `fib` again.
2. **NaN-boxing**: pack every `Value` into a single `u64` (pointers in the
   NaN payload). Needs `unsafe`, and is the standard trick of fast VMs.
3. **Superinstructions**: fuse common sequences (`GetLocal; Constant; Add`)
   into one opcode. Use `rlox disasm` on `fib.lox` to pick candidates.
4. **Stack traces**: on a runtime error, walk `self.frames` and print
   `[line N] in fib` for each frame.
5. **Classes**: add `Class`, `Instance`, `BoundMethod` values and the
   `GetProperty`/`SetProperty`/`Invoke` opcodes (Crafting Interpreters
   ch. 27–29), on **both** engines, with programs in `tests/programs/`.
