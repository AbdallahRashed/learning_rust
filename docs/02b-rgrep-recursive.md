# Step 2b — Recursive search, `.gitignore`, binary files, colour, CLI tests

## Goal

Make `rgrep` usable on real projects: search directory trees the way
ripgrep does, skip what you almost never want (ignored, hidden and binary
files), colour the output on a terminal, and test the binary end to end.

```sh
cargo build -p rgrep && R=target/debug/rgrep
$R -l 'impl.*Sink' .                 # 12 ms on this repo: target/ (1.1 GB) is gitignored
$R -n 'fn looks_binary' .            # coloured on a terminal
$R -l --hidden --no-ignore -a x .    # search everything
```

| New flag | Meaning |
|----------|---------|
| `--color auto\|always\|never` | `auto` = only on a terminal and if `NO_COLOR` isn't set |
| `--hidden` | include dot-files and dot-directories |
| `--no-ignore` | don't read `.gitignore` / `.ignore` / git excludes |
| `-a`, `--text` | search binary files too |

**Default input** (as in ripgrep): no paths and stdin is a terminal →
search `.`. No paths and stdin is a pipe → search stdin. So in a
script or CI job where stdin isn't a terminal, `rgrep foo` reads stdin.
Pass `.` explicitly there.

## Architecture changes

```text
paths ──► targets(): impl Iterator<Item = anyhow::Result<Target>>   (lazy)
            "-"        → once(Stdin)
            directory  → ignore::WalkBuilder (gitignore, hidden) → files
            file       → once(File { explicit: true })
         ──► open() → Box<dyn BufRead>
         ──► looks_binary(): peek with fill_buf(), NUL byte? → skip
                  (silently when walking; with a message when named explicitly)
         ──► search(...) → LinePrinter.color(bool)
```

## Rust concepts in this step

### 1. `impl Iterator` + `Box<dyn Iterator>` + `flat_map`

```rust
fn targets<'a>(paths: &'a [PathBuf], args: &'a Args)
    -> impl Iterator<Item = anyhow::Result<Target>> + 'a
{
    paths.iter().flat_map(move |path| -> Box<dyn Iterator<Item = ...>> {
        if is_stdin { Box::new(iter::once(Ok(Target::Stdin))) }
        else if path.is_dir() { Box::new(walker.filter_map(...)) }
        else { Box::new(iter::once(Ok(Target::File { .. }))) }
    })
}
```

- Each branch has a **different concrete type** (`Once<_>`,
  `FilterMap<Walk, _>`). `flat_map` needs one type, so they're boxed into
  a trait object.
- The function returns `impl Iterator`: callers know it's an iterator, but
  the real (unnameable) closure type stays hidden. `+ 'a` says it borrows
  `paths` and `args`.
- It's **lazy**: the first matches print while the walk is still running,
  and `-q` stops the walk after the first hit.

### 2. Peeking with `BufRead::fill_buf`

`fill_buf()` returns the bytes already in the reader's buffer **without
consuming them**. `looks_binary` checks the first 8 KiB for a NUL byte, and
the search then starts from byte 0. The unit test checks that nothing was
consumed.

### 3. Builder pattern

`LinePrinter::new(out, name, n).color(true)` takes `self` by value and
returns it, so options chain without a giant constructor. `WalkBuilder`
in the `ignore` crate is the same pattern.

### 4. `ValueEnum`: typed CLI choices

`#[derive(ValueEnum)] enum ColorChoice { Auto, Always, Never }` makes
clap parse `--color always`, reject `--color maybe` with a list of valid
values, and show the choices in `--help`. In C++ this would typically be a
string compared at runtime.

### 5. `IsTerminal`

`io::stdout().is_terminal()` (std since 1.70) is how `auto` colour and the
"default input" rule work. It's `isatty(3)` behind a trait, implemented
for stdin/stdout/stderr and `File`.

### 6. Integration tests that run the binary

`tests/cli.rs` uses three dev-only crates (`[dev-dependencies]` aren't
linked into the real binary):

- `assert_cmd::Command::cargo_bin("rgrep")` runs the binary Cargo just
  built.
- `predicates`: `contains("invalid pattern").and(contains(..))`.
- `tempfile::TempDir`: a fresh project tree per test, **deleted when the
  value is dropped** (RAII), even if the test panics.

The 7 tests cover exit codes, `.gitignore`/hidden/binary skipping, the
flags that widen the search, explicit binary files, stdin with `-c`/`-n`,
colour on/off, and clap conflicts. Directory walk order isn't guaranteed,
so the tests sort output lines before comparing.

## C++ comparison

| | C++ | Rust |
|---|---|---|
| Directory walking | `std::filesystem::recursive_directory_iterator`; no gitignore support | `ignore` crate: gitignore, hidden, parallel-capable |
| Heterogeneous iterators | Type-erased ranges are awkward (`any_view` isn't standard) | `Box<dyn Iterator>` + `impl Iterator` |
| Peek a stream | `istream::peek()` (1 char) or a custom streambuf | `BufRead::fill_buf()` gives the whole buffer |
| Temp dirs in tests | manual `mkdtemp` + cleanup (leaks on failure) | `TempDir` removes itself on drop |
| CLI end-to-end tests | shell scripts / CTest + regex on output | ordinary `#[test]` functions running the binary |

## Exercises

1. `-g/--glob '*.rs'` to include only matching files: see
   `ignore::overrides::OverrideBuilder`.
2. A `--type rust` filter using `ignore::types::TypesBuilder`.
3. Make `-c` skip files with 0 matches (ripgrep's behaviour) behind a
   flag, and add a test for it.
