# Step 6a — `rlox`: the language and the lexer (`crates/rlox`)

## The project

`rlox` implements **Lox**, the small scripting language from Robert
Nystrom's free book [*Crafting Interpreters*](https://craftinginterpreters.com).
It gets two complete back ends, so the classic implementation strategies
can be compared on the same programs:

```text
                       ┌──► 6c tree-walking interpreter (walks the AST)
source ─► 6a lexer ─► 6b parser ─► AST
                       └──► 6d/6e compiler ─► bytecode ─► stack VM
```

| Step | Builds | Main Rust topics |
|------|--------|------------------|
| 6a | lexer + diagnostics | lifetimes on borrowed tokens, `Iterator`, byte vs char handling |
| 6b | parser → AST | recursive enums + `Box`, recursive descent, error recovery |
| 6c | tree-walking interpreter | `Rc`, `RefCell`, closures, `Result` for control flow |
| 6d | bytecode compiler + VM | `#[repr(u8)]` opcodes, stack machine, disassembler |
| 6e | functions + closures in the VM | call frames, upvalues, differential testing, benchmarks |

## The language

```lox
// Lox: dynamically typed, C-like syntax, first-class functions.
fun makeCounter() {
  var count = 0;
  fun increment() {
    count = count + 1;      // captures `count` from the enclosing call
    return count;
  }
  return increment;
}

var counter = makeCounter();
print counter();   // 1
print counter();   // 2

for (var i = 0; i < 3; i = i + 1) {
  if (i == 1) print "one"; else print i;
}
```

**Values:** `nil`, booleans, numbers (64-bit floats), strings, functions.
**Truthiness:** only `nil` and `false` are falsey.
**Not included:** classes/`this`/`super` (they're reserved words, so the
parser can give a clear error), which is an exercise after 6e.

Grammar (implemented in 6b):

```text
program     → declaration* EOF
declaration → "fun" function | "var" IDENT ( "=" expression )? ";" | statement
function    → IDENT "(" ( IDENT ( "," IDENT )* )? ")" block
statement   → expression ";" | "print" expression ";" | block
            | "if" "(" expression ")" statement ( "else" statement )?
            | "while" "(" expression ")" statement
            | "for" "(" ( varDecl | exprStmt | ";" ) expression? ";" expression? ")" statement
            | "return" expression? ";"
block       → "{" declaration* "}"
expression  → assignment
assignment  → IDENT "=" assignment | or
or          → and ( "or" and )*
and         → equality ( "and" equality )*
equality    → comparison ( ( "!=" | "==" ) comparison )*
comparison  → term ( ( ">" | ">=" | "<" | "<=" ) term )*
term        → factor ( ( "-" | "+" ) factor )*
factor      → unary ( ( "/" | "*" ) unary )*
unary       → ( "!" | "-" ) unary | call
call        → primary ( "(" arguments? ")" )*
primary     → NUMBER | STRING | "true" | "false" | "nil" | IDENT | "(" expression ")"
```

## This step: lexer + diagnostics

```sh
cargo run -q -p rlox -- tokens script.lox
```

```text
   1:1   Var          var
   1:5   Identifier   answer
   1:12  Equal        =
   ...
error: Unexpected character '@'.
 --> /tmp/t.lox:2:12
  |
2 | print "hi" @ answer;
  |            ^
```

Exit code **65** on a syntax error (the `sysexits.h` convention clox uses).

### Files

- `diagnostic.rs`: `Span` (byte range), `Diagnostic` (message + span),
  `render()` in rustc's format, `line_col()`.
- `lexer.rs`: `TokenKind`, `Token<'src>`, `Lexer<'src>: Iterator`,
  `tokenize()`.
- `main.rs`: clap **subcommands** (`rlox tokens FILE`); later steps add
  `ast` and `run`.

## Rust concepts in this step

### 1. Tokens that borrow the source

```rust
pub struct Token<'src> { pub kind: TokenKind, pub lexeme: &'src str, pub span: Span }
```

The lexer never copies text: `lexeme` is a slice of the source.
Tokenizing a 1 MB file allocates only the `Vec<Token>`. The `'src`
lifetime makes the compiler reject this:

```rust
let tokens = { let src = std::fs::read_to_string("x.lox")?; tokenize(&src).0 };
//                                                           ^^^^ `src` does not live long enough
```

In C++, `std::string_view` tokens over a `std::string` compile in the same
situation and dangle.

### 2. The lexer is an `Iterator`

`impl Iterator for Lexer<'src> { type Item = Result<Token<'src>, Diagnostic>; }`.
Callers can `for`-loop it, `collect()` it, stop early, or feed it to a
parser one token at a time. Errors are items, so lexing **continues
after an error**: one run reports `@`, `é` *and* the unterminated string.

### 3. Bytes for speed, chars for correctness

Lox syntax is ASCII, so the lexer works on bytes (`as_bytes()[pos]`, cheap
and simple). But the source is UTF-8: an unexpected `é` is 2 bytes, and
the error must cover the whole character
(`chars().next()` + `len_utf8()`), never half of it. Slicing a `&str` in
the middle of a character **panics** in Rust instead of producing invalid
text. Columns in error messages count characters (`line_col`), not bytes.

### 4. Matching keywords after the identifier

`identifier()` reads `[A-Za-z0-9_]*` first, then `keyword()` maps the whole
word with a `match` on `&str`. That's why `orchid` is an identifier and not
`or` + `chid`. `match` on string literals compiles to efficient
comparisons, with no hash map needed.

### 5. Small API ergonomics

- `Diagnostic::new(message: impl Into<String>, ..)` accepts `&str` or
  `String`.
- `fmt::Write` lets `write!`/`writeln!` append to a `String` (formatting
  into memory, like `std::ostringstream`).
- `let Some(c) = self.peek() else { ...return... };` handles end-of-input
  first, then continues with a plain `c`.

## C++ comparison

| | C++ | Rust |
|---|---|---|
| Token text | `std::string` (copies) or `std::string_view` (may dangle) | `&'src str`: zero-copy and checked |
| Iteration protocol | write an iterator class (5 typedefs, `operator++`, `operator*`, ...) | implement one method: `next()` |
| UTF-8 safety | `std::string` is bytes; easy to split a character | `&str` is always valid UTF-8; bad slicing panics loudly |
| Keyword lookup | `std::unordered_map<std::string, Kind>` or `if` chains | `match` on `&str` |
| Errors | throw on the first error, or an error flag | `Result` items, collect all |

## Exercises

1. Add escape sequences to strings (`\n`, `\"`, `\\`). Now a token's
   lexeme isn't its value: where should unescaping happen?
2. Support `/* block comments */`, including nesting.
3. Make `Lexer` a `FusedIterator` (it already returns `None` forever after
   `Eof`). What does that promise callers?
