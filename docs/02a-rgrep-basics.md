# Step 2a — `rgrep`: a small grep (`crates/rgrep`)

## Goal

A real command-line tool that uses popular crates: argument parsing,
regexes, application-level error handling and correct exit codes. Steps
2b and 2c add recursion, colours, tests, parallelism and JSON.

```sh
cargo run -q -p rgrep -- -n 'fn \w+' crates/rgrep/src/printer.rs
cargo build -p rgrep && alias rgrep=$PWD/target/debug/rgrep
rgrep -c -i sink crates/rgrep/src/*.rs        # counts per file
printf 'a\nb\n' | rgrep -v a                  # stdin, inverted
rgrep '(' x.txt; echo $?                       # bad regex → exit 2
```

```text
rgrep: invalid pattern "(": regex parse error:
    (
    ^
error: unclosed group
```

| Flag | Meaning |
|------|---------|
| `-i` `-F` `-w` | ignore case, literal string, whole words |
| `-v` | invert |
| `-n` `-H` | line numbers, always show file name |
| `-m NUM` | stop after NUM matches per file |
| `-c` / `-l` / `-q` | count / file names only / silent (mutually exclusive, checked by clap) |

Exit codes match grep: **0** match, **1** no match, **2** error. A missing
file is reported and the search continues; the exit code still becomes 2.

## Architecture

```text
main.rs (binary)                          lib.rs (library, unit-tested)
────────────────                          ─────────────────────────────
Args (#[derive(Parser)])                  build_regex(pattern, PatternOptions) → Regex
  → Mode enum (Lines|Count|Files|Quiet)   search(&mut BufRead, &Regex, &SearchOptions, &mut Sink) → count
  → for each path: open() → Box<dyn BufRead>      │ reuses one line buffer
       search_one() picks a Sink ──────────────────┘ calls sink.matched(&LineMatch) per line
          Lines → LinePrinter<W: Write>  (printer.rs)
          Count → closure |_| Ok(true)
          -l/-q → closure |_| Ok(false)   ← "stop after first match"
  → Summary → ExitCode
```

The **library/binary split** keeps all the logic in `lib.rs`, where it can be
unit-tested and reused (step 2c adds parallel and JSON output on top of
the same `search`). `main.rs` only translates between the command line and
the library.

## Rust concepts in this step

### 1. `clap` derive: the struct *is* the CLI

```rust
#[derive(Parser)]
struct Args {
    /// Case-insensitive search          ← becomes --help text
    #[arg(short, long)]                  ← -i / --ignore-case
    ignore_case: bool,
    #[arg(short, long, conflicts_with_all = ["files_with_matches", "quiet"])]
    count: bool,
    paths: Vec<PathBuf>,                 ← positional, zero or more
}
```

A procedural macro generates the parser, `--help`, `--version`, type
conversion (`Option<u64>` for `-m`), conflict checks and error messages
at compile time. Usage errors exit with code 2, as grep does.

### 2. Traits as extension points: `Sink`

```rust
pub trait Sink { fn matched(&mut self, m: &LineMatch<'_>) -> io::Result<bool>; }

impl<F: FnMut(&LineMatch<'_>) -> io::Result<bool>> Sink for F { ... }  // blanket impl
```

`search` is written once and has no idea what happens to matches. The
blanket impl makes **every matching closure a `Sink`**, so counting is
`search(.., &mut |_| Ok(true))`. Returning `Ok(false)` stops early: `-l`
stops reading a file at the first hit.

### 3. Generics vs trait objects

| | Generic `fn search<R: BufRead + ?Sized>` | Trait object `Box<dyn BufRead>` |
|---|---|---|
| Resolved | compile time (monomorphised, like C++ templates) | run time (vtable, like C++ `virtual`) |
| Cost | separate copy per type, inlinable | one indirect call |
| Used for | the hot search loop | choosing stdin vs file at runtime |

`?Sized` relaxes the default `Sized` bound so a `&mut dyn BufRead` can be
passed to the generic function.

### 4. Two kinds of errors: library vs application

- The **library** returns precise types: `Result<Regex, regex::Error>` and
  `io::Result<u64>`. Callers can match on them.
- The **binary** uses `anyhow::Result`: any error, plus context.
  `.with_context(|| format!("invalid pattern {:?}", ..))` wraps the regex
  error without losing it, and `{err:#}` prints the whole chain.
- `err.downcast_ref::<io::Error>()` recovers the concrete type when needed
  (detecting a broken pipe).

### 5. Lifetimes in a callback API

`LineMatch<'a>` borrows the line from a buffer that `search` reuses for the
next line. The borrow checker **won't let a sink keep the reference**. To
keep data, it must copy it (`m.line.to_vec()`). One allocation is reused
for every line, and use-after-overwrite can't happen.

### 6. Bytes, not strings

`regex::bytes::Regex` searches `&[u8]`, so files that aren't valid UTF-8
(Latin-1, logs with garbage) still work. `String` would reject them, and
`String::from_utf8_lossy` would change the bytes. The printer writes the
raw bytes back with `write_all`.

### 7. Buffered, locked stdout

`println!` locks stdout and flushes per line. `BufWriter::new(io::stdout().lock())`
locks once and writes in large blocks, which matters with millions of
matches. You must `flush()` at the end (or rely on `Drop`, which ignores
errors).

### 8. Broken pipes

`rgrep hello big.log | head -1`: once `head` exits, the next write fails.
C and C++ programs get **SIGPIPE** and die silently by default. Rust
programs ignore SIGPIPE, so the write returns `ErrorKind::BrokenPipe`.
`main` treats that as a normal exit instead of printing an error.

## C++ comparison

| Concern | C++ | Rust |
|---------|-----|------|
| Argument parsing | `getopt`, Boost.Program_options, CLI11 (runtime registration) | `clap` derive: types + help generated at compile time |
| Regex | `std::regex`: slow, backtracking, can blow up exponentially on `(a*)*b` | `regex`: guaranteed linear time, no catastrophic backtracking |
| Errors | exceptions (invisible in signatures) or error codes | `Result` in every signature; `anyhow` for apps, typed errors for libs |
| Callbacks | `std::function` (heap, type-erased) or templates | closures + traits; blanket impl turns closures into `Sink`s, statically dispatched |
| Dangling buffer in callback | possible (`string_view` to a reused buffer) | compile error |
| SIGPIPE | process killed | `io::Error`, handled explicitly |

## Exercises

1. Add `-o/--only-matching`: print each match on its own line (use
   `m.ranges`).
2. Add context lines `-A/-B/-C NUM`. Where does state for "lines before"
   live: in `search` or in a sink?
3. Add `-e PATTERN` (repeatable) for multiple patterns. Look at
   `regex::bytes::RegexSet`.
