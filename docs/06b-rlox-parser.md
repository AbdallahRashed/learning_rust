# Step 6b — The parser and the AST

## Goal

Turn tokens into a tree that the back ends can execute, with good error
messages and no cascades of follow-up errors.

```sh
cargo run -q -p rlox -- ast crates/rlox/examples/counter.lox
```

```text
(fun makeCounter () (var count 0) (fun increment () (= count (+ count 1)) (return count)) (return increment))
(var a (call makeCounter))
...
(block (var i 0) (while (< i 3) (block (block (if (== i 1) (print "one") (print i))) (= i (+ i 1)))))
```

The last line is the `for` loop, already **desugared** into a `while`.

Errors (three independent mistakes, three reports, exit code 65):

```text
error: Expect variable name. (found '=')
 --> bad.lox:1:5
  |
1 | var = 1;
  |     ^
error: Expect ')' after expression. (found ';')
 --> bad.lox:2:13
  |
2 | print (1 + 2;
  |             ^
error: Can't return from top-level code.
 --> bad.lox:3:1
  |
3 | return 3;
  | ^^^^^^
```

## The AST (`ast.rs`)

```rust
pub struct Expr { pub kind: ExprKind, pub span: Span }

pub enum ExprKind {
    Literal(Literal),
    Variable(Ident),
    Assign { target: Ident, value: Box<Expr> },
    Unary  { op: UnaryOp, operand: Box<Expr> },
    Binary { op: BinaryOp, left: Box<Expr>, right: Box<Expr> },
    Logical{ op: LogicalOp, left: Box<Expr>, right: Box<Expr> },
    Call   { callee: Box<Expr>, args: Vec<Expr> },
    Grouping(Box<Expr>),
}

pub enum Stmt { Expression(Expr), Print(Expr), Var { .. }, Block(Vec<Stmt>),
                If { .. }, While { .. }, Function(Rc<FunctionDecl>), Return { .. } }
```

- Every `Expr` has a `Span`, so runtime errors can underline the exact
  expression later.
- The AST **owns** its strings (`Rc<str>`) instead of borrowing the
  source like the tokens do. That's a design choice: the REPL (6c) parses
  each line from a temporary string, but functions defined on one line must
  outlive it. Borrowing would tie the AST's lifetime to each line's text.

## The parser (`parser.rs`)

### Recursive descent = the grammar, written as methods

```text
expression → assignment → or → and → equality → comparison → term → factor → unary → call → primary
```

Each level parses its operands by calling the next (higher-precedence)
level. All four left-associative binary levels share one method that
takes **a function pointer** for the next level and a table of operators:

```rust
fn term(&mut self) -> PResult<Expr> {
    self.binary_level(Self::factor, &[(Minus, BinaryOp::Subtract), (Plus, BinaryOp::Add)])
}
```

### Error recovery

```rust
fn declaration(&mut self) -> Option<Stmt> {
    match self.var_declaration() / self.statement() / ... {
        Ok(stmt) => Some(stmt),
        Err(err) => { self.errors.push(err); self.synchronize(); None }
    }
}
```

Inside a statement, `?` propagates the first syntax error up to
`declaration()`, which **records** it and **synchronizes**: it skips
tokens until a `;` or a keyword that starts a statement, then carries on.
Some errors (invalid assignment target, top-level `return`, more than 255
arguments) don't confuse the parser, so they're recorded without
unwinding at all.

### Desugaring `for`

```text
for (init; cond; incr) body   ⇒   { init; while (cond) { body; incr; } }
```

The back ends never see `for`, so there's one less construct to implement
twice.

### Assignment: decide late

`a = b = 1` is right-associative, and `a.b.c = 1` (in full Lox) can only
be recognised as an assignment when the `=` is reached. So `assignment()`
parses the left side as a normal expression first, then checks it's a
valid target (`ExprKind::Variable`) by **moving** it out with a `match`.

## Rust concepts in this step

### 1. Recursive enums need `Box`

`enum ExprKind { Binary { left: Expr, .. } }` won't compile: *"recursive
type has infinite size"*. `Box<Expr>` is a pointer with a fixed size, so
the enum's size is known. `Vec<Expr>` works for the same reason. In C++
this is `std::unique_ptr<Expr>`, but there you also need a class
hierarchy (`struct BinaryExpr : Expr`) plus `dynamic_cast` or a visitor.

### 2. `match` replaces the Visitor pattern

Printing, interpreting and compiling are all just `match expr.kind { ... }`.
The compiler checks **exhaustiveness**: add `ExprKind::Lambda` and every
`match` that doesn't handle it stops compiling. In C++ the usual
alternative is the Visitor pattern (an `accept()`/`visit()` pair per node
type), or `std::variant` + `std::visit` with overloaded lambdas, which is
much more verbose and gives worse error messages.

### 3. `Display` as a pretty-printer

`impl fmt::Display for Expr` / `Stmt` turns the AST back into
S-expressions. Tests compare strings (`"(- (+ 1 (* 2 3)) (/ 4 (- 5)))"`),
which is much easier to read than nested struct literals.

### 4. Function pointers and method paths

`Self::factor` names a method as a value of type `fn(&mut Self) ->
PResult<Expr>`, so it can be passed around. `ops.iter().find(|(k, _)| *k ==
kind)` destructures tuples inside the closure pattern.

### 5. `Rc<str>` for shared immutable strings

Identifiers and string literals are `Rc<str>`: one allocation, and
cloning bumps a counter. The interpreter clones names constantly when
defining and looking up variables, and this keeps that cheap. (`Rc` is
single-threaded; `Arc` would be the thread-safe version, at the cost of
atomic increments.)

## Tests

7 parser tests (plus 1 for number formatting): precedence and
associativity, every statement type, `for` desugaring (full and
`for(;;)`), spans covering whole expressions, **recovery** (two broken
statements around a good one produce exactly two errors), errors found
during parsing, and lexer + parser errors merged in source order.

## C++ comparison

| | C++ | Rust |
|---|---|---|
| AST node types | class hierarchy + `unique_ptr`, or `std::variant` | `enum` with data + `Box` |
| Operations on nodes | Visitor pattern (double dispatch) | `match`, exhaustiveness-checked |
| Missing case | runtime fallthrough / `default:` | compile error |
| Parse errors | exceptions for unwinding to the sync point | `Result` + `?` to `declaration()` |
| Shared strings | `std::shared_ptr<const std::string>` (2 allocations) | `Rc<str>` (1 allocation) |

## Exercises

1. Add the conditional operator `cond ? a : b` (right-associative, lower
   precedence than `or`). Where in the method chain does it go?
2. Add `break;` inside loops. The parser must reject `break` outside a
   loop. Track loop depth the way `function_depth` is tracked.
3. Replace `binary_level` with a **Pratt parser** (a table of prefix/infix
   parse functions with binding powers). That's what clox uses.
