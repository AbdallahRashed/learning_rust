# Step 2c — Parallel search, `--json`, typed library errors

## Goal

Use all CPU cores without changing the output, add machine-readable
output, and give the library its own error type.

```sh
cargo build --release -p rgrep && R=target/release/rgrep
$R -c -j8 'struct \w+' /usr/src            # 8 threads
$R --json 'fn looks_binary' crates/rgrep/src | jq .
```

```json
{"type":"match","path":"crates/rgrep/src/lib.rs","line_number":103,"text":"pub fn looks_binary<R: BufRead + ?Sized>(reader: &mut R) -> io::Result<bool> {","submatches":[{"start":4,"end":19,"text":"fn looks_binary"}]}
{"type":"summary","files_searched":4,"files_with_matches":1,"matched_lines":1,"elapsed_ms":1}
```

## Benchmark

`/usr/src`: 592 MB, 79,530 files, 451,517 matching lines, release build,
warm page cache, 16-core machine:

| Command | Time | CPU |
|---------|------|-----|
| `rgrep -j1` | 0.92 s | 98% |
| `rgrep -j2` | 0.63 s | 169% |
| `rgrep -j4` | 0.45 s | 284% |
| `rgrep -j8` | **0.37 s** | 443% |
| `rgrep -j16` | 0.38 s | 786% |
| GNU `grep -rcE` | 0.69 s | – |

The output is **byte-identical** for every `-j` (checked with `cmp`, and
by the test `parallel_output_matches_sequential_output`).

**Why it stops at ~2.5×** (Amdahl's law: the sequential part limits the
speed-up):
1. The **directory walk is sequential**: one thread lists 79k files.
2. **Batch barriers**: a batch of 256 files is printed only after its
   slowest file finishes, so fast threads sit idle.
3. Printing happens on the main thread.

ripgrep avoids all three with a parallel walker (`ignore::WalkParallel`),
where each thread walks *and* searches, and per-file output buffers are
written out as soon as they're ready. That's exercise 1.

## Architecture

```text
main.rs                                          searcher.rs (library)
  targets()  (lazy, sequential walk)             Searcher { re: Regex, search, output }   ← Sync
     │ push                                        search_target(&Target, &mut W)
     ▼                                               → Result<Outcome, SearchError>
  batch: Vec<Target> (256)                           open → looks_binary → search(sink by Mode)
     │ par_iter().map(|t| { buf = Vec::new();
     │                      searcher.search_target(t, &mut buf) })    ← rayon thread pool
     │ .collect()           ← keeps input order
     ▼
  for (buf, outcome) in results: out.write_all(buf); update Summary
  --json → JsonEvent::Summary at the end
```

All per-file logic moved from `main.rs` into the library (`searcher.rs`),
so `main.rs` is just CLI handling and orchestration.

## Rust concepts in this step

### 1. `rayon`: data parallelism by changing one method

```rust
batch.iter().map(f).collect()        // sequential
batch.par_iter().map(f).collect()    // parallel, same result order
```

rayon runs a work-stealing thread pool. `par_iter()` splits the slice
recursively and idle threads steal halves. `collect()` into a `Vec`
**preserves order**, which is why output order is deterministic for free.

The compiler checks the closure is safe to run on many threads: it
captures `&Searcher`, so `Searcher: Sync` is required. Put an `Rc` or
`RefCell` in it and the build fails. The unit test
`searcher_is_send_and_sync` makes that check explicit.

### 2. No shared output buffer: per-task buffers

Each file writes into **its own** `Vec<u8>`. Threads never contend on a
lock, and there's no interleaved output. The main thread does the
ordered writes. In C++ the usual first version is a `std::mutex` around
`std::cout`, which serialises the hot path and gives nondeterministic
order.

### 3. `thiserror` for libraries, `anyhow` for applications

```rust
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("{path}: {source}")]
    Open { path: String, #[source] source: io::Error },
    #[error("{path}: error while searching: {source}")]
    Read { path: String, #[source] source: io::Error },
}
```

`thiserror` generates `Display` and `Error::source()`, which step 3 wrote
by hand for `ParseError`. The rule of thumb:

| | Library (`rgrep::searcher`) | Application (`main.rs`) |
|---|---|---|
| Error type | precise `enum` (`thiserror`) | `anyhow::Error` |
| Caller can | `match` on variants, inspect `source()` | add context, print the chain |

### 4. `serde`: derive serialisation

```rust
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JsonEvent<'a> {
    Match { path: &'a str, line_number: u64, text: Cow<'a, str>, submatches: Vec<JsonSubmatch<'a>> },
    Summary { files_searched: u64, ... },
}
```

- The `#[derive]` generates the JSON encoder at compile time: no
  reflection, no runtime schema.
- `tag = "type"`: an **internally tagged** enum, so the variant name
  becomes a `"type"` field.
- It **borrows**: `&'a str` and `Cow<'a, str>` serialise without copying.
  `String::from_utf8_lossy` returns `Cow::Borrowed` for valid UTF-8 and
  `Cow::Owned` only when it had to replace invalid bytes.
- Ranges are **byte** offsets (`"é"` is 2 bytes); the unit test documents
  this.

### 5. Batching: bounded memory and streaming output

Collecting the entire file list first would delay all output until the
walk finishes, and a single `collect()` over everything would hold all
output in memory. Batches of 256 keep both bounded while still giving
rayon enough parallel work.

## C++ comparison

| | C++ | Rust |
|---|---|---|
| Parallel loop | `std::for_each(std::execution::par, ...)`, OpenMP, TBB | `rayon` `par_iter()` |
| Data race on shared state | Compiles; TSan might find it | `Sync` bound fails to compile |
| Ordered parallel results | Pre-sized vector + index writes, by hand | `collect()` keeps order |
| JSON | nlohmann/json (runtime, DOM-based), or macros for structs | `serde` derive, zero-copy borrowing, compile-time |
| Library errors | exception hierarchies | `thiserror` enums with `source()` chains |

## Exercises

1. Replace the sequential walk + batches with `ignore::WalkBuilder::build_parallel()`,
   and send `(index, buffer)` over a channel to a printer thread that
   reorders by index. Compare with the table above.
2. Add `--sort path` that sorts targets before searching (ripgrep then
   disables parallelism; can you avoid that?).
3. Memory-map large files with the `memmap2` crate and search the whole
   file with one `find_iter` instead of line by line. Measure.
