# Rust concept index

Where each important Rust concept is taught in this repo, with a link to the
explanation and its C++ comparison. Use it to review a topic, or to find
the step to reread.

## Ownership, borrowing, lifetimes

| Concept | Where |
|---------|-------|
| Move semantics, `Drop` / RAII | [04a](04a-chat-server-threads.md) (Membership guard), [07a](07a-ministd-vec.md) (`MyVec` drop order, `ManuallyDrop`) |
| Borrowed views `&'a [u8]`, zero-copy parsing | [03](03-packet-parser.md), [06a](06a-rlox-lexer.md) (tokens borrowing the source) |
| Lifetimes in callback APIs | [02a](02a-rgrep-basics.md) (`LineMatch<'a>`) |
| Split borrows (destructuring disjoint fields) | [05d](05d-socket-api.md), [07f](07f-ministd-async.md) (`retain` with a field borrow), [08b](08b-kvs-crash-recovery.md) (splitting a struct so a reader and the index can be borrowed together) |
| Temporaries' lifetimes (`while let` holding a guard) | [07e](07e-ministd-thread-pool.md) |
| HRTBs `for<'a>`, invariance via `PhantomData` | [07e](07e-ministd-thread-pool.md) (`Scope<'scope, 'env>`) |
| `'static` bounds and why threads need them | [04a](04a-chat-server-threads.md), [07e](07e-ministd-thread-pool.md) (E0373) |

## Types and traits

| Concept | Where |
|---------|-------|
| Enums with data + exhaustive `match` | [03](03-packet-parser.md), [05b](05b-tcp-handshake.md) (TCP states), [06b](06b-rlox-parser.md) (AST, vs the Visitor pattern) |
| Newtypes; deliberately *not* implementing a trait | [03](03-packet-parser.md) (`TcpFlags`), [05b](05b-tcp-handshake.md) (`Seq` without `Ord`) |
| Traits as extension points, blanket impls | [02a](02a-rgrep-basics.md) (`Sink` for every closure) |
| Generics vs trait objects (`impl Trait`, `dyn Trait`, `?Sized`) | [02a](02a-rgrep-basics.md), [02b](02b-rgrep-recursive.md) (`Box<dyn Iterator>`) |
| Implementing `Iterator`, `IntoIterator` (owned / `&` / `&mut`) | [03](03-packet-parser.md), [06a](06a-rlox-lexer.md), [07a](07a-ministd-vec.md) |
| `Deref` to get a type's whole API | [07a](07a-ministd-vec.md) (`MyVec` → slice) |
| Recursive types with `Box` | [06b](06b-rlox-parser.md) |
| Associated types, derive limits | [07f](07f-ministd-async.md) (`Join` debug) |
| Zero-sized types, the niche optimisation | [07a](07a-ministd-vec.md), [07g](07g-ministd-cpp-interop.md) (`Option<fn>`) |
| `#[repr(u8)]` / `#[repr(C)]` | [06d](06d-rlox-bytecode-vm.md), [07g](07g-ministd-cpp-interop.md) |
| `const fn`, compile-time tables and assertions (`const _: () = assert!(..)`) | [08a](08a-kvs-log-format.md) (CRC table), [08c](08c-kvs-compaction-concurrency.md) (`Send + Sync` assert) |
| API evolution: `#[non_exhaustive]`, struct-update syntax, adding fields breaks literals | [08c](08c-kvs-compaction-concurrency.md), [08d](08d-kvs-network-server.md) |

## Error handling

| Concept | Where |
|---------|-------|
| `Result`, `?`, custom error enums | [03](03-packet-parser.md) |
| `thiserror` (libraries) vs `anyhow` (applications) | [02a](02a-rgrep-basics.md), [02c](02c-rgrep-parallel-json.md) |
| `Result` as control flow (`return` unwinding) | [06c](06c-rlox-tree-walker.md) |
| Panics: `catch_unwind`, double panic = abort, FFI boundaries | [07a](07a-ministd-vec.md), [07e](07e-ministd-thread-pool.md), [07g](07g-ministd-cpp-interop.md) |
| `io::Result` with non-blocking semantics | [05c](05c-tcp-data-and-close.md) |
| `Result<Option<T>, E>`: "nothing" vs "failed" (clean EOF vs torn record) | [08a](08a-kvs-log-format.md) |
| Error recovery policy: repair vs report, poisoning after a failed rollback | [08b](08b-kvs-crash-recovery.md) |

## Memory and `unsafe`

| Concept | Where |
|---------|-------|
| What `unsafe` allows; `// SAFETY:` comments; safe wrappers | [05a](05a-tun-device.md), [07a](07a-ministd-vec.md) |
| Raw allocation (`std::alloc`, `Layout`), `ptr::write`/`read`/`copy` | [07a](07a-ministd-vec.md) |
| `NonNull`, `PhantomData`, variance, drop check | [07a](07a-ministd-vec.md), [07b](07b-ministd-arc.md) |
| `UnsafeCell` (interior mutability's foundation) | [07b](07b-ministd-arc.md), [07c](07c-ministd-mutex-condvar.md) |
| `MaybeUninit`, `ManuallyDrop` | [07b](07b-ministd-arc.md), [07d](07d-ministd-channels.md) |
| `Rc` / `RefCell`, reference cycles | [06c](06c-rlox-tree-walker.md), [06e](06e-rlox-closures-vm.md) |
| Custom global allocators | [07a](07a-ministd-vec.md) (leak counting) |
| FFI: `extern "C"`, `no_mangle`, C strings, opaque handles | [05a](05a-tun-device.md) (calling C), [07g](07g-ministd-cpp-interop.md) (being called from C++) |
| **Miri** (UB, data races, leaks, deadlocks) | [07a](07a-ministd-vec.md)–[07g](07g-ministd-cpp-interop.md), each with a deliberately broken version it caught |

## Concurrency

| Concept | Where |
|---------|-------|
| Threads, `move` closures, `thread::scope` | [04a](04a-chat-server-threads.md), [07b](07b-ministd-arc.md) |
| `Send` / `Sync`: using them, and writing them by hand | [04a](04a-chat-server-threads.md), [07a](07a-ministd-vec.md), [07b](07b-ministd-arc.md), [07c](07c-ministd-mutex-condvar.md) (the guard `Sync` bug) |
| `Arc<Mutex<T>>`, poisoning policies | [04a](04a-chat-server-threads.md), [05d](05d-socket-api.md) |
| Atomics and memory ordering (Relaxed/Acquire/Release, fences) | [07b](07b-ministd-arc.md) |
| Compare-and-swap loops | [07b](07b-ministd-arc.md), [07c](07c-ministd-mutex-condvar.md) |
| Futexes, spin locks vs sleeping locks | [07c](07c-ministd-mutex-condvar.md) |
| Condition variables, lost wake-ups | [05d](05d-socket-api.md), [07c](07c-ministd-mutex-condvar.md), [07d](07d-ministd-channels.md) |
| Channels, backpressure, disconnection via `Drop` | [04a](04a-chat-server-threads.md), [07d](07d-ministd-channels.md) |
| Data parallelism (`rayon`), ordered results | [02c](02c-rgrep-parallel-json.md) |
| Thread pools, scoped jobs, the leakpocalypse | [07e](07e-ministd-thread-pool.md) |
| `RwLock`, lock ordering, check-then-act (TOCTOU) races Rust does *not* prevent | [08c](08c-kvs-compaction-concurrency.md) |
| A shared handle type (`#[derive(Clone)] struct { Arc<Shared> }`, `&self` everywhere) | [08c](08c-kvs-compaction-concurrency.md) |
| Why read locks don't scale (cache-line contention, measured) | [08c](08c-kvs-compaction-concurrency.md) |

## Async

| Concept | Where |
|---------|-------|
| Using `async`/`await`, tokio, `select!`, cancel safety | [04b](04b-chat-server-tokio.md) |
| `Future`, `Poll`, `Waker`, `Pin`, pin projection, executors, reactors (from scratch) | [07f](07f-ministd-async.md) |
| `Send` futures (`Rc` across `.await`) | [04b](04b-chat-server-tokio.md), [07f](07f-ministd-async.md) |
| Blocking in async code, `spawn_blocking` (measured: 26 µs vs 5.9 ms) | [08d](08d-kvs-network-server.md) |
| Hand-written framing, `watch` + `JoinSet` graceful shutdown | [08d](08d-kvs-network-server.md) |

## Tooling and testing

| Concept | Where |
|---------|-------|
| Cargo workspaces, editions, lints | [00](00-workspace-setup.md) |
| Unit, integration, doc tests; `include_bytes!` fixtures | [03](03-packet-parser.md) |
| `compile_fail` doctests (testing what must not compile) | [07c](07c-ministd-mutex-condvar.md), [07d](07d-ministd-channels.md), [07e](07e-ministd-thread-pool.md), [07f](07f-ministd-async.md) |
| CLI testing (`assert_cmd`, temp dirs) | [02b](02b-rgrep-recursive.md) |
| Differential testing (two implementations, one suite) | [06c](06c-rlox-tree-walker.md)–[06e](06e-rlox-closures-vm.md) |
| Sans-IO design: protocol logic testable without I/O or time | [05b](05b-tcp-handshake.md), [05d](05d-socket-api.md) |
| Benchmarks and measuring before optimising | [02c](02c-rgrep-parallel-json.md), [06e](06e-rlox-closures-vm.md), [07c](07c-ministd-mutex-condvar.md), [07d](07d-ministd-channels.md) |
| `macro_rules!` | [07a](07a-ministd-vec.md) (`myvec!`), [07d](07d-ministd-channels.md) (benchmark macro) |
| Sanitizers across languages | [07g](07g-ministd-cpp-interop.md) |
| Files and durability: `pread`, `fsync`/`fdatasync`, directory fsync, `set_len` | [08a](08a-kvs-log-format.md), [08b](08b-kvs-crash-recovery.md), [08c](08c-kvs-compaction-concurrency.md) |
| Property-based testing (`proptest`), shrinking, regression files | [08b](08b-kvs-crash-recovery.md) |
| Crash simulation (every byte / every intermediate state) | [08b](08b-kvs-crash-recovery.md), [08c](08c-kvs-compaction-concurrency.md) |
| `criterion` benchmarks, `iter_custom` for multi-threaded runs | [08c](08c-kvs-compaction-concurrency.md) |
| Cargo features (`optional`, `dep:`, `required-features`, `#[cfg(feature)]`), `default-run` | [08d](08d-kvs-network-server.md) |
| Testing real binaries (`CARGO_BIN_EXE_*`, signals) | [08d](08d-kvs-network-server.md) |
