# Step 6c — The tree-walking interpreter

## Goal

Execute programs by walking the AST, with full Lox semantics: variables,
scopes, control flow, functions, recursion and **closures**. Add a test
suite of `.lox` programs that every later engine must also pass.

```sh
cargo run -q -p rlox -- run crates/rlox/examples/counter.lox
cargo run -q -p rlox                # REPL
```

```text
error: Operands must be numbers.
 --> e.lox:2:10
  |
2 |   return x * 2;
  |          ^^^^^
```

Runtime errors underline the failing expression and exit with code **70**.
The REPL keeps definitions between lines and survives errors.

## Architecture

```text
Interpreter<W: Write> {
    globals: HashMap<Rc<str>, Value>,     ← late-bound top-level names
    env: Option<Rc<Binding>>,             ← locals: a persistent linked list
    scope_depth, call_depth,
    out: W,                               ← `print` target (stdout, or Vec<u8> in tests)
}

execute(&Stmt) -> Result<(), Unwind>      Unwind = Return(Value) | Error(Diagnostic)
evaluate(&Expr) -> Result<Value, Diagnostic>

Value = Nil | Bool | Number(f64) | Str(Rc<str>) | Function(Rc<Closure>) | Native(NativeFn)
Closure { decl: Rc<FunctionDecl>, env }   ← the function + where it was defined
```

### Environments as persistent linked lists

```text
{ var a = 1; fun f() { print a; } var b = 2; }

  env after `b`:  b ──► f ──► a ──► (globals)
                        ▲
  f's closure captured ─┘   (f can never see `b`)
```

Each `var` **pushes a new node** (`Rc<Binding>`) instead of inserting
into a per-block hash map. Nodes are never modified structurally, only
their *values* change (`RefCell<Value>`). This gives the right answer for
the trap from *Crafting Interpreters* chapter 11 (now `scope.lox`):

```lox
var x = "global";
{
  fun show() { print x; }
  show();            // global
  var x = "block";
  show();            // must still print "global"
}
```

With a mutable map per block, the second `show()` would find the new `x`
and print `block`. The book fixes that with an extra *resolver* pass. The
persistent list avoids the bug by construction: `show` holds a pointer to
the list *as it was*. The VM in 6d/6e resolves variables at compile time
and must give the same answers; the shared test suite checks that.

### `return` and errors as values

```rust
enum Unwind { Return(Value), Error(Diagnostic) }
fn execute(&mut self, stmt: &Stmt) -> Result<(), Unwind>
```

`return` inside nested blocks, `if` and `while` unwinds with plain `?` up to
the function call, which turns `Unwind::Return(v)` into the call's value.
Java's jlox throws an exception for `return`. In Rust, control flow
stays visible in the types.

## Rust concepts in this step

### 1. `Rc` + `RefCell`: shared, mutable state without a GC

- `Rc<T>`: several owners, freed when the last one goes away
  (single-threaded `shared_ptr`).
- `RefCell<T>`: mutate through a shared reference, with the borrow rules
  checked **at runtime** (`borrow()` / `borrow_mut()` panic on conflict).
- Together: two closures share one captured variable and both see
  assignments (`closures.lox`: `get`/`set` pair).

### 2. Reference cycles leak

A local recursive function needs a cycle: closure → env → its own binding
→ closure. `Rc` can't free cycles, so those closures leak. This is a
documented limitation: a real implementation needs a tracing garbage
collector (clox has a mark-and-sweep GC). `Weak` doesn't help here
because nothing in the cycle can be the "non-owning" side.

### 3. Hand-written `Debug` for cyclic data

`#[derive(Debug)]` on `Value` would print a closure's environment, which
can contain the closure, and recurse until the stack overflows. `Value`,
`Closure` and `Interpreter` implement `Debug` by hand.

### 4. Generic output: `Interpreter<W: Write>`

`print` writes to `W`. The CLI uses stdout, tests use `Vec<u8>`, and
`rlox::run` uses `&mut dyn Write`. `Write` is implemented for
`&mut W where W: Write + ?Sized`, which is why `&mut dyn Write` works as `W`.

### 5. Saving and restoring state on every path

```rust
let saved = std::mem::replace(&mut self.env, closure.env.clone());
let result = body.iter().try_for_each(|s| self.execute(s));
self.env = saved;                       // runs for Ok, Return *and* Error
```

`mem::replace` swaps in a new value and returns the old one. Capturing
the result *before* restoring is a way to get `finally` behaviour without
exceptions. `try_for_each` stops at the first `Err`, like a loop with `?`.

### 6. Deep recursion: Lox errors instead of crashes, and a big stack

Every Lox call is several nested Rust calls (`call → execute → evaluate →
...`). Unchecked, `fun f() { f(); } f();` would overflow the Rust stack and
**abort the process**. The interpreter counts calls and raises a Lox
`Stack overflow.` error at 256. Even 256 levels are too deep for the 2 MiB
stack of test threads in debug builds, so `rlox::with_big_stack` runs the
interpreter on a thread with a 256 MiB stack (`thread::Builder::stack_size`).
The memory is reserved, but only touched pages are actually used.

## The shared test suite

`tests/programs/*.lox` (14 files) contain their own expectations:

```lox
print 1 + 2;     // expect: 3
two(1);          // expect runtime error: Expected 2 arguments but got 1.
```

`tests/programs.rs` runs each file on **every engine in `Engine::ALL`**
and reports all mismatches at once. Today that's only the tree-walker;
6d adds the VM to the list, so the two implementations are checked
against each other (*differential testing*).

## Performance baseline

`examples/fib.lox` (`fib(30)`, 1.3 million calls), release build:
**0.44 s** on the tree-walker. Step 6e compares the VM against this.

## C++ comparison

| | C++ | Rust |
|---|---|---|
| Shared captured variables | `shared_ptr<Value>` (+ manual cycle handling) | `Rc<RefCell<Value>>`-style bindings |
| Interior mutability rules | none (any `const_cast` / aliasing allowed) | `RefCell` enforces one writer or many readers at runtime |
| `return` from nested statements | exceptions or out-params + flags | `Result<_, Unwind>` with `?` |
| Stack overflow | segfault | Lox error at a depth limit; big stack via `thread::Builder` |
| Values | `std::variant` + `std::visit` | `enum` + `match` |

## Exercises

1. Add a stack trace to runtime errors (`[line 3] in fib`). Where would
   you collect it: in `call()` while unwinding?
2. Add a native `str(x)` that converts any value to a string.
3. Implement classes (chapters 12–13 of the book): `Value::Instance`,
   `this`, methods, initialisers.
4. Replace the `Rc` cycle leak with an arena (`Vec<Binding>` + indices) and
   a simple mark-and-sweep collector.
